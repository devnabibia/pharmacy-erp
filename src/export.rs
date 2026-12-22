//! CSV export, customer purchase history and verified database backups.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use clap::ValueEnum;
use rusqlite::{params, Connection, OptionalExtension};

use crate::db::{self, fmt_money};
use crate::staff;

// ---------- CSV ----------

pub enum Cell {
    /// Free text: quoted when needed, and neutralised if a spreadsheet could read it as a formula.
    Text(String),
    /// Numbers and money, written as-is (so negatives stay numeric).
    Num(String),
}

pub struct Table {
    pub headers: Vec<&'static str>,
    pub rows: Vec<Vec<Cell>>,
}

fn text(s: impl Into<String>) -> Cell {
    Cell::Text(s.into())
}
fn opt(s: Option<String>) -> Cell {
    Cell::Text(s.unwrap_or_default())
}
fn int(n: i64) -> Cell {
    Cell::Num(n.to_string())
}
fn money(c: i64) -> Cell {
    Cell::Num(fmt_money(c))
}

fn csv_cell(c: &Cell) -> String {
    let (s, guard) = match c {
        Cell::Text(s) => (s.clone(), true),
        Cell::Num(s) => (s.clone(), false),
    };
    // CSV injection: a text cell starting with = + - @ (or tab/CR) can run as a formula in Excel/Sheets.
    let s = if guard && s.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{s}") } else { s };
    if s.contains([',', '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

pub fn to_csv(t: &Table) -> String {
    let mut out = t.headers.join(",");
    out.push_str("\r\n");
    for row in &t.rows {
        out.push_str(&row.iter().map(csv_cell).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

/// Write a CSV file (UTF-8 with a BOM so Excel reads accented names correctly).
/// Refuses to overwrite unless `force`. On Unix the file is private to the owner.
pub fn write_file(path: &Path, csv: &str, force: bool) -> Result<()> {
    let mut o = OpenOptions::new();
    o.write(true);
    if force {
        o.create(true).truncate(true);
    } else {
        o.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(path).with_context(|| {
        format!("cannot write {} (if it already exists, pass --force to overwrite)", path.display())
    })?;
    f.write_all(b"\xEF\xBB\xBF")?;
    f.write_all(csv.as_bytes())?;
    Ok(())
}

// ---------- sale lines (shared by export and customer history) ----------

pub struct SaleLine {
    pub sale_id: i64,
    pub date: String,
    pub customer: String,
    pub staff: String,
    pub medicine: String,
    pub qty: i64,
    pub unit_price_cents: i64,
    pub returned: i64,
    pub rx: String,
}

pub fn sale_lines(
    conn: &Connection,
    branch: Option<i64>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    customer: Option<i64>,
) -> Result<Vec<SaleLine>> {
    let mut st = conn.prepare(
        "SELECT s.id, s.sold_at, COALESCE(c.name, ''), COALESCE(u.username, ''), m.name,
                SUM(si.quantity), si.unit_price_cents, COALESCE(s.prescription_ref, ''),
                COALESCE((SELECT SUM(ri.quantity) FROM return_items ri
                          WHERE ri.sale_item_id IN (SELECT x.id FROM sale_items x
                                WHERE x.sale_id = s.id AND x.medicine_id = m.id
                                  AND x.unit_price_cents = si.unit_price_cents)), 0)
         FROM sale_items si JOIN sales s ON s.id = si.sale_id JOIN medicines m ON m.id = si.medicine_id
         LEFT JOIN customers c ON c.id = s.customer_id LEFT JOIN staff u ON u.id = s.staff_id
         WHERE (?1 IS NULL OR s.sold_at >= ?1) AND (?2 IS NULL OR s.sold_at <= ?2)
           AND (?3 IS NULL OR s.customer_id = ?3) AND (?4 IS NULL OR s.branch_id = ?4)
         GROUP BY s.id, m.id, si.unit_price_cents
         ORDER BY s.id, m.name",
    )?;
    let rows = st
        .query_map(params![from.map(|d| d.to_string()), to.map(|d| d.to_string()), customer, branch], |r| {
            Ok(SaleLine {
                sale_id: r.get(0)?,
                date: r.get(1)?,
                customer: r.get(2)?,
                staff: r.get(3)?,
                medicine: r.get(4)?,
                qty: r.get(5)?,
                unit_price_cents: r.get(6)?,
                rx: r.get(7)?,
                returned: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn customer_info(conn: &Connection, id: i64) -> Result<(String, Option<String>)> {
    conn.query_row("SELECT name, phone FROM customers WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .with_context(|| format!("no customer with id {id}"))
}

// ---------- export tables ----------

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ExportKind {
    /// One row per medicine per sale, with refunds
    Sales,
    /// Current batches with stock
    Stock,
    /// Controlled-substance register with running balances
    Controlled,
    /// Every stock movement for every medicine (the stock ledger)
    Movements,
    /// Audit log (admin)
    Audit,
    /// Supplier invoices with balances (admin)
    Invoices,
}

pub fn build(
    conn: &Connection,
    branch: Option<i64>,
    kind: ExportKind,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    today: NaiveDate,
) -> Result<Table> {
    match kind {
        ExportKind::Sales => {
            let rows = sale_lines(conn, branch, from, to, None)?
                .into_iter()
                .map(|l| {
                    let gross = l.qty * l.unit_price_cents;
                    let net = (l.qty - l.returned) * l.unit_price_cents;
                    vec![
                        int(l.sale_id),
                        text(l.date),
                        text(l.customer),
                        text(l.staff),
                        text(l.medicine),
                        int(l.qty),
                        money(l.unit_price_cents),
                        money(gross),
                        int(l.returned),
                        money(net),
                        text(l.rx),
                    ]
                })
                .collect();
            Ok(Table {
                headers: vec![
                    "sale_id", "date", "customer", "staff", "medicine", "qty", "unit_price", "line_total",
                    "returned_qty", "net_total", "prescription_ref",
                ],
                rows,
            })
        }
        ExportKind::Stock => {
            let mut st = conn.prepare(
                "SELECT m.name, b.batch_no, b.expiry_date, b.quantity, b.cost_cents, COALESCE(s.name, '')
                 FROM batches b JOIN medicines m ON m.id = b.medicine_id
                 LEFT JOIN suppliers s ON s.id = b.supplier_id
                 WHERE b.quantity > 0 AND (?1 IS NULL OR b.branch_id = ?1) ORDER BY m.name, b.expiry_date",
            )?;
            let today_s = today.to_string();
            let rows = st
                .query_map([branch], |r| {
                    let expiry: String = r.get(2)?;
                    let qty: i64 = r.get(3)?;
                    let cost: i64 = r.get(4)?;
                    let status = if expiry < today_s { "EXPIRED" } else { "ok" };
                    Ok(vec![
                        text(r.get::<_, String>(0)?),
                        text(r.get::<_, String>(1)?),
                        text(expiry),
                        int(qty),
                        money(cost),
                        money(qty * cost),
                        text(r.get::<_, String>(5)?),
                        text(status),
                    ])
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(Table {
                headers: vec!["medicine", "batch", "expiry", "qty", "unit_cost", "stock_value", "supplier", "status"],
                rows,
            })
        }
        ExportKind::Controlled | ExportKind::Movements => {
            let rows = db::ledger(conn, branch, matches!(kind, ExportKind::Controlled), from, to)?
                .into_iter()
                .map(|r| {
                    vec![
                        text(r.date),
                        text(r.branch),
                        text(r.medicine),
                        text(r.batch),
                        text(r.kind),
                        int(r.delta),
                        int(r.balance),
                        opt(r.patient),
                        opt(r.prescription_ref),
                        opt(r.staff),
                        opt(r.note),
                    ]
                })
                .collect();
            Ok(Table {
                headers: vec!["date", "branch", "medicine", "batch", "type", "qty", "balance", "patient", "prescription_ref", "staff", "note"],
                rows,
            })
        }
        ExportKind::Invoices => {
            let rows = crate::payables::list_invoices(conn, None, false, today)?
                .into_iter()
                .map(|r| {
                    let balance = r.balance();
                    vec![
                        int(r.id),
                        text(r.supplier),
                        text(r.invoice_no),
                        text(r.issued_on),
                        text(r.due_on),
                        money(r.amount_cents),
                        money(r.paid_cents),
                        money(balance),
                        text(r.status),
                    ]
                })
                .collect();
            Ok(Table {
                headers: vec!["id", "supplier", "invoice_no", "issued", "due", "amount", "paid", "balance", "status"],
                rows,
            })
        }
        ExportKind::Audit => {
            let mut entries = staff::list_audit(conn, None, from, to, i64::MAX)?;
            entries.reverse(); // oldest first
            let rows = entries
                .into_iter()
                .map(|e| vec![int(e.id), text(e.at), text(e.username), text(e.action), text(e.detail)])
                .collect();
            Ok(Table { headers: vec!["id", "at", "user", "action", "detail"], rows })
        }
    }
}

// ---------- backup ----------

pub struct BackupInfo {
    pub audit_entries: i64,
    /// False if the copy's audit chain is already broken (the source was tampered with).
    pub audit_intact: bool,
}

/// Reject a database whose declared foreign-key relationships are already inconsistent.
pub(crate) fn verify_foreign_keys(conn: &Connection, label: &str) -> Result<()> {
    let mut statement = conn.prepare("PRAGMA foreign_key_check")?;
    let mut rows = statement.query([])?;
    if let Some(row) = rows.next()? {
        let table: String = row.get(0)?;
        let rowid: Option<i64> = row.get(1)?;
        bail!("{label} failed foreign-key check: table {table}, row {rowid:?}");
    }
    Ok(())
}

/// Write a consistent, compacted copy of the database (safe even while in use), then check the
/// copy: SQLite's own integrity check plus the audit-log chain. Never overwrites a file.
/// The copy holds patient data and PIN hashes, so on Unix it is created private to the owner.
pub fn backup(conn: &Connection, dest: &Path) -> Result<BackupInfo> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(dest)
        .with_context(|| format!("cannot create {} (it must not already exist)", dest.display()))?;
    let path = dest.to_str().context("backup path must be valid UTF-8")?;

    // VACUUM INTO accepts an existing *empty* file, which is how the private permissions survive.
    if let Err(e) = conn.execute("VACUUM INTO ?1", [path]) {
        let _ = std::fs::remove_file(dest);
        bail!("backup failed: {e}");
    }
    let copy = Connection::open(dest)?;
    let integrity: String = copy.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" {
        bail!("backup written but failed SQLite's integrity check: {integrity}");
    }
    verify_foreign_keys(&copy, "backup")?;
    let (n, bad) = staff::verify_audit(&copy)?;
    Ok(BackupInfo { audit_entries: n, audit_intact: bad.is_none() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn setup() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        db::add_supplier(&c, "Acme, Ltd", None).unwrap();
        db::add_medicine(&c, "Paracetamol", None, None, 500, 10, false, false).unwrap();
        db::add_medicine(&c, "Morphine", None, None, 3000, 1, false, true).unwrap();
        let today = d("2026-12-19");
        db::receive_stock(&c, 1, None, "Paracetamol", "P1", d("2028-01-01"), 50, 200, Some("Acme, Ltd"), today).unwrap();
        db::receive_stock(&c, 1, None, "Morphine", "M1", d("2028-01-01"), 10, 1000, None, today).unwrap();
        let ann = db::add_customer(&c, "=Ann \"Anne\", O'Neil", Some("0700")).unwrap();
        let bob = db::add_customer(&c, "Bob", None).unwrap();
        db::create_sale(&mut c, 1, None, Some(ann), &[("Paracetamol".into(), 10)], None, d("2026-12-18")).unwrap();
        let s2 = db::create_sale(&mut c, 1, None, Some(bob), &[("Paracetamol".into(), 4), ("Morphine".into(), 2)], Some("RX1"), today).unwrap();
        db::return_items(&mut c, 1, None, s2.sale_id, &[("Paracetamol".into(), 1)], "changed mind", false, today).unwrap();
        c
    }

    fn csv_row(cells: Vec<Cell>) -> String {
        let t = Table { headers: vec![], rows: vec![cells] };
        to_csv(&t).lines().nth(1).unwrap().to_string()
    }

    #[test]
    fn backup_integrity_checks_foreign_key_relationships() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             CREATE TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TABLE child(parent_id INTEGER REFERENCES parent(id));
             INSERT INTO child(parent_id) VALUES (99);"
        ).unwrap();
        assert!(verify_foreign_keys(&conn, "test database").unwrap_err().to_string().contains("foreign-key check"));
        conn.execute("DELETE FROM child", []).unwrap();
        assert!(verify_foreign_keys(&conn, "clean database").is_ok());
    }

    #[test]
    fn csv_quoting_and_formula_guard() {
        assert_eq!(csv_row(vec![text("a,b"), text("say \"hi\""), text("plain")]), "\"a,b\",\"say \"\"hi\"\"\",plain");
        assert_eq!(csv_row(vec![text("=SUM(A1)"), text("+1"), text("@x"), text("-5 mg")]), "'=SUM(A1),'+1,'@x,'-5 mg");
        assert_eq!(csv_row(vec![int(-5), money(1250)]), "-5,12.50", "numbers are never altered");
        assert_eq!(csv_row(vec![text(" padded ")]), "\" padded \"");
        let t = Table { headers: vec!["h"], rows: vec![vec![text("two\nlines")]] };
        assert_eq!(to_csv(&t), "h\r\n\"two\nlines\"\r\n");
    }

    #[test]
    fn sales_export_has_refunds_and_filters() {
        let c = setup();
        let all = sale_lines(&c, None, None, None, None).unwrap();
        assert_eq!(all.len(), 3);
        let para2 = all.iter().find(|l| l.sale_id == 2 && l.medicine == "Paracetamol").unwrap();
        assert_eq!((para2.qty, para2.returned, para2.rx.as_str(), para2.customer.as_str()), (4, 1, "RX1", "Bob"));

        assert_eq!(sale_lines(&c, None, Some(d("2026-12-19")), None, None).unwrap().len(), 2);
        assert_eq!(sale_lines(&c, None, None, Some(d("2026-12-18")), None).unwrap().len(), 1);
        assert_eq!(sale_lines(&c, None, None, None, Some(2)).unwrap().len(), 2);

        let t = build(&c, None, ExportKind::Sales, None, None, d("2026-12-19")).unwrap();
        let csv = to_csv(&t);
        assert!(csv.starts_with("sale_id,date,customer,staff,medicine,qty,unit_price,line_total,returned_qty,net_total,prescription_ref\r\n"));
        // Customer name starts with '=' and contains quotes/commas: neutralised and quoted.
        assert!(csv.contains("\"'=Ann \"\"Anne\"\", O'Neil\""), "{csv}");
        assert!(csv.contains("2,2026-12-19,Bob,,Paracetamol,4,5.00,20.00,1,15.00,RX1"), "{csv}");
    }

    #[test]
    fn stock_controlled_and_audit_exports() {
        let c = setup();
        let today = d("2026-12-19");
        let stock = to_csv(&build(&c, None, ExportKind::Stock, None, None, today).unwrap());
        assert!(stock.contains("Morphine,M1,2028-01-01,8,10.00,80.00,,ok"), "{stock}");
        assert!(stock.contains("Paracetamol,P1,2028-01-01,36,2.00,72.00,\"Acme, Ltd\",ok"), "{stock}");

        let reg = to_csv(&build(&c, None, ExportKind::Controlled, None, None, today).unwrap());
        assert!(reg.starts_with("date,branch,medicine,batch,type,qty,balance,patient,prescription_ref,staff,note\r\n"), "{reg}");
        assert!(reg.contains("2026-12-19,MAIN,Morphine,M1,receive,10,10,,,,"), "{reg}");
        assert!(reg.contains("2026-12-19,MAIN,Morphine,M1,sale,-2,8,Bob,RX1,,"), "{reg}");
        let all = to_csv(&build(&c, None, ExportKind::Movements, None, None, today).unwrap());
        assert!(all.contains("Paracetamol,P1,sale,-4,"), "ordinary medicines are in the full ledger: {all}");
        assert!(!reg.contains("Paracetamol"), "but not in the controlled register");

        staff::log(&c, "2026-12-19 10:00:00", None, Some("x"), "first", "").unwrap();
        staff::log(&c, "2026-12-19 11:00:00", None, Some("x"), "second", "").unwrap();
        let audit = to_csv(&build(&c, None, ExportKind::Audit, None, None, today).unwrap());
        let first = audit.find("first").unwrap();
        let second = audit.find("second").unwrap();
        assert!(first < second, "audit export is oldest-first");
    }

    #[test]
    fn customer_history_and_unknown_customer() {
        let c = setup();
        let (name, phone) = customer_info(&c, 1).unwrap();
        assert_eq!(phone.as_deref(), Some("0700"));
        assert!(name.contains("Ann"));
        assert!(customer_info(&c, 99).is_err());
        let lines = sale_lines(&c, None, None, None, Some(2)).unwrap();
        let net: i64 = lines.iter().map(|l| (l.qty - l.returned) * l.unit_price_cents).sum();
        assert_eq!(net, 3 * 500 + 2 * 3000);
    }

    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("pharmacy-test-{}-{tag}", std::process::id()))
    }

    #[test]
    fn backup_is_verified_private_and_never_overwrites() {
        let c = setup();
        staff::log(&c, "2026-12-19 10:00:00", None, Some("x"), "a", "").unwrap();
        let path = temp_path("backup.db");
        let _ = std::fs::remove_file(&path);

        let info = backup(&c, &path).unwrap();
        assert_eq!((info.audit_entries, info.audit_intact), (1, true));
        let copy = Connection::open(&path).unwrap();
        let n: i64 = copy.query_row("SELECT COUNT(*) FROM medicines", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(backup(&c, &path).is_err(), "must not overwrite an existing file");
        drop(copy);
        std::fs::remove_file(&path).unwrap();

        // A source whose audit chain is broken is still backed up, but flagged.
        c.execute("UPDATE audit_log SET detail = 'edited'", []).unwrap();
        let info = backup(&c, &path).unwrap();
        assert!(!info.audit_intact);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn csv_file_has_bom_and_refuses_overwrite_without_force() {
        let path = temp_path("out.csv");
        let _ = std::fs::remove_file(&path);
        write_file(&path, "a,b\r\n", false).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..3], b"\xEF\xBB\xBF");
        assert!(write_file(&path, "x", false).is_err());
        write_file(&path, "x\r\n", true).unwrap();
        assert_eq!(&std::fs::read(&path).unwrap()[3..], b"x\r\n");
        std::fs::remove_file(&path).unwrap();
    }
}
