mod branches;
mod db;
mod export;
mod orders;
mod payables;
mod safety;
mod server;
mod staff;
mod tenant;

use std::io::IsTerminal;

use anyhow::{bail, Context, Result};
use chrono::{Local, NaiveDate};
use clap::{Parser, Subcommand};
use db::{fmt_money, parse_money};
use staff::{Role, Staff};

#[derive(Parser)]
#[command(name = "pharmacy", version, about = "Pharmacy management system")]
struct Cli {
    /// Path to the SQLite database file
    #[arg(long, global = true, default_value = "pharmacy.db", env = "PHARMACY_DB")]
    db: String,

    /// Override today's date (YYYY-MM-DD); useful for testing and back-dated entry
    #[arg(long, global = true)]
    today: Option<NaiveDate>,

    /// Your staff username (required once staff accounts exist)
    #[arg(long, global = true, env = "PHARMACY_USER")]
    user: Option<String>,

    /// Your PIN. Prefer the PHARMACY_PIN variable, or omit it to be prompted on a terminal
    #[arg(long, global = true, env = "PHARMACY_PIN", hide_env_values = true)]
    pin: Option<String>,

    /// Branch to act at (admins may choose; everyone else works at their assigned branch)
    #[arg(long, global = true, env = "PHARMACY_BRANCH")]
    branch: Option<String>,

    /// Reports, lists and exports across every branch instead of one (admin)
    #[arg(long, global = true)]
    all_branches: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Manage the medicine catalogue
    #[command(subcommand)]
    Medicine(MedicineCmd),
    /// Manage suppliers
    #[command(subcommand)]
    Supplier(SupplierCmd),
    /// Receive and inspect stock batches
    #[command(subcommand)]
    Stock(StockCmd),
    /// Manage customers
    #[command(subcommand)]
    Customer(CustomerCmd),
    /// Record and view sales
    #[command(subcommand)]
    Sale(SaleCmd),
    /// Low-stock and expiry alerts
    Alerts {
        /// Warn about batches expiring within this many days
        #[arg(long, default_value_t = 90)]
        days: i64,
    },
    /// Reports
    #[command(subcommand)]
    Report(ReportCmd),
    /// Purchase orders and reordering
    #[command(subcommand)]
    Po(PoCmd),
    /// Supplier invoices and payments
    #[command(subcommand)]
    Invoice(InvoiceCmd),
    /// Drug-interaction rules used by the safety checks
    #[command(subcommand)]
    Interaction(InteractionCmd),
    /// Manage branches (admin)
    #[command(subcommand)]
    Branch(BranchCmd),
    /// Manage staff accounts (admin)
    #[command(subcommand)]
    Staff(StaffCmd),
    /// View the audit log (admin)
    Audit {
        /// Only entries by this user
        #[arg(long)]
        by: Option<String>,
        #[arg(long)]
        from: Option<NaiveDate>,
        #[arg(long)]
        to: Option<NaiveDate>,
        #[arg(long, default_value_t = 50)]
        limit: i64,
        /// Check the log's integrity chain instead of listing it
        #[arg(long)]
        verify: bool,
    },
    /// Export data as CSV (for accountants and spreadsheets)
    Export {
        #[arg(value_enum)]
        what: export::ExportKind,
        /// Earliest date (sales, controlled, audit)
        #[arg(long)]
        from: Option<NaiveDate>,
        /// Latest date (sales, controlled, audit)
        #[arg(long)]
        to: Option<NaiveDate>,
        /// Write to this file instead of the screen
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// Overwrite --out if it exists
        #[arg(long)]
        force: bool,
    },
    /// Save a verified copy of the whole database (admin). Keep copies off this machine.
    Backup {
        /// Destination file; must not already exist
        path: std::path::PathBuf,
    },
    /// Run the web interface and REST API (admin). Localhost only unless told otherwise.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
        /// Allow listening beyond localhost. There is no TLS: use only on a trusted network/VPN or behind a TLS proxy
        #[arg(long)]
        allow_remote: bool,
        /// Extra Host header value to accept (repeatable), e.g. the name your reverse proxy forwards
        #[arg(long = "allowed-host")]
        allowed_hosts: Vec<String>,
        #[arg(long, default_value_t = 4)]
        workers: usize,
        /// Enable isolated pharmacy URLs using the central registry.
        #[arg(long, requires = "tenant_root")]
        registry: Option<std::path::PathBuf>,
        /// Directory holding the individual pharmacy databases.
        #[arg(long, requires = "registry")]
        tenant_root: Option<std::path::PathBuf>,
    },
    /// Show who you are logged in as
    Whoami,
    /// Manage isolated pharmacy accounts (control-plane operation; no pharmacy login required).
    #[command(subcommand)]
    Tenant(TenantCmd),
}

#[derive(Subcommand)]
enum TenantCmd {
    /// Initialise the central pharmacy registry database.
    Init,
    /// Provision a pharmacy database and its first administrator.
    Provision {
        slug: String,
        #[arg(long)] name: String,
        #[arg(long)] root: std::path::PathBuf,
        #[arg(long)] admin_username: String,
        #[arg(long)] admin_name: String,
        #[arg(long, env = "PHARMACY_ADMIN_PIN", hide_env_values = true)] admin_pin: Option<String>,
    },
    /// List registered pharmacies.
    List,
    /// Change a pharmacy account status.
    Status { slug: String, #[arg(value_parser = ["active", "suspended", "cancelled"])] status: String },
    /// Change a pharmacy subscription plan.
    Plan { slug: String, #[arg(value_parser = ["trial", "starter", "business", "enterprise"])] plan: String },
    /// Back up the registry and every pharmacy database into a new directory.
    Backup { #[arg(long)] root: std::path::PathBuf, #[arg(long)] out: std::path::PathBuf },
    /// Restore a backup set into new registry and tenant directory paths.
    Restore { #[arg(long)] from: std::path::PathBuf, #[arg(long)] registry_out: std::path::PathBuf, #[arg(long)] root_out: std::path::PathBuf },
}

#[derive(Subcommand)]
enum MedicineCmd {
    /// Add a medicine to the catalogue
    Add {
        name: String,
        /// Selling price per unit, e.g. 12.50
        #[arg(long)]
        price: String,
        #[arg(long)]
        generic: Option<String>,
        #[arg(long)]
        category: Option<String>,
        /// Alert when stock falls to or below this level
        #[arg(long, default_value_t = 10)]
        reorder: i64,
        /// Prescription-only medicine
        #[arg(long)]
        rx: bool,
        /// Controlled substance (implies --rx; pharmacist-only, needs a registered customer, logged)
        #[arg(long)]
        controlled: bool,
    },
    /// List medicines with current unexpired stock
    List {
        /// Filter by name, generic name or category
        query: Option<String>,
    },
    /// Change when a medicine counts as low stock, for your branch (or the default for everyone with --default)
    Reorder {
        name: String,
        /// New reorder level
        #[arg(long, allow_hyphen_values = true, required_unless_present = "clear", conflicts_with = "clear")]
        level: Option<i64>,
        /// Change the default for the whole business instead of one branch (admin)
        #[arg(long)]
        default: bool,
        /// Remove this branch's override so it follows the default again
        #[arg(long, conflicts_with = "default")]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum SupplierCmd {
    Add { name: String, #[arg(long)] phone: Option<String> },
    List,
}

#[derive(Subcommand)]
enum StockCmd {
    /// Receive a delivery into a batch
    Receive {
        /// Medicine name (must exist in the catalogue)
        medicine: String,
        #[arg(long)]
        batch: String,
        /// Expiry date, YYYY-MM-DD
        #[arg(long)]
        expiry: NaiveDate,
        #[arg(long)]
        qty: i64,
        /// Cost per unit, e.g. 8.00
        #[arg(long)]
        cost: String,
        #[arg(long)]
        supplier: Option<String>,
    },
    /// List batches that still have stock
    List { medicine: Option<String> },
    /// Manually correct a batch (damage, theft, count error). Always logged with a reason.
    Adjust {
        medicine: String,
        #[arg(long)]
        batch: String,
        /// Change in quantity, e.g. -3 or 5
        #[arg(long, allow_hyphen_values = true)]
        delta: i64,
        #[arg(long)]
        reason: String,
    },
    /// Remove all expired stock from the shelves and log it
    WriteOffExpired,
    /// Check that the stock ledger explains every unit on the shelf (non-zero exit if not)
    Verify,
    /// Record a physical stock-take of one batch; any difference is corrected and logged
    Count {
        medicine: String,
        #[arg(long)]
        batch: String,
        /// What you actually counted on the shelf
        #[arg(long)]
        counted: i64,
        #[arg(long)]
        note: Option<String>,
    },
    /// Move stock from this branch to another (expired stock cannot be moved)
    Transfer {
        medicine: String,
        #[arg(long)]
        batch: String,
        #[arg(long)]
        qty: i64,
        /// Destination branch code
        #[arg(long)]
        to: String,
    },
}

#[derive(Subcommand)]
enum CustomerCmd {
    Add { name: String, #[arg(long)] phone: Option<String> },
    List,
    /// Everything a customer has bought, with prescriptions and refunds
    History { id: i64 },
    /// Record and review a customer's allergies (checked at every sale)
    #[command(subcommand)]
    Allergy(AllergyCmd),
}

#[derive(Subcommand)]
enum AllergyCmd {
    /// Record an allergy, e.g. `customer allergy add 12 penicillin --note rash`
    Add {
        id: i64,
        substance: String,
        #[arg(long)]
        note: Option<String>,
    },
    List { id: i64 },
    Remove { id: i64, substance: String },
}

#[derive(Subcommand)]
enum InteractionCmd {
    /// Add or update a rule between two substances (names as in the medicine's generic name or category)
    Add {
        a: String,
        b: String,
        #[arg(long, value_parser = ["minor", "moderate", "major", "contraindicated"])]
        severity: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// List rules
    List,
    /// Delete a rule (admin)
    Remove { a: String, b: String },
    /// Load rules from a CSV file with the header substance_a,substance_b,severity,note (admin)
    Import { file: std::path::PathBuf },
    /// Check medicines against each other and the rules, without making a sale
    Check {
        #[arg(required = true, num_args = 2..)]
        medicines: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SaleCmd {
    /// Create a sale. Repeat --item "Name:qty" for each line.
    New {
        #[arg(long = "item", required = true)]
        items: Vec<String>,
        #[arg(long)]
        customer: Option<i64>,
        /// Prescription reference (required for prescription-only items)
        #[arg(long)]
        rx: Option<String>,
        /// Pharmacist's reason for going ahead despite allergy/interaction warnings
        #[arg(long)]
        override_reason: Option<String>,
    },
    /// Refund items from an earlier sale. Returned stock is NOT resold unless --restock.
    Return {
        /// Sale id to return items from
        id: i64,
        /// Repeat --item "Name:qty" for each line
        #[arg(long = "item", required = true)]
        items: Vec<String>,
        #[arg(long)]
        reason: String,
        /// Put the goods back on the shelf (sealed, unexpired stock only)
        #[arg(long)]
        restock: bool,
    },
    /// Check what a sale would trigger (allergies, interactions) without making it
    Check {
        #[arg(long = "item", required = true)]
        items: Vec<String>,
        #[arg(long)]
        customer: Option<i64>,
    },
    /// Show a sale receipt
    Show { id: i64 },
    /// List recent sales
    List { #[arg(long)] date: Option<NaiveDate> },
}

#[derive(Subcommand)]
enum ReportCmd {
    /// Sales summary for a day (defaults to today)
    Daily { #[arg(long)] date: Option<NaiveDate> },
    /// Sales and refunds per staff member for a day (defaults to today)
    ByStaff { #[arg(long)] date: Option<NaiveDate> },
    /// Controlled-substance register: every dispensing and return, with patient, prescription and staff
    Controlled {
        #[arg(long)]
        from: Option<NaiveDate>,
        #[arg(long)]
        to: Option<NaiveDate>,
    },
}

#[derive(Subcommand)]
enum PoCmd {
    /// Start an empty draft order for a supplier
    New {
        supplier: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Add or change a line on a draft (cost defaults to the last purchase cost)
    Add {
        id: i64,
        medicine: String,
        #[arg(long)]
        qty: i64,
        /// Unit cost, e.g. 8.00
        #[arg(long)]
        cost: Option<String>,
    },
    /// Remove a line from a draft
    Remove { id: i64, medicine: String },
    /// Mark a draft as ordered (it can no longer be edited)
    Send { id: i64 },
    /// Cancel a draft, or an order nothing has arrived for
    Cancel { id: i64 },
    /// Book a delivery against an order, in full or in part.
    /// Each --line is "Medicine:qty:batch:expiry", e.g. "Paracetamol 500mg:50:B123:2028-05-31"
    Receive {
        id: i64,
        #[arg(long = "line", required = true)]
        lines: Vec<String>,
    },
    /// Show one order
    Show { id: i64 },
    /// List orders
    List {
        #[arg(long, value_parser = ["draft", "ordered", "received", "cancelled"])]
        status: Option<String>,
    },
    /// Suggest what to reorder from stock levels and recent sales
    Suggest {
        /// Days of sales history used to estimate the selling rate
        #[arg(long, default_value_t = 30)]
        lookback_days: i64,
        /// Days of demand the order should cover
        #[arg(long, default_value_t = 30)]
        cover_days: i64,
    },
    /// Create draft orders (one per supplier) from the current suggestions
    AutoDraft {
        #[arg(long, default_value_t = 30)]
        lookback_days: i64,
        #[arg(long, default_value_t = 30)]
        cover_days: i64,
        /// Supplier for medicines that have never been received from anyone
        #[arg(long)]
        default_supplier: Option<String>,
    },
}

#[derive(Subcommand)]
enum InvoiceCmd {
    /// Record an invoice received from a supplier
    Add {
        supplier: String,
        /// The supplier's invoice number
        number: String,
        /// Invoice total, e.g. 1250.00
        #[arg(long)]
        amount: String,
        /// Invoice date (defaults to today)
        #[arg(long)]
        issued: Option<NaiveDate>,
        /// Payment due date
        #[arg(long)]
        due: NaiveDate,
        /// Purchase order this invoice is for (checked against what was received)
        #[arg(long)]
        po: Option<i64>,
        #[arg(long)]
        note: Option<String>,
    },
    /// List invoices
    List {
        #[arg(long)]
        supplier: Option<String>,
        /// Only invoices still owing money
        #[arg(long)]
        unpaid: bool,
    },
    /// Show one invoice with its payments
    Show { id: i64 },
    /// Record a payment (admin)
    Pay {
        id: i64,
        #[arg(long)]
        amount: String,
        #[arg(long, value_parser = ["cash", "bank", "mobile", "cheque", "other"])]
        method: String,
        /// Receipt, M-Pesa code, cheque number...
        #[arg(long)]
        reference: Option<String>,
    },
    /// Void a mistaken invoice that has no payments (admin)
    Void { id: i64 },
    /// What you owe each supplier, by how overdue it is (admin)
    Aging,
}

#[derive(Subcommand)]
enum BranchCmd {
    /// Open a new branch
    Add {
        /// Short code, e.g. ELD
        code: String,
        #[arg(long)]
        name: String,
    },
    /// List branches
    List,
    /// Close a branch (it must hold no stock and have no active staff)
    Close { code: String },
    /// Reopen a closed branch
    Open { code: String },
}

#[derive(Subcommand)]
enum StaffCmd {
    /// Create an account. The very first account must be an admin.
    Add {
        username: String,
        /// Full name
        #[arg(long)]
        name: String,
        #[arg(long, value_enum)]
        role: Role,
        /// Initial PIN (min 6 chars). Prefer ADMIN_PIN in the environment on servers.
        #[arg(long, env = "ADMIN_PIN", hide_env_values = true)]
        new_pin: Option<String>,
        /// Branch code this person works at (omit for an admin who may work anywhere)
        #[arg(long)]
        works_at: Option<String>,
    },
    /// Assign someone to a branch, or free them to work at any (omit the code)
    SetBranch { username: String, code: Option<String> },
    /// List accounts
    List,
    /// Change someone's role
    SetRole {
        username: String,
        #[arg(value_enum)]
        role: Role,
    },
    /// Block an account from logging in
    Deactivate { username: String },
    /// Re-enable an account
    Activate { username: String },
    /// Change a PIN (your own, or anyone's if you are an admin)
    SetPin {
        username: String,
        #[arg(long)]
        new_pin: Option<String>,
    },
    /// Clear a lockout after failed login attempts
    Unlock { username: String },
}

/// Minimum role, a stable action name for logs, and whether to record it in the audit log.
fn policy(cmd: &Cmd) -> (Role, &'static str, bool) {
    use Role::*;
    match cmd {
        Cmd::Medicine(MedicineCmd::List { .. }) => (Assistant, "medicine.list", false),
        Cmd::Medicine(MedicineCmd::Reorder { default: true, .. }) => (Admin, "medicine.reorder_default", true),
        Cmd::Medicine(MedicineCmd::Reorder { .. }) => (Pharmacist, "medicine.reorder", true),
        Cmd::Medicine(MedicineCmd::Add { .. }) => (Pharmacist, "medicine.add", true),
        Cmd::Supplier(SupplierCmd::List) => (Assistant, "supplier.list", false),
        Cmd::Supplier(SupplierCmd::Add { .. }) => (Pharmacist, "supplier.add", true),
        Cmd::Stock(StockCmd::List { .. }) => (Assistant, "stock.list", false),
        Cmd::Stock(StockCmd::Receive { .. }) => (Pharmacist, "stock.receive", true),
        Cmd::Stock(StockCmd::Adjust { .. }) => (Pharmacist, "stock.adjust", true),
        Cmd::Stock(StockCmd::WriteOffExpired) => (Pharmacist, "stock.write_off", true),
        Cmd::Stock(StockCmd::Transfer { .. }) => (Pharmacist, "stock.transfer", true),
        Cmd::Stock(StockCmd::Verify) => (Pharmacist, "stock.verify", false),
        Cmd::Stock(StockCmd::Count { .. }) => (Pharmacist, "stock.count", true),
        Cmd::Invoice(InvoiceCmd::Add { .. }) => (Pharmacist, "invoice.add", true),
        Cmd::Invoice(InvoiceCmd::List { .. }) => (Pharmacist, "invoice.list", false),
        Cmd::Invoice(InvoiceCmd::Show { .. }) => (Pharmacist, "invoice.show", false),
        Cmd::Invoice(InvoiceCmd::Pay { .. }) => (Admin, "invoice.pay", true),
        Cmd::Invoice(InvoiceCmd::Void { .. }) => (Admin, "invoice.void", true),
        Cmd::Invoice(InvoiceCmd::Aging) => (Admin, "invoice.aging", false),
        Cmd::Customer(CustomerCmd::Allergy(AllergyCmd::Add { .. })) => (Pharmacist, "customer.allergy_add", true),
        Cmd::Customer(CustomerCmd::Allergy(AllergyCmd::Remove { .. })) => (Pharmacist, "customer.allergy_remove", true),
        Cmd::Customer(CustomerCmd::Allergy(AllergyCmd::List { .. })) => (Pharmacist, "customer.allergy_list", true), // patient data
        Cmd::Interaction(InteractionCmd::Add { .. }) => (Pharmacist, "interaction.add", true),
        Cmd::Interaction(InteractionCmd::List) => (Pharmacist, "interaction.list", false),
        Cmd::Interaction(InteractionCmd::Check { .. }) => (Pharmacist, "interaction.check", false),
        Cmd::Interaction(InteractionCmd::Remove { .. }) => (Admin, "interaction.remove", true),
        Cmd::Interaction(InteractionCmd::Import { .. }) => (Admin, "interaction.import", true),
        Cmd::Sale(SaleCmd::Check { .. }) => (Assistant, "sale.check", false),
        Cmd::Branch(BranchCmd::List) => (Assistant, "branch.list", false),
        Cmd::Branch(BranchCmd::Add { .. }) => (Admin, "branch.add", true),
        Cmd::Branch(BranchCmd::Close { .. }) => (Admin, "branch.close", true),
        Cmd::Branch(BranchCmd::Open { .. }) => (Admin, "branch.open", true),
        Cmd::Staff(StaffCmd::SetBranch { .. }) => (Admin, "staff.set_branch", true),
        Cmd::Customer(CustomerCmd::List) => (Assistant, "customer.list", false),
        Cmd::Customer(CustomerCmd::Add { .. }) => (Assistant, "customer.add", true),
        Cmd::Sale(SaleCmd::New { .. }) => (Assistant, "sale.new", true), // controlled items need Pharmacist, enforced in db
        Cmd::Sale(SaleCmd::Return { .. }) => (Pharmacist, "sale.return", true),
        Cmd::Sale(SaleCmd::Show { .. }) => (Assistant, "sale.show", false),
        Cmd::Sale(SaleCmd::List { .. }) => (Assistant, "sale.list", false),
        Cmd::Alerts { .. } => (Assistant, "alerts", false),
        Cmd::Report(ReportCmd::Daily { .. }) => (Pharmacist, "report.daily", false),
        Cmd::Report(ReportCmd::ByStaff { .. }) => (Pharmacist, "report.by_staff", false),
        Cmd::Report(ReportCmd::Controlled { .. }) => (Pharmacist, "report.controlled", true), // sensitive read
        Cmd::Po(PoCmd::New { .. }) => (Pharmacist, "po.new", true),
        Cmd::Po(PoCmd::Add { .. }) => (Pharmacist, "po.add", true),
        Cmd::Po(PoCmd::Remove { .. }) => (Pharmacist, "po.remove", true),
        Cmd::Po(PoCmd::Send { .. }) => (Pharmacist, "po.send", true),
        Cmd::Po(PoCmd::Cancel { .. }) => (Pharmacist, "po.cancel", true),
        Cmd::Po(PoCmd::Receive { .. }) => (Pharmacist, "po.receive", true),
        Cmd::Po(PoCmd::AutoDraft { .. }) => (Pharmacist, "po.auto_draft", true),
        Cmd::Po(PoCmd::Show { .. }) => (Pharmacist, "po.show", false),
        Cmd::Po(PoCmd::List { .. }) => (Pharmacist, "po.list", false),
        Cmd::Po(PoCmd::Suggest { .. }) => (Pharmacist, "po.suggest", false),
        Cmd::Staff(StaffCmd::SetPin { .. }) => (Assistant, "staff.set_pin", true), // self-service, checked in handler
        Cmd::Staff(StaffCmd::Add { .. }) => (Admin, "staff.add", true),
        Cmd::Staff(StaffCmd::List) => (Admin, "staff.list", false),
        Cmd::Staff(StaffCmd::SetRole { .. }) => (Admin, "staff.set_role", true),
        Cmd::Staff(StaffCmd::Deactivate { .. }) => (Admin, "staff.deactivate", true),
        Cmd::Staff(StaffCmd::Activate { .. }) => (Admin, "staff.activate", true),
        Cmd::Staff(StaffCmd::Unlock { .. }) => (Admin, "staff.unlock", true),
        Cmd::Audit { .. } => (Admin, "audit.view", false),
        Cmd::Customer(CustomerCmd::History { .. }) => (Pharmacist, "customer.history", true), // patient data
        Cmd::Export { what, .. } => match what {
            export::ExportKind::Sales => (Pharmacist, "export.sales", true),
            export::ExportKind::Stock => (Pharmacist, "export.stock", true),
            export::ExportKind::Controlled => (Pharmacist, "export.controlled", true),
            export::ExportKind::Movements => (Pharmacist, "export.movements", true),
            export::ExportKind::Audit => (Admin, "export.audit", true),
            export::ExportKind::Invoices => (Admin, "export.invoices", true),
        },
        Cmd::Backup { .. } => (Admin, "backup", true),
        Cmd::Serve { .. } => (Admin, "server.start", false),
        Cmd::Whoami => (Assistant, "whoami", false),
        Cmd::Tenant(_) => (Admin, "tenant.control", true), // handled before pharmacy login
    }
}

use branches::op_branch;

/// For reports, lists and exports: None = all branches (admin only), otherwise one branch.
fn scope(conn: &rusqlite::Connection, who: Option<&Staff>, requested: Option<&str>, all: bool) -> Result<Option<i64>> {
    if all {
        if who.map_or(false, |s| s.role < Role::Admin) {
            bail!("--all-branches is for admins");
        }
        return Ok(None);
    }
    Ok(Some(op_branch(conn, who, requested)?))
}

/// An order can only be worked on at the branch it belongs to.
fn check_po_branch(conn: &rusqlite::Connection, po_id: i64, branch: i64) -> Result<()> {
    let b = orders::po_branch(conn, po_id)?;
    if b != branch {
        bail!("PO #{po_id} belongs to branch {}; use --branch {}", branches::get(conn, b)?.code, branches::get(conn, b)?.code);
    }
    Ok(())
}

fn table(headers: &[&str], rows: &[Vec<String>]) {
    let mut w: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let s: Vec<String> = cells.iter().enumerate().map(|(i, c)| format!("{:<w$}", c, w = w[i])).collect();
        println!("{}", s.join("  ").trim_end());
    };
    line(headers.to_vec());
    println!("{}", w.iter().map(|n| "-".repeat(*n)).collect::<Vec<_>>().join("  "));
    for r in rows {
        line(r.iter().map(String::as_str).collect());
    }
    if rows.is_empty() {
        println!("(none)");
    }
}

/// "Medicine:qty:batch:expiry" -> ReceiveLine (split from the right, so names may contain ':').
fn parse_receive_line(s: &str) -> Result<orders::ReceiveLine> {
    let parts: Vec<&str> = s.rsplitn(4, ':').collect(); // expiry, batch, qty, name
    if parts.len() != 4 {
        bail!("line '{s}' must look like \"Medicine:qty:batch:expiry\"");
    }
    Ok(orders::ReceiveLine {
        medicine: parts[3].trim().to_string(),
        qty: parts[2].trim().parse().with_context(|| format!("bad quantity in '{s}'"))?,
        batch: parts[1].trim().to_string(),
        expiry: parts[0].trim().parse().with_context(|| format!("bad expiry date in '{s}' (use YYYY-MM-DD)"))?,
    })
}

fn print_po(p: &orders::PoDetail) {
    println!("Purchase order #{}  [{}]", p.id, p.status.to_uppercase());
    println!("Supplier: {}   Deliver to: {}", p.supplier, p.branch);
    print!("Created: {}", p.created_at);
    if let Some(u) = &p.created_by {
        print!(" by {u}");
    }
    if let Some(o) = &p.ordered_at {
        print!("   Ordered: {o}");
    }
    println!();
    if let Some(n) = &p.note {
        println!("Note: {n}");
    }
    let rows: Vec<Vec<String>> = p
        .lines
        .iter()
        .map(|l| {
            vec![
                l.medicine.clone(),
                l.qty_ordered.to_string(),
                l.qty_received.to_string(),
                fmt_money(l.unit_cost_cents),
                fmt_money(l.qty_ordered * l.unit_cost_cents),
            ]
        })
        .collect();
    table(&["Medicine", "Ordered", "Received", "Unit cost", "Line total"], &rows);
    println!("TOTAL: {}", fmt_money(p.total_cents));
}

fn parse_item(s: &str) -> Result<(String, i64)> {
    let (name, qty) = s.rsplit_once(':').with_context(|| format!("item '{s}' must look like \"Name:qty\""))?;
    let qty: i64 = qty.trim().parse().with_context(|| format!("bad quantity in '{s}'"))?;
    Ok((name.trim().to_string(), qty))
}

fn print_receipt(r: &db::Receipt) {
    println!("Receipt #{}   {}   {}", r.sale_id, r.date, r.branch);
    if let Some(c) = &r.customer {
        println!("Customer: {c}");
    }
    if let Some(p) = &r.prescription_ref {
        println!("Prescription: {p}");
    }
    if let Some(u) = &r.served_by {
        println!("Served by: {u}");
    }
    if let Some(o) = &r.safety_override {
        println!("SAFETY OVERRIDE: {o}");
    }
    let rows: Vec<Vec<String>> = r
        .lines
        .iter()
        .map(|l| {
            vec![
                l.medicine.clone(),
                l.quantity.to_string(),
                fmt_money(l.unit_price_cents),
                fmt_money(l.quantity * l.unit_price_cents),
            ]
        })
        .collect();
    table(&["Item", "Qty", "Price", "Total"], &rows);
    println!("TOTAL: {}", fmt_money(r.total_cents));
}

/// Use the supplied PIN, or prompt (twice) when on a terminal.
fn read_new_pin(given: Option<String>, who: &str) -> Result<String> {
    match given {
        Some(p) => Ok(p),
        None if std::io::stdin().is_terminal() => {
            let a = rpassword::prompt_password(format!("New PIN for {who}: "))?;
            let b = rpassword::prompt_password("Repeat PIN: ")?;
            if a != b {
                bail!("PINs do not match");
            }
            Ok(a)
        }
        None => bail!("supply --new-pin (there is no terminal to prompt on)"),
    }
}

/// Returns None in setup mode (no staff accounts yet), otherwise the authenticated user.
fn login(conn: &rusqlite::Connection, cli: &Cli, now_ts: i64, at: &str) -> Result<Option<Staff>> {
    if staff::count(conn)? == 0 {
        eprintln!("note: no staff accounts yet, so access is open. Create the first one with:");
        eprintln!("      pharmacy staff add <username> --name \"Full Name\" --role admin");
        return Ok(None);
    }
    let user = cli.user.clone().context("login required: pass --user (or set PHARMACY_USER)")?;
    let pin = match &cli.pin {
        Some(p) => p.clone(),
        None if std::io::stdin().is_terminal() => rpassword::prompt_password(format!("PIN for {user}: "))?,
        None => bail!("PIN required: set PHARMACY_PIN (or pass --pin)"),
    };
    match staff::authenticate(conn, &user, &pin, now_ts) {
        Ok(s) => Ok(Some(s)),
        Err(e) => {
            staff::log(conn, at, None, Some(&user), "auth.failed", &e.to_string())?;
            Err(e)
        }
    }
}

fn main() -> Result<()> {
    // Behave like other command-line tools when output is piped into `head` and the like:
    // stop quietly on a closed pipe instead of panicking.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    let now = Local::now();
    let today = cli.today.unwrap_or_else(|| now.date_naive());
    let at = format!("{} {}", today, now.format("%H:%M:%S"));
    // Tenant control-plane commands use the central registry and deliberately bypass
    // pharmacy staff authentication. Protect the registry file and host access at OS level.
    if let Cmd::Tenant(ref tenant_cmd) = cli.cmd {
        let registry = rusqlite::Connection::open(&cli.db)
            .with_context(|| format!("cannot open pharmacy registry {}", cli.db))?;
        match tenant_cmd {
            TenantCmd::Init => {
                tenant::init(&registry)?;
                println!("Pharmacy registry initialised: {}", cli.db);
            }
            TenantCmd::Provision { slug, name, root, admin_username, admin_name, admin_pin } => {
                tenant::init(&registry)?;
                let p = tenant::provision(&registry, root, slug, name, admin_username, admin_name, admin_pin.as_deref().context("set PHARMACY_ADMIN_PIN before provisioning")?)?;
                println!("Provisioned {} ({})", p.name, p.slug);
                println!("Database: {}", root.join(&p.database_file).display());
                println!("Administrator: {}", admin_username);
            }
            TenantCmd::List => {
                tenant::init(&registry)?;
                for p in tenant::list(&registry)? {
                    println!("{} | {} | {} | {} | {}", p.slug, p.name, p.status, p.plan, p.database_file);
                }
            }
            TenantCmd::Status { slug, status } => {
                let p = tenant::get_by_slug(&registry, slug)?.context("pharmacy account not found")?;
                tenant::set_status(&registry, p.id, status)?;
                println!("{} status updated to {}", p.slug, status);
            }
            TenantCmd::Plan { slug, plan } => {
                let p = tenant::get_by_slug(&registry, slug)?.context("pharmacy account not found")?;
                tenant::set_plan(&registry, p.id, plan)?;
                println!("{} plan updated to {}", p.slug, plan);
            }
            TenantCmd::Backup { root, out } => {
                let backups = tenant::backup_all(&registry, std::path::Path::new(&cli.db), root, out)?;
                println!("Verified registry backup and {} pharmacy database backup(s).", backups.len());
                for (slug, info) in backups {
                    println!("{}: backup verified; {} audit entries; audit chain {}.", slug, info.audit_entries, if info.audit_intact { "intact" } else { "BROKEN" });
                }
                println!("Store the backup directory off the application host and test restoration before relying on it.");
            }
            TenantCmd::Restore { from, registry_out, root_out } => {
                let restored = tenant::restore_all(from, registry_out, root_out)?;
                println!("Restored registry and {} pharmacy database(s).", restored);
                println!("Verify access and application behaviour before directing live traffic to the restored system.");
            }
        }
        return Ok(());
    }

    let mut conn = db::open(&cli.db)?;

    let actor = login(&conn, &cli, now.timestamp(), &at)?;
    let (needed, action, audited) = policy(&cli.cmd);
    if let Err(e) = staff::require(actor.as_ref(), needed) {
        staff::log(&conn, &at, actor.as_ref(), None, "auth.denied", &format!("attempted {action}: {e}"))?;
        return Err(e);
    }
    let who = actor.as_ref();
    let req_branch = cli.branch.clone();
    let all_branches = cli.all_branches;
    let mut detail = String::new();

    match cli.cmd {
        // Tenant commands are handled above, before opening a pharmacy database.
        Cmd::Tenant(_) => unreachable!("tenant commands return before pharmacy login"),
        Cmd::Serve { bind, allow_remote, allowed_hosts, workers, registry, tenant_root } => {
            if who.is_none() {
                bail!("create an admin account first (`staff add <name> --name ... --role admin`): the web interface requires logins");
            }
            staff::log(&conn, &at, who, None, "server.start", &format!("listening on {bind}"))?;
            if registry.is_some() != tenant_root.is_some() {
                bail!("--registry and --tenant-root must be supplied together");
            }
            server::serve(server::Config {
                db_path: cli.db.clone(),
                registry_path: registry.map(|p| p.to_string_lossy().into_owned()),
                tenant_root: tenant_root.map(|p| p.to_string_lossy().into_owned()),
                bind, allow_remote, allowed_hosts, today: cli.today, workers
            })?;
        }
        Cmd::Whoami => match who {
            Some(s) => {
                let at = match s.branch_id {
                    Some(id) => branches::get(&conn, id)?.code,
                    None => "any branch".into(),
                };
                println!("{} ({}) - {} - {at}", s.username, s.role.as_str(), s.full_name)
            }
            None => println!("setup mode: no staff accounts exist yet"),
        },
        Cmd::Medicine(MedicineCmd::Add { name, price, generic, category, reorder, rx, controlled }) => {
            let id = db::add_medicine(&conn, &name, generic.as_deref(), category.as_deref(), parse_money(&price)?, reorder, rx, controlled)?;
            println!("Added medicine #{id}: {name}");
            detail = format!("medicine #{id} '{name}' price {price}{}", if controlled { " controlled" } else { "" });
        }
        Cmd::Medicine(MedicineCmd::List { query }) => {
            let rows: Vec<Vec<String>> = {
                let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
                db::list_medicines(&conn, sc, query.as_deref(), today)?
            }
                .into_iter()
                .map(|m| {
                    vec![
                        m.id.to_string(),
                        m.name,
                        m.generic_name.unwrap_or_default(),
                        m.category.unwrap_or_default(),
                        fmt_money(m.price_cents),
                        m.in_stock.to_string(),
                        m.reorder_level.to_string(),
                        if m.controlled { "Controlled".into() } else if m.rx { "Rx".into() } else { "OTC".into() },
                    ]
                })
                .collect();
            table(&["ID", "Name", "Generic", "Category", "Price", "Stock", "Reorder", "Type"], &rows);
        }
        Cmd::Medicine(MedicineCmd::Reorder { name, level, default, clear }) => {
            if default {
                let level = level.context("--level is required")?;
                db::set_reorder_level(&conn, None, &name, level)?;
                println!("Default reorder level for {name} is now {level} (branches with their own override are unaffected)");
                detail = format!("'{name}' default -> {level}");
            } else {
                let br = op_branch(&conn, who, req_branch.as_deref())?;
                let code = branches::get(&conn, br)?.code;
                if clear {
                    db::clear_reorder_override(&conn, br, &name)?;
                    println!("{code} now follows the default reorder level for {name}");
                    detail = format!("'{name}' at {code}: override cleared");
                } else {
                    let level = level.context("--level is required")?;
                    db::set_reorder_level(&conn, Some(br), &name, level)?;
                    println!("Reorder level for {name} at {code} is now {level}");
                    detail = format!("'{name}' at {code} -> {level}");
                }
            }
        }
        Cmd::Supplier(SupplierCmd::Add { name, phone }) => {
            let id = db::add_supplier(&conn, &name, phone.as_deref())?;
            println!("Added supplier #{id}: {name}");
            detail = format!("supplier #{id} '{name}'");
        }
        Cmd::Supplier(SupplierCmd::List) => {
            let rows: Vec<Vec<String>> = db::list_suppliers(&conn)?
                .into_iter()
                .map(|(id, n, p)| vec![id.to_string(), n, p.unwrap_or_default()])
                .collect();
            table(&["ID", "Name", "Phone"], &rows);
        }
        Cmd::Stock(StockCmd::Receive { medicine, batch, expiry, qty, cost, supplier }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            db::receive_stock(&conn, br, who, &medicine, &batch, expiry, qty, parse_money(&cost)?, supplier.as_deref(), today)?;
            println!("Received {qty} x {medicine} (batch {batch}, expires {expiry})");
            detail = format!("{qty} x '{medicine}' batch {batch} expiry {expiry} cost {cost}");
        }
        Cmd::Stock(StockCmd::List { medicine }) => {
            let rows: Vec<Vec<String>> = {
                let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
                db::list_batches(&conn, sc, medicine.as_deref())?
            }
                .into_iter()
                .map(|b| {
                    let status = if b.expiry.as_str() < today.to_string().as_str() { "EXPIRED" } else { "" };
                    vec![b.medicine, b.batch_no, b.expiry, b.quantity.to_string(), fmt_money(b.cost_cents), status.into()]
                })
                .collect();
            table(&["Medicine", "Batch", "Expiry", "Qty", "Cost", ""], &rows);
        }
        Cmd::Stock(StockCmd::Adjust { medicine, batch, delta, reason }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            let left = db::adjust_stock(&mut conn, br, who, &medicine, &batch, delta, &reason, today)?;
            println!("Adjusted {medicine} batch {batch} by {delta:+} ({reason}); {left} now in batch");
            detail = format!("'{medicine}' batch {batch} {delta:+} reason: {reason}");
        }
        Cmd::Stock(StockCmd::WriteOffExpired) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            let removed = db::write_off_expired(&mut conn, br, who, today)?;
            let rows: Vec<Vec<String>> = removed
                .iter()
                .map(|e| vec![e.medicine.clone(), e.batch_no.clone(), e.expiry.clone(), e.quantity.to_string()])
                .collect();
            println!("Written off as expired:");
            table(&["Medicine", "Batch", "Expiry", "Qty"], &rows);
            detail = removed.iter().map(|e| format!("{} x{} ({})", e.medicine, e.quantity, e.batch_no)).collect::<Vec<_>>().join("; ");
            if detail.is_empty() {
                detail = "nothing expired".into();
            }
        }
        Cmd::Customer(CustomerCmd::Add { name, phone }) => {
            let id = db::add_customer(&conn, &name, phone.as_deref())?;
            println!("Added customer #{id}: {name}");
            detail = format!("customer #{id}");
        }
        Cmd::Customer(CustomerCmd::List) => {
            let rows: Vec<Vec<String>> = db::list_customers(&conn)?
                .into_iter()
                .map(|(id, n, p)| vec![id.to_string(), n, p.unwrap_or_default()])
                .collect();
            table(&["ID", "Name", "Phone"], &rows);
        }
        Cmd::Sale(SaleCmd::New { items, customer, rx, override_reason }) => {
            let items = items.iter().map(|s| parse_item(s)).collect::<Result<Vec<_>>>()?;
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            if customer.is_none() && safety::in_use(&conn)? {
                eprintln!("note: no customer selected, so allergy and recent-medication checks were skipped.");
            }
            let receipt = match db::create_sale_checked(&mut conn, br, who, customer, &items, rx.as_deref(), override_reason.as_deref(), today) {
                Ok(r) => r,
                Err(e) => {
                    if let Some(block) = e.downcast_ref::<safety::SafetyBlock>() {
                        let who_name = who.map_or("(setup)".to_string(), |s| s.username.clone());
                        staff::log(&conn, &at, who, None, "sale.blocked", &format!("{who_name}: {}", safety::summary(&block.0)))?;
                    } else if e.to_string().contains("may override safety warnings") {
                        staff::log(&conn, &at, who, None, "auth.denied", &format!("attempted safety override: {e}"))?;
                    }
                    return Err(e);
                }
            };
            print_receipt(&receipt);
            detail = format!(
                "sale #{} total {} items [{}]{}",
                receipt.sale_id,
                fmt_money(receipt.total_cents),
                items.iter().map(|(n, q)| format!("{n} x{q}")).collect::<Vec<_>>().join(", "),
                rx.map(|r| format!(" rx {r}")).unwrap_or_default()
            );
            if let Some(o) = &receipt.safety_override {
                detail.push_str(&format!(" SAFETY OVERRIDE: {o}"));
            }
        }
        Cmd::Sale(SaleCmd::Return { id, items, reason, restock }) => {
            let items = items.iter().map(|s| parse_item(s)).collect::<Result<Vec<_>>>()?;
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            let r = db::return_items(&mut conn, br, who, id, &items, &reason, restock, today)?;
            println!("Return #{} against sale #{}  ({})", r.return_id, r.sale_id, reason);
            for (n, q) in &r.lines {
                println!("  {n} x{q}");
            }
            println!("REFUND: {}", fmt_money(r.refund_cents));
            println!("{}", if r.restocked { "Goods returned to stock." } else { "Goods NOT returned to stock (dispose of per policy)." });
            detail = format!(
                "return #{} on sale #{} refund {} restock={} reason: {reason}",
                r.return_id,
                r.sale_id,
                fmt_money(r.refund_cents),
                r.restocked
            );
        }
        Cmd::Sale(SaleCmd::Show { id }) => {
            // Admins can look up any branch's receipt; everyone else only their own branch's.
            if who.map_or(false, |s| s.role < Role::Admin) {
                let own = op_branch(&conn, who, req_branch.as_deref())?;
                if db::sale_branch(&conn, id)? != own {
                    bail!("sale #{id} was made at another branch");
                }
            }
            print_receipt(&db::get_receipt(&conn, id)?)
        }
        Cmd::Sale(SaleCmd::List { date }) => {
            let rows: Vec<Vec<String>> = {
                let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
                db::list_sales(&conn, sc, date)?
            }
                .into_iter()
                .map(|(id, d, c, t, u)| {
                    vec![id.to_string(), d, c.unwrap_or_else(|| "walk-in".into()), fmt_money(t), u.unwrap_or_default()]
                })
                .collect();
            table(&["Sale", "Date", "Customer", "Total", "Staff"], &rows);
        }
        Cmd::Alerts { days } => {
            if days < 0 {
                bail!("--days must not be negative");
            }
            let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
            println!("LOW STOCK");
            let rows: Vec<Vec<String>> = db::low_stock(&conn, sc, today)?
                .into_iter()
                .map(|l| {
                    let mut row = vec![l.name, l.in_stock.to_string(), l.reorder_level.to_string()];
                    if sc.is_none() {
                        row.insert(0, l.branch);
                    }
                    row
                })
                .collect();
            if sc.is_none() {
                table(&["Branch", "Medicine", "In stock", "Reorder at"], &rows);
            } else {
                table(&["Medicine", "In stock", "Reorder at"], &rows);
            }

            println!("\nEXPIRING WITHIN {days} DAYS");
            let rows: Vec<Vec<String>> = db::expiring(&conn, sc, today, days, false)?
                .into_iter()
                .map(|e| vec![e.medicine, e.batch_no, e.expiry, e.quantity.to_string()])
                .collect();
            table(&["Medicine", "Batch", "Expiry", "Qty"], &rows);

            println!("\nALREADY EXPIRED (remove from shelves)");
            let rows: Vec<Vec<String>> = db::expiring(&conn, sc, today, 0, true)?
                .into_iter()
                .map(|e| vec![e.medicine, e.batch_no, e.expiry, e.quantity.to_string()])
                .collect();
            table(&["Medicine", "Batch", "Expiry", "Qty"], &rows);
        }
        Cmd::Report(ReportCmd::Controlled { from, to }) => {
            let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
            let rows: Vec<Vec<String>> = db::controlled_ledger(&conn, sc, from, to)?
                .into_iter()
                .map(|r| {
                    let what = match r.kind.as_str() {
                        "return_disposed" => "return (not restocked)".to_string(),
                        k => k.replace('_', " "),
                    };
                    vec![
                        r.date,
                        r.branch,
                        r.medicine,
                        r.batch,
                        what,
                        format!("{:+}", r.delta),
                        r.balance.to_string(),
                        r.patient.unwrap_or_default(),
                        r.prescription_ref.unwrap_or_default(),
                        r.staff.unwrap_or_default(),
                        r.note.unwrap_or_default(),
                    ]
                })
                .collect();
            table(&["Date", "Branch", "Medicine", "Batch", "Type", "Qty", "Balance", "Patient", "Prescription", "Staff", "Note"], &rows);
            for d in db::ledger_drift(&conn, sc)? {
                eprintln!("WARNING: {} {} batch {}: ledger says {} but {} are on the shelf (run `stock verify`)", d.branch, d.medicine, d.batch, d.ledger_qty, d.actual_qty);
            }
            detail = format!("range {} to {}", from.map_or("start".into(), |d| d.to_string()), to.map_or("now".into(), |d| d.to_string()));
        }
        Cmd::Stock(StockCmd::Verify) => {
            let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
            let drift = db::ledger_drift(&conn, sc)?;
            if drift.is_empty() {
                let n: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM batches WHERE (?1 IS NULL OR branch_id = ?1)",
                    [sc],
                    |r| r.get(0),
                )?;
                println!("Stock ledger OK: it accounts for every unit in all {n} batches.");
            } else {
                let rows: Vec<Vec<String>> = drift
                    .iter()
                    .map(|d| vec![d.branch.clone(), d.medicine.clone(), d.batch.clone(), d.ledger_qty.to_string(), d.actual_qty.to_string(), format!("{:+}", d.actual_qty - d.ledger_qty)])
                    .collect();
                table(&["Branch", "Medicine", "Batch", "Ledger", "On shelf", "Unexplained"], &rows);
                detail = format!("{} batches differ", drift.len());
                staff::log(&conn, &at, who, None, "stock.verify_failed", &detail)?;
                bail!("STOCK LEDGER MISMATCH in {} batch(es): stock changed outside the program, or was miscounted. Investigate, then record a `stock count`.", drift.len());
            }
        }
        Cmd::Stock(StockCmd::Count { medicine, batch, counted, note }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            let r = db::count_stock(&mut conn, br, who, &medicine, &batch, counted, note.as_deref().unwrap_or(""), today)?;
            if r.delta == 0 {
                println!("Count of {medicine} batch {batch}: {} counted, matches the records.", r.counted);
            } else {
                println!("Count of {medicine} batch {batch}: records said {}, counted {}. Corrected by {:+} and logged.", r.system_qty, r.counted, r.delta);
            }
            if r.unexplained != 0 {
                eprintln!("WARNING: {:+} units of this batch had changed outside the program before this count. The ledger now matches the shelf; find out why.", r.unexplained);
            }
            detail = format!("'{medicine}' batch {batch}: system {} counted {} ({:+})", r.system_qty, r.counted, r.delta);
        }
        Cmd::Report(ReportCmd::ByStaff { date }) => {
            let date = date.unwrap_or(today);
            println!("Staff activity for {date}");
            let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
            let rows: Vec<Vec<String>> = db::staff_report(&conn, sc, date)?
                .into_iter()
                .map(|r| {
                    vec![
                        r.username,
                        r.sales.to_string(),
                        fmt_money(r.revenue_cents),
                        r.returns.to_string(),
                        fmt_money(r.refund_cents),
                    ]
                })
                .collect();
            table(&["Staff", "Sales", "Revenue", "Returns", "Refunded"], &rows);
        }
        Cmd::Report(ReportCmd::Daily { date }) => {
            let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
            let r = db::daily_report(&conn, sc, date.unwrap_or(today), today)?;
            let label = match sc {
                Some(id) => branches::get(&conn, id)?.name,
                None => "all branches".to_string(),
            };
            println!("Daily report for {} ({label})", r.date);
            println!("  Sales:            {}", r.sales_count);
            let net_rev = r.revenue_cents - r.refunds_cents;
            let net_cogs = r.cogs_cents - r.restocked_cost_cents;
            println!("  Revenue:          {}", fmt_money(r.revenue_cents));
            println!("  Refunds:          {}", fmt_money(r.refunds_cents));
            println!("  Net revenue:      {}", fmt_money(net_rev));
            println!("  Cost of goods:    {}", fmt_money(net_cogs));
            println!("  Gross profit:     {}", fmt_money(net_rev - net_cogs));
            println!("  Write-offs:       {} (at cost, expired/damaged/lost)", fmt_money(r.writeoff_cents));
            println!("  Inventory value:  {} (unexpired, at cost)", fmt_money(r.inventory_value_cents));
            println!("  Top sellers:");
            for (n, q) in &r.top_items {
                println!("    {n}  x{q}");
            }
            if r.top_items.is_empty() {
                println!("    (none)");
            }
        }
        Cmd::Po(PoCmd::New { supplier, note }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            let id = orders::create_po(&conn, br, who, &supplier, note.as_deref(), today)?;
            println!("Created draft PO #{id} for {supplier}");
            detail = format!("PO #{id} supplier '{supplier}'");
        }
        Cmd::Po(PoCmd::Add { id, medicine, qty, cost }) => {
            let cost = cost.as_deref().map(parse_money).transpose()?;
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            check_po_branch(&conn, id, br)?;
            orders::add_line(&conn, id, &medicine, qty, cost)?;
            println!("PO #{id}: {medicine} x{qty}");
            detail = format!("PO #{id} line '{medicine}' x{qty}{}", cost.map(|c| format!(" @ {}", fmt_money(c))).unwrap_or_default());
        }
        Cmd::Po(PoCmd::Remove { id, medicine }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            check_po_branch(&conn, id, br)?;
            orders::remove_line(&conn, id, &medicine)?;
            println!("Removed {medicine} from PO #{id}");
            detail = format!("PO #{id} removed '{medicine}'");
        }
        Cmd::Po(PoCmd::Send { id }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            check_po_branch(&conn, id, br)?;
            orders::send_po(&conn, id, today)?;
            let p = orders::get_po(&conn, id)?;
            println!("PO #{id} marked as ordered (total {})", fmt_money(p.total_cents));
            detail = format!("PO #{id} total {}", fmt_money(p.total_cents));
        }
        Cmd::Po(PoCmd::Cancel { id }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            check_po_branch(&conn, id, br)?;
            orders::cancel_po(&conn, id)?;
            println!("PO #{id} cancelled");
            detail = format!("PO #{id}");
        }
        Cmd::Po(PoCmd::Receive { id, lines }) => {
            let lines = lines.iter().map(|l| parse_receive_line(l)).collect::<Result<Vec<_>>>()?;
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            let status = orders::receive_po(&mut conn, br, who, id, &lines, today)?;
            for l in &lines {
                println!("Received {} x {} (batch {}, expires {})", l.qty, l.medicine, l.batch, l.expiry);
            }
            println!("PO #{id} is now {}", status.to_uppercase());
            detail = format!(
                "PO #{id} -> {status}: {}",
                lines.iter().map(|l| format!("{} x{} batch {}", l.medicine, l.qty, l.batch)).collect::<Vec<_>>().join("; ")
            );
        }
        Cmd::Po(PoCmd::Show { id }) => {
            let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
            if let Some(br) = sc {
                check_po_branch(&conn, id, br)?;
            }
            print_po(&orders::get_po(&conn, id)?)
        }
        Cmd::Po(PoCmd::List { status }) => {
            let rows: Vec<Vec<String>> = {
                let sc = scope(&conn, who, req_branch.as_deref(), all_branches)?;
                orders::list_pos(&conn, sc, status.as_deref())?
            }
                .into_iter()
                .map(|p| vec![p.id.to_string(), p.branch, p.supplier, p.status, p.created_at, p.lines.to_string(), fmt_money(p.total_cents)])
                .collect();
            table(&["PO", "Branch", "Supplier", "Status", "Created", "Lines", "Total"], &rows);
        }
        Cmd::Po(PoCmd::Suggest { lookback_days, cover_days }) => {
            let rows: Vec<Vec<String>> = {
                let br = op_branch(&conn, who, req_branch.as_deref())?;
                orders::suggest(&conn, br, today, lookback_days, cover_days)?
            }
                .into_iter()
                .map(|s| {
                    vec![
                        s.medicine,
                        s.in_stock.to_string(),
                        s.pending.to_string(),
                        s.reorder_level.to_string(),
                        s.sold.to_string(),
                        s.qty.to_string(),
                        s.unit_cost_cents.map_or("?".into(), fmt_money),
                        s.supplier.unwrap_or_else(|| "(none on record)".into()),
                    ]
                })
                .collect();
            println!("Suggested reorders (sales over last {lookback_days} days, covering {cover_days} days)");
            table(&["Medicine", "Stock", "On order", "Reorder at", "Sold", "Suggest", "Last cost", "Supplier"], &rows);
        }
        Cmd::Po(PoCmd::AutoDraft { lookback_days, cover_days, default_supplier }) => {
            let br = op_branch(&conn, who, req_branch.as_deref())?;
            let r = orders::auto_draft(&mut conn, br, who, today, lookback_days, cover_days, default_supplier.as_deref())?;
            if r.po_ids.is_empty() {
                println!("No new draft orders were needed.");
            }
            for id in &r.po_ids {
                print_po(&orders::get_po(&conn, *id)?);
                println!();
            }
            if !r.no_cost.is_empty() {
                println!("Cost unknown (drafted at 0.00, set with `po add --cost`): {}", r.no_cost.join(", "));
            }
            if !r.skipped.is_empty() {
                println!("Skipped, no supplier on record (use --default-supplier): {}", r.skipped.join(", "));
            }
            detail = format!("drafted POs {:?}; skipped {}", r.po_ids, r.skipped.len());
        }
        Cmd::Customer(CustomerCmd::Allergy(AllergyCmd::Add { id, substance, note })) => {
            safety::add_allergy(&conn, who, id, &substance, note.as_deref(), today)?;
            println!("Recorded allergy to '{}' for customer #{id}", substance.trim().to_lowercase());
            detail = format!("customer #{id} allergy '{substance}'");
        }
        Cmd::Customer(CustomerCmd::Allergy(AllergyCmd::Remove { id, substance })) => {
            safety::remove_allergy(&conn, id, &substance)?;
            println!("Removed allergy '{substance}' from customer #{id}");
            detail = format!("customer #{id} removed '{substance}'");
        }
        Cmd::Customer(CustomerCmd::Allergy(AllergyCmd::List { id })) => {
            let (name, _) = export::customer_info(&conn, id)?;
            println!("Allergies for #{id} {name}");
            let rows: Vec<Vec<String>> = safety::list_allergies(&conn, id)?
                .into_iter()
                .map(|a| vec![a.substance, a.note.unwrap_or_default(), a.recorded_at])
                .collect();
            table(&["Substance", "Note", "Recorded"], &rows);
            detail = format!("customer #{id}");
        }
        Cmd::Interaction(InteractionCmd::Add { a, b, severity, note }) => {
            safety::add_rule(&conn, &a, &b, &severity, note.as_deref())?;
            println!("Rule saved: {a} + {b} [{severity}]");
            detail = format!("{a} + {b} [{severity}]");
        }
        Cmd::Interaction(InteractionCmd::Remove { a, b }) => {
            safety::remove_rule(&conn, &a, &b)?;
            println!("Rule removed: {a} + {b}");
            detail = format!("{a} + {b}");
        }
        Cmd::Interaction(InteractionCmd::Import { file }) => {
            let meta = std::fs::metadata(&file).with_context(|| format!("cannot read {}", file.display()))?;
            if meta.len() > 5_000_000 {
                bail!("{} is larger than 5 MB; split it into smaller files", file.display());
            }
            let text = std::fs::read_to_string(&file).with_context(|| format!("cannot read {} as text", file.display()))?;
            let n = safety::import_rules(&mut conn, &text)?;
            println!("Imported {n} interaction rules from {}", file.display());
            detail = format!("{n} rules from {}", file.display());
        }
        Cmd::Interaction(InteractionCmd::List) => {
            let rules = safety::list_rules(&conn)?;
            if rules.is_empty() {
                println!("No interaction rules are loaded, so no drug interactions will ever be flagged.");
                println!("Add rules from a source you trust: `interaction add` or `interaction import file.csv`.");
            }
            let rows: Vec<Vec<String>> =
                rules.into_iter().map(|r| vec![r.a, r.b, r.severity, r.note.unwrap_or_default()]).collect();
            table(&["Substance A", "Substance B", "Severity", "Note"], &rows);
        }
        Cmd::Interaction(InteractionCmd::Check { medicines }) => {
            let w = safety::check_basket(&conn, None, &medicines, today)?;
            if w.is_empty() {
                println!("No warnings from the recorded rules.");
            }
            for x in &w {
                println!("{}", x.message);
            }
        }
        Cmd::Sale(SaleCmd::Check { items, customer }) => {
            let names = items.iter().map(|s| parse_item(s).map(|(n, _)| n)).collect::<Result<Vec<_>>>()?;
            let w = safety::check_basket(&conn, customer, &names, today)?;
            if w.is_empty() {
                println!("No warnings from the recorded allergies and rules.");
            }
            for x in &w {
                println!("{}", x.message);
            }
        }
        Cmd::Customer(CustomerCmd::History { id }) => {
            let (name, phone) = export::customer_info(&conn, id)?;
            let lines = export::sale_lines(&conn, None, None, None, Some(id))?;
            println!("Customer #{id}: {name}{}", phone.map(|p| format!(" ({p})")).unwrap_or_default());
            let net: i64 = lines.iter().map(|l| (l.qty - l.returned) * l.unit_price_cents).sum();
            let rows: Vec<Vec<String>> = lines
                .iter()
                .map(|l| {
                    vec![
                        l.date.clone(),
                        l.sale_id.to_string(),
                        l.medicine.clone(),
                        l.qty.to_string(),
                        l.returned.to_string(),
                        fmt_money(l.unit_price_cents),
                        l.rx.clone(),
                        l.staff.clone(),
                    ]
                })
                .collect();
            table(&["Date", "Sale", "Medicine", "Qty", "Returned", "Price", "Prescription", "Staff"], &rows);
            println!("NET SPEND: {}", fmt_money(net));
            detail = format!("customer #{id}, {} lines", lines.len());
        }
        Cmd::Export { what, from, to, out, force } => {
            let sc = if matches!(what, export::ExportKind::Audit | export::ExportKind::Invoices) { None } else { scope(&conn, who, req_branch.as_deref(), all_branches)? };
            let t = export::build(&conn, sc, what, from, to, today)?;
            let csv = export::to_csv(&t);
            match &out {
                Some(path) => {
                    export::write_file(path, &csv, force)?;
                    println!("Wrote {} rows to {}", t.rows.len(), path.display());
                }
                None => print!("{csv}"),
            }
            detail = format!("{what:?}: {} rows to {}", t.rows.len(), out.as_ref().map_or("screen".into(), |p| p.display().to_string()));
        }
        Cmd::Backup { path } => {
            let info = export::backup(&conn, &path)?;
            println!("Backup written to {} and verified.", path.display());
            if info.audit_intact {
                println!("Audit log in the copy: {} entries, chain intact.", info.audit_entries);
            } else {
                eprintln!("WARNING: the audit log chain is already broken; investigate with `pharmacy audit --verify`.");
            }
            println!("It contains patient data and PIN hashes: store it somewhere safe, ideally off this machine.");
            detail = format!("to {}", path.display());
        }
        Cmd::Staff(StaffCmd::Add { username, name, role, new_pin, works_at }) => {
            if who.is_none() && role != Role::Admin {
                bail!("the first account must be an admin");
            }
            let pin = read_new_pin(new_pin, &username)?;
            let works_at = works_at.as_deref().map(|c| branches::by_code(&conn, c)).transpose()?;
            let id = staff::add_staff(&conn, &username, &name, role, &pin, works_at.as_ref().map(|b| b.id))?;
            println!("Added {} '{username}' (#{id})", role.as_str());
            detail = format!("staff '{username}' role {}{}", role.as_str(), works_at.map(|b| format!(" at {}", b.code)).unwrap_or_default());
        }
        Cmd::Staff(StaffCmd::List) => {
            let rows: Vec<Vec<String>> = staff::list_staff(&conn)?
                .into_iter()
                .map(|s| {
                    let status = if !s.active {
                        "deactivated"
                    } else if s.locked_until > now.timestamp() {
                        "LOCKED"
                    } else {
                        "active"
                    };
                    vec![s.username, s.full_name, s.role.as_str().into(), s.branch.unwrap_or_else(|| "any".into()), status.into()]
                })
                .collect();
            table(&["Username", "Name", "Role", "Branch", "Status"], &rows);
        }
        Cmd::Staff(StaffCmd::SetRole { username, role }) => {
            staff::set_role(&conn, &username, role)?;
            println!("'{username}' is now {}", role.as_str());
            detail = format!("'{username}' -> {}", role.as_str());
        }
        Cmd::Staff(StaffCmd::Deactivate { username }) => {
            staff::set_active(&conn, &username, false)?;
            println!("'{username}' deactivated");
            detail = format!("'{username}'");
        }
        Cmd::Staff(StaffCmd::Activate { username }) => {
            staff::set_active(&conn, &username, true)?;
            println!("'{username}' activated");
            detail = format!("'{username}'");
        }
        Cmd::Staff(StaffCmd::SetBranch { username, code }) => {
            let b = code.as_deref().map(|c| branches::by_code(&conn, c)).transpose()?;
            staff::set_branch(&conn, &username, b.as_ref().map(|b| b.id))?;
            let at = b.map_or("any branch".to_string(), |b| b.code);
            println!("'{username}' now works at: {at}");
            detail = format!("'{username}' -> {at}");
        }
        Cmd::Invoice(InvoiceCmd::Add { supplier, number, amount, issued, due, po, note }) => {
            let cents = parse_money(&amount)?;
            let added = payables::add_invoice(&conn, who, &supplier, &number, cents, issued.unwrap_or(today), due, po, note.as_deref(), today)?;
            println!("Recorded invoice #{} {number} from {supplier}: {} due {due}", added.id, fmt_money(cents));
            if let Some(w) = &added.warning {
                eprintln!("WARNING: {w}");
            }
            detail = format!("invoice #{} {supplier} {number} {}{}", added.id, fmt_money(cents), po.map(|p| format!(" PO #{p}")).unwrap_or_default());
        }
        Cmd::Invoice(InvoiceCmd::List { supplier, unpaid }) => {
            let rows = payables::list_invoices(&conn, supplier.as_deref(), unpaid, today)?;
            let owed: i64 = rows.iter().map(|r| r.balance()).sum();
            let table_rows: Vec<Vec<String>> = rows
                .into_iter()
                .map(|r| {
                    let bal = r.balance();
                    vec![r.id.to_string(), r.supplier, r.invoice_no, r.due_on, fmt_money(r.amount_cents), fmt_money(r.paid_cents), fmt_money(bal), r.status.to_string()]
                })
                .collect();
            table(&["ID", "Supplier", "Invoice", "Due", "Amount", "Paid", "Balance", "Status"], &table_rows);
            println!("OUTSTANDING: {}", fmt_money(owed));
        }
        Cmd::Invoice(InvoiceCmd::Show { id }) => {
            let i = payables::get_invoice(&conn, id, today)?;
            println!("Invoice #{} {}  [{}]", i.id, i.invoice_no, i.status.to_uppercase());
            println!("Supplier: {}{}", i.supplier, i.po_id.map(|p| format!("   PO #{p}")).unwrap_or_default());
            println!("Issued: {}   Due: {}", i.issued_on, i.due_on);
            if let Some(n) = &i.note {
                println!("Note: {n}");
            }
            let rows: Vec<Vec<String>> = i
                .payments
                .iter()
                .map(|p| vec![p.paid_on.clone(), fmt_money(p.amount_cents), p.method.clone(), p.reference.clone().unwrap_or_default(), p.paid_by.clone().unwrap_or_default()])
                .collect();
            table(&["Paid on", "Amount", "Method", "Reference", "By"], &rows);
            println!("AMOUNT {}   PAID {}   BALANCE {}", fmt_money(i.amount_cents), fmt_money(i.paid_cents), fmt_money(i.amount_cents - i.paid_cents));
        }
        Cmd::Invoice(InvoiceCmd::Pay { id, amount, method, reference }) => {
            let cents = parse_money(&amount)?;
            let left = payables::pay_invoice(&mut conn, who, id, cents, &method, reference.as_deref(), today)?;
            println!("Paid {} on invoice #{id} by {method}; balance now {}", fmt_money(cents), fmt_money(left));
            detail = format!("invoice #{id} {} by {method}{} balance {}", fmt_money(cents), reference.map(|r| format!(" ref {r}")).unwrap_or_default(), fmt_money(left));
        }
        Cmd::Invoice(InvoiceCmd::Void { id }) => {
            payables::void_invoice(&conn, id)?;
            println!("Invoice #{id} voided");
            detail = format!("invoice #{id}");
        }
        Cmd::Invoice(InvoiceCmd::Aging) => {
            let rows = payables::aging(&conn, today)?;
            let total: i64 = rows.iter().map(|r| r.total()).sum();
            let table_rows: Vec<Vec<String>> = rows
                .iter()
                .map(|r| vec![r.supplier.clone(), fmt_money(r.current_cents), fmt_money(r.days_1_30), fmt_money(r.days_31_60), fmt_money(r.days_61_plus), fmt_money(r.total())])
                .collect();
            println!("Payables as of {today}");
            table(&["Supplier", "Not due", "1-30 late", "31-60 late", "61+ late", "Total"], &table_rows);
            println!("TOTAL OWED: {}", fmt_money(total));
        }
        Cmd::Branch(BranchCmd::Add { code, name }) => {
            let id = branches::add_branch(&conn, &code, &name)?;
            println!("Opened branch {} '{name}' (#{id})", code.to_uppercase());
            detail = format!("branch {} '{name}'", code.to_uppercase());
        }
        Cmd::Branch(BranchCmd::List) => {
            let rows: Vec<Vec<String>> = branches::list_branches(&conn)?
                .into_iter()
                .map(|b| vec![b.code, b.name, if b.active { "open".into() } else { "closed".into() }])
                .collect();
            table(&["Code", "Name", "Status"], &rows);
        }
        Cmd::Branch(BranchCmd::Close { code }) => {
            branches::set_active(&conn, &code, false)?;
            println!("Branch {} closed", code.to_uppercase());
            detail = code.to_uppercase();
        }
        Cmd::Branch(BranchCmd::Open { code }) => {
            branches::set_active(&conn, &code, true)?;
            println!("Branch {} reopened", code.to_uppercase());
            detail = code.to_uppercase();
        }
        Cmd::Stock(StockCmd::Transfer { medicine, batch, qty, to }) => {
            let from = op_branch(&conn, who, req_branch.as_deref())?;
            let dest = branches::by_code(&conn, &to)?;
            branches::transfer_stock(&mut conn, who, from, dest.id, &medicine, &batch, qty, today)?;
            let from_code = branches::get(&conn, from)?.code;
            println!("Transferred {qty} x {medicine} (batch {batch}) from {from_code} to {}", dest.code);
            detail = format!("{qty} x '{medicine}' batch {batch}: {from_code} -> {}", dest.code);
        }
        Cmd::Staff(StaffCmd::Unlock { username }) => {
            staff::unlock(&conn, &username)?;
            println!("'{username}' unlocked");
            detail = format!("'{username}'");
        }
        Cmd::Staff(StaffCmd::SetPin { username, new_pin }) => {
            let own = who.map_or(true, |s| s.username.eq_ignore_ascii_case(&username));
            if !own && who.map_or(false, |s| s.role < Role::Admin) {
                let e = anyhow::anyhow!("permission denied: only an admin can change someone else's PIN");
                staff::log(&conn, &at, who, None, "auth.denied", &format!("attempted staff.set_pin for '{username}'"))?;
                return Err(e);
            }
            let pin = read_new_pin(new_pin, &username)?;
            staff::set_pin(&conn, &username, &pin)?; // the PIN itself is never logged
            println!("PIN changed for '{username}'");
            detail = format!("'{username}'");
        }
        Cmd::Audit { by, from, to, limit, verify } => {
            if verify {
                match staff::verify_audit(&conn)? {
                    (n, None) => println!("Audit log OK: {n} entries, chain intact."),
                    (n, Some(id)) => bail!("AUDIT LOG TAMPERED: chain breaks at entry #{id} ({n} entries verified before it)"),
                }
            } else {
                let mut rows = staff::list_audit(&conn, by.as_deref(), from, to, limit)?;
                rows.reverse();
                let rows: Vec<Vec<String>> =
                    rows.into_iter().map(|r| vec![r.id.to_string(), r.at, r.username, r.action, r.detail]).collect();
                table(&["#", "When", "User", "Action", "Detail"], &rows);
            }
        }
    }

    if audited {
        staff::log(&conn, &at, who, None, action, &detail)?;
    }
    Ok(())
}
