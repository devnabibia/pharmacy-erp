//! Data layer: schema and all business operations.
//!
//! Money is stored as integer cents to avoid floating point errors.
//! Dates are stored as ISO `YYYY-MM-DD` strings, which sort correctly as text.

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension};

use crate::staff::{Role, Staff};

pub fn open(path: &str) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("cannot open database {path}"))?;
    init(&conn)?;
    Ok(conn)
}

pub fn init(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        PRAGMA foreign_keys = ON;

        CREATE TABLE IF NOT EXISTS branches (
            id     INTEGER PRIMARY KEY,
            code   TEXT NOT NULL UNIQUE COLLATE NOCASE,
            name   TEXT NOT NULL,
            active INTEGER NOT NULL DEFAULT 1
        );

        CREATE TABLE IF NOT EXISTS staff (
            id              INTEGER PRIMARY KEY,
            username        TEXT NOT NULL UNIQUE COLLATE NOCASE,
            full_name       TEXT NOT NULL,
            role            TEXT NOT NULL CHECK (role IN ('assistant', 'pharmacist', 'admin')),
            pin_salt        TEXT NOT NULL,
            pin_hash        TEXT NOT NULL,
            active          INTEGER NOT NULL DEFAULT 1,
            failed_attempts INTEGER NOT NULL DEFAULT 0,
            locked_until    INTEGER NOT NULL DEFAULT 0,
            branch_id       INTEGER REFERENCES branches(id)
        );

        CREATE TABLE IF NOT EXISTS sessions (
            token_hash TEXT PRIMARY KEY,
            staff_id   INTEGER NOT NULL REFERENCES staff(id),
            created_at INTEGER NOT NULL,
            last_seen  INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS audit_log (
            id        INTEGER PRIMARY KEY,
            at        TEXT NOT NULL,
            staff_id  INTEGER REFERENCES staff(id),
            username  TEXT NOT NULL,
            action    TEXT NOT NULL,
            detail    TEXT NOT NULL DEFAULT '',
            prev_hash TEXT NOT NULL,
            hash      TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS branch_reorder_levels (
            branch_id     INTEGER NOT NULL REFERENCES branches(id),
            medicine_id   INTEGER NOT NULL REFERENCES medicines(id),
            reorder_level INTEGER NOT NULL CHECK (reorder_level >= 0),
            PRIMARY KEY (branch_id, medicine_id)
        );

        CREATE TABLE IF NOT EXISTS suppliers (
            id    INTEGER PRIMARY KEY,
            name  TEXT NOT NULL UNIQUE COLLATE NOCASE,
            phone TEXT
        );

        CREATE TABLE IF NOT EXISTS medicines (
            id                    INTEGER PRIMARY KEY,
            name                  TEXT NOT NULL UNIQUE COLLATE NOCASE,
            generic_name          TEXT,
            category              TEXT,
            unit_price_cents      INTEGER NOT NULL CHECK (unit_price_cents >= 0),
            reorder_level         INTEGER NOT NULL DEFAULT 10 CHECK (reorder_level >= 0),
            requires_prescription INTEGER NOT NULL DEFAULT 0,
            controlled            INTEGER NOT NULL DEFAULT 0,
            barcode               TEXT
        );

        CREATE TABLE IF NOT EXISTS batches (
            id          INTEGER PRIMARY KEY,
            medicine_id INTEGER NOT NULL REFERENCES medicines(id),
            supplier_id INTEGER REFERENCES suppliers(id),
            batch_no    TEXT NOT NULL,
            expiry_date TEXT NOT NULL,
            quantity    INTEGER NOT NULL CHECK (quantity >= 0),
            cost_cents  INTEGER NOT NULL CHECK (cost_cents >= 0),
            received_at TEXT NOT NULL,
            branch_id   INTEGER NOT NULL DEFAULT 1 REFERENCES branches(id),
            UNIQUE (branch_id, medicine_id, batch_no)
        );

        CREATE TABLE IF NOT EXISTS meta (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS stock_movements (
            id          INTEGER PRIMARY KEY,
            at          TEXT NOT NULL,
            branch_id   INTEGER NOT NULL REFERENCES branches(id),
            medicine_id INTEGER NOT NULL REFERENCES medicines(id),
            batch_id    INTEGER NOT NULL REFERENCES batches(id),
            kind        TEXT NOT NULL CHECK (kind IN
                        ('opening', 'receive', 'sale', 'return', 'return_disposed', 'adjust', 'write_off',
                         'transfer_out', 'transfer_in')),
            delta       INTEGER NOT NULL CHECK (delta <> 0 OR kind = 'return_disposed'),
            ref_id      INTEGER,
            staff_id    INTEGER REFERENCES staff(id),
            note        TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_movements_batch ON stock_movements(batch_id);
        CREATE INDEX IF NOT EXISTS idx_movements_med ON stock_movements(branch_id, medicine_id, id);
        CREATE TRIGGER IF NOT EXISTS stock_movements_no_update BEFORE UPDATE ON stock_movements
            BEGIN SELECT RAISE(ABORT, 'the stock ledger is append-only'); END;
        CREATE TRIGGER IF NOT EXISTS stock_movements_no_delete BEFORE DELETE ON stock_movements
            BEGIN SELECT RAISE(ABORT, 'the stock ledger is append-only'); END;

        CREATE TABLE IF NOT EXISTS stock_transfers (
            id            INTEGER PRIMARY KEY,
            at            TEXT NOT NULL,
            from_branch   INTEGER NOT NULL REFERENCES branches(id),
            to_branch     INTEGER NOT NULL REFERENCES branches(id),
            from_batch_id INTEGER NOT NULL REFERENCES batches(id),
            to_batch_id   INTEGER NOT NULL REFERENCES batches(id),
            quantity      INTEGER NOT NULL CHECK (quantity > 0),
            staff_id      INTEGER REFERENCES staff(id)
        );

        CREATE TABLE IF NOT EXISTS purchase_orders (
            id          INTEGER PRIMARY KEY,
            supplier_id INTEGER NOT NULL REFERENCES suppliers(id),
            status      TEXT NOT NULL DEFAULT 'draft'
                        CHECK (status IN ('draft', 'ordered', 'received', 'cancelled')),
            created_at  TEXT NOT NULL,
            ordered_at  TEXT,
            note        TEXT,
            created_by  INTEGER REFERENCES staff(id),
            branch_id   INTEGER NOT NULL DEFAULT 1 REFERENCES branches(id)
        );

        CREATE TABLE IF NOT EXISTS po_lines (
            id              INTEGER PRIMARY KEY,
            po_id           INTEGER NOT NULL REFERENCES purchase_orders(id),
            medicine_id     INTEGER NOT NULL REFERENCES medicines(id),
            qty_ordered     INTEGER NOT NULL CHECK (qty_ordered > 0),
            unit_cost_cents INTEGER NOT NULL CHECK (unit_cost_cents >= 0),
            qty_received    INTEGER NOT NULL DEFAULT 0,
            UNIQUE (po_id, medicine_id)
        );

        CREATE TABLE IF NOT EXISTS supplier_invoices (
            id           INTEGER PRIMARY KEY,
            supplier_id  INTEGER NOT NULL REFERENCES suppliers(id),
            invoice_no   TEXT NOT NULL,
            po_id        INTEGER REFERENCES purchase_orders(id),
            issued_on    TEXT NOT NULL,
            due_on       TEXT NOT NULL,
            amount_cents INTEGER NOT NULL CHECK (amount_cents > 0),
            status       TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'void')),
            note         TEXT,
            created_by   INTEGER REFERENCES staff(id),
            created_at   TEXT NOT NULL,
            UNIQUE (supplier_id, invoice_no)
        );

        CREATE TABLE IF NOT EXISTS supplier_payments (
            id           INTEGER PRIMARY KEY,
            invoice_id   INTEGER NOT NULL REFERENCES supplier_invoices(id),
            paid_on      TEXT NOT NULL,
            amount_cents INTEGER NOT NULL CHECK (amount_cents > 0),
            method       TEXT NOT NULL,
            reference    TEXT,
            paid_by      INTEGER REFERENCES staff(id)
        );

        CREATE TABLE IF NOT EXISTS customer_allergies (
            id          INTEGER PRIMARY KEY,
            customer_id INTEGER NOT NULL REFERENCES customers(id),
            substance   TEXT NOT NULL,
            note        TEXT,
            recorded_at TEXT NOT NULL,
            recorded_by INTEGER REFERENCES staff(id),
            UNIQUE (customer_id, substance)
        );

        CREATE TABLE IF NOT EXISTS interaction_rules (
            id          INTEGER PRIMARY KEY,
            substance_a TEXT NOT NULL,
            substance_b TEXT NOT NULL,
            severity    TEXT NOT NULL CHECK (severity IN ('minor', 'moderate', 'major', 'contraindicated')),
            note        TEXT,
            UNIQUE (substance_a, substance_b)
        );

        CREATE TABLE IF NOT EXISTS customers (
            id    INTEGER PRIMARY KEY,
            name  TEXT NOT NULL,
            phone TEXT
        );

        CREATE TABLE IF NOT EXISTS sales (
            id               INTEGER PRIMARY KEY,
            customer_id      INTEGER REFERENCES customers(id),
            sold_at          TEXT NOT NULL,
            total_cents      INTEGER NOT NULL,
            prescription_ref TEXT,
            staff_id         INTEGER REFERENCES staff(id),
            branch_id        INTEGER NOT NULL DEFAULT 1 REFERENCES branches(id),
            safety_override  TEXT
        );

        CREATE TABLE IF NOT EXISTS sale_items (
            id               INTEGER PRIMARY KEY,
            sale_id          INTEGER NOT NULL REFERENCES sales(id),
            medicine_id      INTEGER NOT NULL REFERENCES medicines(id),
            batch_id         INTEGER NOT NULL REFERENCES batches(id),
            quantity         INTEGER NOT NULL CHECK (quantity > 0),
            unit_price_cents INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS returns (
            id           INTEGER PRIMARY KEY,
            sale_id      INTEGER NOT NULL REFERENCES sales(id),
            returned_at  TEXT NOT NULL,
            refund_cents INTEGER NOT NULL DEFAULT 0,
            reason       TEXT NOT NULL,
            staff_id     INTEGER REFERENCES staff(id)
        );

        CREATE TABLE IF NOT EXISTS return_items (
            id           INTEGER PRIMARY KEY,
            return_id    INTEGER NOT NULL REFERENCES returns(id),
            sale_item_id INTEGER NOT NULL REFERENCES sale_items(id),
            quantity     INTEGER NOT NULL CHECK (quantity > 0),
            restocked    INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS stock_adjustments (
            id          INTEGER PRIMARY KEY,
            batch_id    INTEGER NOT NULL REFERENCES batches(id),
            delta       INTEGER NOT NULL CHECK (delta <> 0),
            reason      TEXT NOT NULL,
            adjusted_at TEXT NOT NULL,
            staff_id    INTEGER REFERENCES staff(id)
        );
        ",
    )?;
    // Migrations for databases created by earlier versions.
    add_column_if_missing(conn, "medicines", "controlled", "INTEGER NOT NULL DEFAULT 0")?;
    add_column_if_missing(conn, "medicines", "barcode", "TEXT")?;
    conn.execute("CREATE UNIQUE INDEX IF NOT EXISTS idx_medicines_barcode ON medicines(barcode) WHERE barcode IS NOT NULL AND barcode <> ''", [])?;
    add_column_if_missing(conn, "sales", "staff_id", "INTEGER REFERENCES staff(id)")?;
    add_column_if_missing(conn, "returns", "staff_id", "INTEGER REFERENCES staff(id)")?;
    add_column_if_missing(conn, "stock_adjustments", "staff_id", "INTEGER REFERENCES staff(id)")?;
    conn.execute("INSERT OR IGNORE INTO branches (id, code, name) VALUES (1, 'MAIN', 'Main branch')", [])?;
    // (SQLite only allows adding a REFERENCES column with a NULL default, so these two skip the FK.)
    add_column_if_missing(conn, "sales", "branch_id", "INTEGER NOT NULL DEFAULT 1")?;
    add_column_if_missing(conn, "purchase_orders", "branch_id", "INTEGER NOT NULL DEFAULT 1")?;
    add_column_if_missing(conn, "staff", "branch_id", "INTEGER REFERENCES branches(id)")?;
    add_column_if_missing(conn, "sales", "safety_override", "TEXT")?;
    migrate_batches_to_branches(conn)?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_batches_branch_med_exp ON batches(branch_id, medicine_id, expiry_date)",
        [],
    )?;
    // Stock that existed before the ledger did gets one 'opening' entry, once. (Doing this on every
    // start would silently legitimise batches inserted behind the program's back.)
    let started: i64 = conn.query_row("SELECT COUNT(*) FROM meta WHERE key = 'ledger_started'", [], |r| r.get(0))?;
    if started == 0 {
        conn.execute(
            "INSERT INTO stock_movements (at, branch_id, medicine_id, batch_id, kind, delta, note)
             SELECT date('now', 'localtime'), b.branch_id, b.medicine_id, b.id, 'opening', b.quantity,
                    'opening balance when the stock ledger was introduced'
             FROM batches b WHERE b.quantity > 0",
            [],
        )?;
        conn.execute("INSERT INTO meta (key, value) VALUES ('ledger_started', date('now', 'localtime'))", [])?;
    }
    Ok(())
}

/// Databases from before branches existed have `UNIQUE (medicine_id, batch_no)` on batches, which
/// SQLite cannot alter in place, so the table is rebuilt (all existing stock goes to branch 1).
fn migrate_batches_to_branches(conn: &Connection) -> Result<()> {
    let has: i64 =
        conn.query_row("SELECT COUNT(*) FROM pragma_table_info('batches') WHERE name = 'branch_id'", [], |r| r.get(0))?;
    if has > 0 {
        return Ok(());
    }
    conn.execute_batch("PRAGMA foreign_keys = OFF; BEGIN;")?;
    let rebuilt = conn.execute_batch(
        "CREATE TABLE batches_new (
            id          INTEGER PRIMARY KEY,
            medicine_id INTEGER NOT NULL REFERENCES medicines(id),
            supplier_id INTEGER REFERENCES suppliers(id),
            batch_no    TEXT NOT NULL,
            expiry_date TEXT NOT NULL,
            quantity    INTEGER NOT NULL CHECK (quantity >= 0),
            cost_cents  INTEGER NOT NULL CHECK (cost_cents >= 0),
            received_at TEXT NOT NULL,
            branch_id   INTEGER NOT NULL DEFAULT 1 REFERENCES branches(id),
            UNIQUE (branch_id, medicine_id, batch_no)
         );
         INSERT INTO batches_new (id, medicine_id, supplier_id, batch_no, expiry_date, quantity, cost_cents, received_at, branch_id)
            SELECT id, medicine_id, supplier_id, batch_no, expiry_date, quantity, cost_cents, received_at, 1 FROM batches;
         DROP TABLE batches;
         ALTER TABLE batches_new RENAME TO batches;
         COMMIT;",
    );
    if let Err(e) = rebuilt {
        let _ = conn.execute_batch("ROLLBACK;");
        let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
        return Err(e).context("could not upgrade the batches table for branch support");
    }
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(())
}

fn add_column_if_missing(conn: &Connection, table: &str, column: &str, ddl: &str) -> Result<()> {
    let n: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
        [column],
        |r| r.get(0),
    )?;
    if n == 0 {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}"), [])?;
    }
    Ok(())
}

// ---------- money helpers ----------

/// Parse "12.50", "12.5", "12" into cents.
pub fn parse_money(s: &str) -> Result<i64> {
    let s = s.trim();
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    if whole.is_empty() && frac.is_empty() || frac.len() > 2 {
        bail!("invalid amount '{s}' (use e.g. 12.50)");
    }
    let w: i64 = if whole.is_empty() { 0 } else { whole.parse().with_context(|| format!("invalid amount '{s}'"))? };
    let f: i64 = if frac.is_empty() { 0 } else { frac.parse().with_context(|| format!("invalid amount '{s}'"))? };
    let f = if frac.len() == 1 { f * 10 } else { f };
    if w < 0 {
        bail!("amount cannot be negative");
    }
    Ok(w * 100 + f)
}

pub fn fmt_money(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

// ---------- medicines ----------

pub struct MedicineRow {
    pub id: i64,
    pub name: String,
    pub generic_name: Option<String>,
    pub category: Option<String>,
    pub price_cents: i64,
    pub reorder_level: i64,
    pub rx: bool,
    pub controlled: bool,
    pub barcode: Option<String>,
    pub in_stock: i64,
}

#[allow(clippy::too_many_arguments)]
pub fn add_medicine(
    conn: &Connection,
    name: &str,
    generic: Option<&str>,
    category: Option<&str>,
    price_cents: i64,
    reorder_level: i64,
    rx: bool,
    controlled: bool,
) -> Result<i64> {
    // A controlled substance is always prescription-only.
    let rx = rx || controlled;
    conn.execute(
        "INSERT INTO medicines (name, generic_name, category, unit_price_cents, reorder_level, requires_prescription, controlled)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![name, generic, category, price_cents, reorder_level, rx, controlled],
    )
    .with_context(|| format!("could not add medicine '{name}' (does it already exist?)"))?;
    Ok(conn.last_insert_rowid())
}

pub fn set_medicine_barcode(conn: &Connection, medicine_id: i64, barcode: Option<&str>) -> Result<()> {
    conn.execute("UPDATE medicines SET barcode = ?1 WHERE id = ?2", params![barcode, medicine_id])
        .context("could not save medicine barcode")?;
    Ok(())
}

pub fn list_medicines(conn: &Connection, branch: Option<i64>, query: Option<&str>, today: NaiveDate) -> Result<Vec<MedicineRow>> {
    let like = format!("%{}%", query.unwrap_or(""));
    let mut st = conn.prepare(
        "SELECT m.id, m.name, m.generic_name, m.category, m.unit_price_cents,
                COALESCE((SELECT r.reorder_level FROM branch_reorder_levels r
                          WHERE r.medicine_id = m.id AND r.branch_id = ?3), m.reorder_level),
                m.requires_prescription,
                COALESCE((SELECT SUM(b.quantity) FROM batches b
                          WHERE b.medicine_id = m.id AND b.expiry_date >= ?2
                            AND (?3 IS NULL OR b.branch_id = ?3)), 0),
                m.controlled, m.barcode
         FROM medicines m
         WHERE m.name LIKE ?1 OR m.generic_name LIKE ?1 OR m.category LIKE ?1 OR m.barcode = ?4
         ORDER BY m.name",
    )?;
    let rows = st
        .query_map(params![like, today.to_string(), branch, query.unwrap_or("")], |r| {
            Ok(MedicineRow {
                id: r.get(0)?,
                name: r.get(1)?,
                generic_name: r.get(2)?,
                category: r.get(3)?,
                price_cents: r.get(4)?,
                reorder_level: r.get(5)?,
                rx: r.get(6)?,
                in_stock: r.get(7)?,
                controlled: r.get(8)?,
                barcode: r.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(crate) fn medicine_id(conn: &Connection, name: &str) -> Result<i64> {
    conn.query_row("SELECT id FROM medicines WHERE name = ?1", [name], |r| r.get(0))
        .optional()?
        .with_context(|| format!("unknown medicine '{name}'"))
}

// ---------- suppliers & stock ----------

pub fn add_supplier(conn: &Connection, name: &str, phone: Option<&str>) -> Result<i64> {
    conn.execute("INSERT INTO suppliers (name, phone) VALUES (?1, ?2)", params![name, phone])
        .with_context(|| format!("could not add supplier '{name}'"))?;
    Ok(conn.last_insert_rowid())
}

pub fn list_suppliers(conn: &Connection) -> Result<Vec<(i64, String, Option<String>)>> {
    let mut st = conn.prepare("SELECT id, name, phone FROM suppliers ORDER BY name")?;
    let rows = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[allow(clippy::too_many_arguments)]
/// Append a row to the stock ledger for a change to one batch. `delta` is signed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_movement(
    conn: &Connection,
    at: NaiveDate,
    branch: i64,
    batch_id: i64,
    kind: &str,
    delta: i64,
    ref_id: Option<i64>,
    staff: Option<&Staff>,
    note: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO stock_movements (at, branch_id, medicine_id, batch_id, kind, delta, ref_id, staff_id, note)
         SELECT ?1, ?2, medicine_id, id, ?3, ?4, ?5, ?6, ?7 FROM batches WHERE id = ?8",
        params![at.to_string(), branch, kind, delta, ref_id, staff.map(|s| s.id), note, batch_id],
    )?;
    Ok(())
}

/// Receive stock into a batch (creating it, or topping up the same batch number). The quantity
/// change and its ledger entry are saved together or not at all.
#[allow(clippy::too_many_arguments)]
pub fn receive_stock(
    conn: &Connection,
    branch: i64,
    staff: Option<&Staff>,
    medicine: &str,
    batch_no: &str,
    expiry: NaiveDate,
    qty: i64,
    cost_cents: i64,
    supplier: Option<&str>,
    today: NaiveDate,
) -> Result<i64> {
    conn.execute_batch("SAVEPOINT receive_stock")?;
    match receive_stock_inner(conn, branch, staff, medicine, batch_no, expiry, qty, cost_cents, supplier, today) {
        Ok(id) => {
            conn.execute_batch("RELEASE receive_stock")?;
            Ok(id)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO receive_stock; RELEASE receive_stock");
            Err(e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn receive_stock_inner(
    conn: &Connection,
    branch: i64,
    staff: Option<&Staff>,
    medicine: &str,
    batch_no: &str,
    expiry: NaiveDate,
    qty: i64,
    cost_cents: i64,
    supplier: Option<&str>,
    today: NaiveDate,
) -> Result<i64> {
    if qty <= 0 {
        bail!("quantity must be positive");
    }
    if expiry < today {
        bail!("refusing to receive stock that is already expired ({expiry})");
    }
    crate::branches::require_active(conn, branch)?;
    let med_id = medicine_id(conn, medicine)?;
    let sup_id: Option<i64> = match supplier {
        Some(s) => Some(
            conn.query_row("SELECT id FROM suppliers WHERE name = ?1", [s], |r| r.get(0))
                .optional()?
                .with_context(|| format!("unknown supplier '{s}' (add it first)"))?,
        ),
        None => None,
    };
    // Same batch number arriving again tops up the existing batch.
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, expiry_date FROM batches WHERE medicine_id = ?1 AND batch_no = ?2 AND branch_id = ?3",
            params![med_id, batch_no, branch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, exp)) = existing {
        if exp != expiry.to_string() {
            bail!("batch {batch_no} already exists with a different expiry date ({exp})");
        }
        conn.execute("UPDATE batches SET quantity = quantity + ?1 WHERE id = ?2", params![qty, id])?;
        record_movement(conn, today, branch, id, "receive", qty, None, staff, None)?;
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO batches (medicine_id, supplier_id, batch_no, expiry_date, quantity, cost_cents, received_at, branch_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![med_id, sup_id, batch_no, expiry.to_string(), qty, cost_cents, today.to_string(), branch],
    )?;
    let id = conn.last_insert_rowid();
    record_movement(conn, today, branch, id, "receive", qty, None, staff, None)?;
    Ok(id)
}

pub struct BatchRow {
    pub medicine: String,
    pub batch_no: String,
    pub expiry: String,
    pub quantity: i64,
    pub cost_cents: i64,
}

pub fn list_batches(conn: &Connection, branch: Option<i64>, medicine: Option<&str>) -> Result<Vec<BatchRow>> {
    let like = format!("%{}%", medicine.unwrap_or(""));
    let mut st = conn.prepare(
        "SELECT m.name, b.batch_no, b.expiry_date, b.quantity, b.cost_cents
         FROM batches b JOIN medicines m ON m.id = b.medicine_id
         WHERE m.name LIKE ?1 AND b.quantity > 0 AND (?2 IS NULL OR b.branch_id = ?2)
         ORDER BY m.name, b.expiry_date",
    )?;
    let rows = st
        .query_map(params![like, branch], |r| {
            Ok(BatchRow {
                medicine: r.get(0)?,
                batch_no: r.get(1)?,
                expiry: r.get(2)?,
                quantity: r.get(3)?,
                cost_cents: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ---------- customers ----------

pub fn add_customer(conn: &Connection, name: &str, phone: Option<&str>) -> Result<i64> {
    conn.execute("INSERT INTO customers (name, phone) VALUES (?1, ?2)", params![name, phone])?;
    Ok(conn.last_insert_rowid())
}

pub fn list_customers(conn: &Connection) -> Result<Vec<(i64, String, Option<String>)>> {
    let mut st = conn.prepare("SELECT id, name, phone FROM customers ORDER BY name")?;
    let rows = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ---------- sales ----------

#[derive(Debug)]
pub struct ReceiptLine {
    pub medicine: String,
    pub quantity: i64,
    pub unit_price_cents: i64,
}

#[derive(Debug)]
pub struct Receipt {
    pub sale_id: i64,
    pub branch: String,
    pub date: String,
    pub customer: Option<String>,
    pub served_by: Option<String>,
    pub prescription_ref: Option<String>,
    /// Set when a pharmacist overrode safety warnings for this sale: their reason and the warnings.
    pub safety_override: Option<String>,
    pub lines: Vec<ReceiptLine>,
    pub total_cents: i64,
}

/// Create a sale atomically. Stock is drawn from the earliest-expiring non-expired
/// batches first (FEFO). If anything fails, nothing is committed.
#[cfg(test)]
pub fn create_sale(
    conn: &mut Connection,
    branch: i64,
    staff: Option<&Staff>,
    customer: Option<i64>,
    items: &[(String, i64)],
    prescription_ref: Option<&str>,
    today: NaiveDate,
) -> Result<Receipt> {
    create_sale_checked(conn, branch, staff, customer, items, prescription_ref, None, today)
}

/// Like [`create_sale`], but with a safety override. If allergy or interaction warnings exist
/// (see `safety`), the sale is refused with a `SafetyBlock` error unless a pharmacist (or admin)
/// supplies a reason, which is then stored on the sale.
#[allow(clippy::too_many_arguments)]
pub fn create_sale_checked(
    conn: &mut Connection,
    branch: i64,
    staff: Option<&Staff>,
    customer: Option<i64>,
    items: &[(String, i64)],
    prescription_ref: Option<&str>,
    override_reason: Option<&str>,
    today: NaiveDate,
) -> Result<Receipt> {
    if items.is_empty() {
        bail!("a sale needs at least one item");
    }
    let tx = conn.transaction()?;
    crate::branches::require_active(&tx, branch)?;
    let today_s = today.to_string();

    let mut override_note: Option<String> = None;
    let names: Vec<String> = items.iter().map(|(n, _)| n.clone()).collect();
    let warnings = crate::safety::check_basket(&tx, customer, &names, today)?;
    if !warnings.is_empty() {
        match override_reason.map(str::trim).filter(|r| !r.is_empty()) {
            None => return Err(crate::safety::SafetyBlock(warnings).into()),
            Some(reason) => {
                if staff.map_or(false, |s| s.role < Role::Pharmacist) {
                    bail!("only a pharmacist or admin may override safety warnings");
                }
                override_note = Some(format!("{reason} | {}", crate::safety::summary(&warnings)));
            }
        }
    }

    tx.execute(
        "INSERT INTO sales (customer_id, sold_at, total_cents, prescription_ref, staff_id, branch_id, safety_override)
         VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6)",
        params![customer, today_s, prescription_ref, staff.map(|s| s.id), branch, override_note],
    )
    .context("could not create sale (does the customer exist?)")?;
    let sale_id = tx.last_insert_rowid();

    let mut lines: Vec<ReceiptLine> = Vec::new();
    let mut total = 0i64;

    for (name, qty) in items {
        if *qty <= 0 {
            bail!("quantity for '{name}' must be positive");
        }
        let (med_id, med_name, price, rx, controlled): (i64, String, i64, bool, bool) = tx
            .query_row(
                "SELECT id, name, unit_price_cents, requires_prescription, controlled FROM medicines WHERE name = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
            .with_context(|| format!("unknown medicine '{name}'"))?;

        if rx && prescription_ref.map_or(true, |p| p.trim().is_empty()) {
            bail!("'{med_name}' is prescription-only: supply a prescription reference with --rx");
        }
        if controlled && customer.is_none() {
            bail!("'{med_name}' is a controlled substance: a registered customer (--customer) is required");
        }
        if controlled && staff.map_or(false, |s| s.role < Role::Pharmacist) {
            bail!("'{med_name}' is a controlled substance: only a pharmacist or admin may dispense it");
        }

        let batches: Vec<(i64, i64)> = {
            let mut st = tx.prepare(
                "SELECT id, quantity FROM batches
                 WHERE medicine_id = ?1 AND quantity > 0 AND expiry_date >= ?2 AND branch_id = ?3
                 ORDER BY expiry_date, id",
            )?;
            let rows = st
                .query_map(params![med_id, today_s, branch], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let mut remaining = *qty;
        for (batch_id, available) in batches {
            if remaining == 0 {
                break;
            }
            let take = available.min(remaining);
            tx.execute("UPDATE batches SET quantity = quantity - ?1 WHERE id = ?2", params![take, batch_id])?;
            record_movement(&tx, today, branch, batch_id, "sale", -take, Some(sale_id), staff, None)?;
            tx.execute(
                "INSERT INTO sale_items (sale_id, medicine_id, batch_id, quantity, unit_price_cents)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![sale_id, med_id, batch_id, take, price],
            )?;
            remaining -= take;
        }
        if remaining > 0 {
            bail!("insufficient unexpired stock for '{med_name}': short by {remaining}");
        }

        total += price * qty;
        lines.push(ReceiptLine { medicine: med_name, quantity: *qty, unit_price_cents: price });
    }

    tx.execute("UPDATE sales SET total_cents = ?1 WHERE id = ?2", params![total, sale_id])?;
    let customer_name: Option<String> = match customer {
        Some(id) => tx.query_row("SELECT name FROM customers WHERE id = ?1", [id], |r| r.get(0)).optional()?,
        None => None,
    };
    let branch_name: String = tx.query_row("SELECT name FROM branches WHERE id = ?1", [branch], |r| r.get(0))?;
    tx.commit()?;

    Ok(Receipt {
        sale_id,
        branch: branch_name,
        safety_override: override_note,
        date: today_s,
        customer: customer_name,
        served_by: staff.map(|s| s.username.clone()),
        prescription_ref: prescription_ref.map(str::to_owned),
        lines,
        total_cents: total,
    })
}

pub fn get_receipt(conn: &Connection, sale_id: i64) -> Result<Receipt> {
    let (date, cust, rx, total, served_by, branch, safety_override): (
        String,
        Option<String>,
        Option<String>,
        i64,
        Option<String>,
        String,
        Option<String>,
    ) = conn
        .query_row(
            "SELECT s.sold_at, c.name, s.prescription_ref, s.total_cents, u.username, br.name, s.safety_override
             FROM sales s LEFT JOIN customers c ON c.id = s.customer_id
             JOIN branches br ON br.id = s.branch_id
             LEFT JOIN staff u ON u.id = s.staff_id WHERE s.id = ?1",
            [sale_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?
        .with_context(|| format!("no sale with id {sale_id}"))?;
    let mut st = conn.prepare(
        "SELECT m.name, SUM(i.quantity), i.unit_price_cents
         FROM sale_items i JOIN medicines m ON m.id = i.medicine_id
         WHERE i.sale_id = ?1 GROUP BY m.id, i.unit_price_cents ORDER BY m.name",
    )?;
    let lines = st
        .query_map([sale_id], |r| {
            Ok(ReceiptLine { medicine: r.get(0)?, quantity: r.get(1)?, unit_price_cents: r.get(2)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Receipt {
        sale_id,
        branch,
        date,
        customer: cust,
        served_by,
        prescription_ref: rx,
        safety_override,
        lines,
        total_cents: total,
    })
}

/// Which branch a sale was made at.
pub fn sale_branch(conn: &Connection, sale_id: i64) -> Result<i64> {
    conn.query_row("SELECT branch_id FROM sales WHERE id = ?1", [sale_id], |r| r.get(0))
        .optional()?
        .with_context(|| format!("no sale with id {sale_id}"))
}

pub type SaleSummary = (i64, String, Option<String>, i64, Option<String>);

pub fn list_sales(conn: &Connection, branch: Option<i64>, date: Option<NaiveDate>) -> Result<Vec<SaleSummary>> {
    let d = date.map(|d| d.to_string());
    let mut st = conn.prepare(
        "SELECT s.id, s.sold_at, c.name, s.total_cents, u.username
         FROM sales s LEFT JOIN customers c ON c.id = s.customer_id
         LEFT JOIN staff u ON u.id = s.staff_id
         WHERE (?1 IS NULL OR s.sold_at = ?1) AND (?2 IS NULL OR s.branch_id = ?2) ORDER BY s.id DESC LIMIT 100",
    )?;
    let rows = st
        .query_map(params![d, branch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ---------- alerts & reports ----------

pub struct LowStock {
    pub branch: String,
    pub name: String,
    pub in_stock: i64,
    /// The level that applies at this branch: its own override, else the medicine's default.
    pub reorder_level: i64,
}

/// Medicines at or below their reorder level. With a branch, that branch only; with `None`, every
/// open branch is judged separately against its own level (so rows carry the branch code).
pub fn low_stock(conn: &Connection, branch: Option<i64>, today: NaiveDate) -> Result<Vec<LowStock>> {
    let mut st = conn.prepare(
        "SELECT code, name, stock, lvl FROM (
             SELECT br.code AS code, m.name AS name,
                    COALESCE((SELECT SUM(b.quantity) FROM batches b
                              WHERE b.medicine_id = m.id AND b.branch_id = br.id AND b.expiry_date >= ?1), 0) AS stock,
                    COALESCE((SELECT r.reorder_level FROM branch_reorder_levels r
                              WHERE r.medicine_id = m.id AND r.branch_id = br.id), m.reorder_level) AS lvl
             FROM medicines m CROSS JOIN branches br
             WHERE (?2 IS NULL AND br.active = 1) OR br.id = ?2)
         WHERE stock <= lvl ORDER BY code, stock, name",
    )?;
    let rows = st
        .query_map(params![today.to_string(), branch], |r| {
            Ok(LowStock { branch: r.get(0)?, name: r.get(1)?, in_stock: r.get(2)?, reorder_level: r.get(3)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Change when a medicine counts as "low". `branch: None` changes the default for the whole business;
/// `Some(branch)` sets an override for that branch only.
pub fn set_reorder_level(conn: &Connection, branch: Option<i64>, medicine: &str, level: i64) -> Result<()> {
    if !(0..=1_000_000).contains(&level) {
        bail!("the reorder level must be between 0 and 1,000,000");
    }
    let med = medicine_id(conn, medicine)?;
    match branch {
        None => {
            conn.execute("UPDATE medicines SET reorder_level = ?1 WHERE id = ?2", params![level, med])?;
        }
        Some(b) => {
            crate::branches::require_active(conn, b)?;
            conn.execute(
                "INSERT INTO branch_reorder_levels (branch_id, medicine_id, reorder_level) VALUES (?1, ?2, ?3)
                 ON CONFLICT (branch_id, medicine_id) DO UPDATE SET reorder_level = excluded.reorder_level",
                params![b, med, level],
            )?;
        }
    }
    Ok(())
}

/// Remove a branch's override so it follows the medicine's default level again.
pub fn clear_reorder_override(conn: &Connection, branch: i64, medicine: &str) -> Result<()> {
    let med = medicine_id(conn, medicine)?;
    let n = conn.execute("DELETE FROM branch_reorder_levels WHERE branch_id = ?1 AND medicine_id = ?2", params![branch, med])?;
    if n == 0 {
        bail!("this branch has no override for '{medicine}'; it already follows the default");
    }
    Ok(())
}

pub struct ExpiryRow {
    pub medicine: String,
    pub batch_no: String,
    pub expiry: String,
    pub quantity: i64,
}

/// Batches with stock expiring on or before `today + days`.
/// Pass `expired = true` to get only batches already past expiry.
pub fn expiring(conn: &Connection, branch: Option<i64>, today: NaiveDate, days: i64, expired: bool) -> Result<Vec<ExpiryRow>> {
    let limit = today + chrono::Duration::days(days);
    let sql = if expired {
        "SELECT m.name, b.batch_no, b.expiry_date, b.quantity FROM batches b
         JOIN medicines m ON m.id = b.medicine_id
         WHERE b.quantity > 0 AND b.expiry_date < ?1 AND (?2 IS NULL OR b.branch_id = ?2) ORDER BY b.expiry_date"
    } else {
        "SELECT m.name, b.batch_no, b.expiry_date, b.quantity FROM batches b
         JOIN medicines m ON m.id = b.medicine_id
         WHERE b.quantity > 0 AND b.expiry_date >= ?2 AND b.expiry_date <= ?1 AND (?3 IS NULL OR b.branch_id = ?3) ORDER BY b.expiry_date"
    };
    let mut st = conn.prepare(sql)?;
    let map = |r: &rusqlite::Row| -> rusqlite::Result<ExpiryRow> {
        Ok(ExpiryRow { medicine: r.get(0)?, batch_no: r.get(1)?, expiry: r.get(2)?, quantity: r.get(3)? })
    };
    let rows = if expired {
        st.query_map(params![today.to_string(), branch], map)?.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        st.query_map(params![limit.to_string(), today.to_string(), branch], map)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    Ok(rows)
}

pub struct DailyReport {
    pub date: String,
    pub sales_count: i64,
    pub revenue_cents: i64,
    pub cogs_cents: i64,
    pub top_items: Vec<(String, i64)>,
    pub inventory_value_cents: i64,
    pub refunds_cents: i64,
    pub restocked_cost_cents: i64,
    pub writeoff_cents: i64,
}

pub fn daily_report(conn: &Connection, branch: Option<i64>, date: NaiveDate, today: NaiveDate) -> Result<DailyReport> {
    let d = date.to_string();
    let (sales_count, revenue): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(total_cents), 0) FROM sales WHERE sold_at = ?1 AND (?2 IS NULL OR branch_id = ?2)",
        params![&d, branch],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let cogs: i64 = conn.query_row(
        "SELECT COALESCE(SUM(i.quantity * b.cost_cents), 0)
         FROM sale_items i JOIN batches b ON b.id = i.batch_id JOIN sales s ON s.id = i.sale_id
         WHERE s.sold_at = ?1 AND (?2 IS NULL OR s.branch_id = ?2)",
        params![&d, branch],
        |r| r.get(0),
    )?;
    let mut st = conn.prepare(
        "SELECT m.name, SUM(i.quantity) AS q
         FROM sale_items i JOIN medicines m ON m.id = i.medicine_id JOIN sales s ON s.id = i.sale_id
         WHERE s.sold_at = ?1 AND (?2 IS NULL OR s.branch_id = ?2) GROUP BY m.id ORDER BY q DESC, m.name LIMIT 5",
    )?;
    let top_items = st
        .query_map(params![&d, branch], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let inv: i64 = conn.query_row(
        "SELECT COALESCE(SUM(quantity * cost_cents), 0) FROM batches WHERE expiry_date >= ?1 AND (?2 IS NULL OR branch_id = ?2)",
        params![today.to_string(), branch],
        |r| r.get(0),
    )?;
    let refunds: i64 = conn.query_row(
        "SELECT COALESCE(SUM(r.refund_cents), 0) FROM returns r JOIN sales s ON s.id = r.sale_id
         WHERE r.returned_at = ?1 AND (?2 IS NULL OR s.branch_id = ?2)",
        params![&d, branch],
        |r| r.get(0),
    )?;
    let restocked_cost: i64 = conn.query_row(
        "SELECT COALESCE(SUM(ri.quantity * b.cost_cents), 0)
         FROM return_items ri JOIN returns r ON r.id = ri.return_id
         JOIN sale_items si ON si.id = ri.sale_item_id JOIN batches b ON b.id = si.batch_id
         WHERE r.returned_at = ?1 AND ri.restocked = 1 AND (?2 IS NULL OR b.branch_id = ?2)",
        params![&d, branch],
        |r| r.get(0),
    )?;
    let writeoff: i64 = conn.query_row(
        "SELECT COALESCE(SUM(-a.delta * b.cost_cents), 0)
         FROM stock_adjustments a JOIN batches b ON b.id = a.batch_id
         WHERE a.adjusted_at = ?1 AND a.delta < 0 AND (?2 IS NULL OR b.branch_id = ?2)",
        params![&d, branch],
        |r| r.get(0),
    )?;
    Ok(DailyReport {
        date: d,
        sales_count,
        revenue_cents: revenue,
        cogs_cents: cogs,
        top_items,
        inventory_value_cents: inv,
        refunds_cents: refunds,
        restocked_cost_cents: restocked_cost,
        writeoff_cents: writeoff,
    })
}


// ---------- returns ----------

pub struct ReturnReceipt {
    pub return_id: i64,
    pub sale_id: i64,
    pub refund_cents: i64,
    pub lines: Vec<(String, i64)>,
    pub restocked: bool,
}

/// Refund items from an earlier sale. By default returned medicines are NOT put back on
/// the shelf (most regulators forbid reselling returned medicine); pass `restock = true`
/// only for sealed, unexpired goods, e.g. a dispensing error caught immediately.
pub fn return_items(
    conn: &mut Connection,
    branch: i64,
    staff: Option<&Staff>,
    sale_id: i64,
    items: &[(String, i64)],
    reason: &str,
    restock: bool,
    today: NaiveDate,
) -> Result<ReturnReceipt> {
    if items.is_empty() {
        bail!("a return needs at least one item");
    }
    if reason.trim().is_empty() {
        bail!("a reason is required for returns");
    }
    let tx = conn.transaction()?;
    let sale_br: i64 = tx
        .query_row("SELECT branch_id FROM sales WHERE id = ?1", [sale_id], |r| r.get(0))
        .optional()?
        .with_context(|| format!("no sale with id {sale_id}"))?;
    if sale_br != branch {
        bail!("sale #{sale_id} was made at another branch; process the return there");
    }

    tx.execute(
        "INSERT INTO returns (sale_id, returned_at, refund_cents, reason, staff_id) VALUES (?1, ?2, 0, ?3, ?4)",
        params![sale_id, today.to_string(), reason, staff.map(|s| s.id)],
    )?;
    let return_id = tx.last_insert_rowid();
    let mut refund = 0i64;
    let mut lines = Vec::new();

    for (name, qty) in items {
        if *qty <= 0 {
            bail!("quantity for '{name}' must be positive");
        }
        // (sale_item id, batch id, still returnable, unit price, expiry, canonical name)
        let candidates: Vec<(i64, i64, i64, i64, String, String)> = {
            let mut st = tx.prepare(
                "SELECT si.id, si.batch_id,
                        si.quantity - COALESCE((SELECT SUM(quantity) FROM return_items WHERE sale_item_id = si.id), 0),
                        si.unit_price_cents, b.expiry_date, m.name
                 FROM sale_items si
                 JOIN medicines m ON m.id = si.medicine_id
                 JOIN batches b ON b.id = si.batch_id
                 WHERE si.sale_id = ?1 AND m.name = ?2
                 ORDER BY si.id",
            )?;
            let rows = st
                .query_map(params![sale_id, name], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if candidates.is_empty() {
            bail!("'{name}' was not part of sale #{sale_id}");
        }
        let canonical = candidates[0].5.clone();
        let mut remaining = *qty;
        for (si_id, batch_id, returnable, price, expiry, _) in candidates {
            if remaining == 0 {
                break;
            }
            let take = returnable.min(remaining);
            if take <= 0 {
                continue;
            }
            if restock {
                if expiry.as_str() < today.to_string().as_str() {
                    bail!("cannot restock '{canonical}': its batch has expired ({expiry})");
                }
                tx.execute("UPDATE batches SET quantity = quantity + ?1 WHERE id = ?2", params![take, batch_id])?;
                record_movement(&tx, today, branch, batch_id, "return", take, Some(return_id), staff, None)?;
            } else {
                // Nothing goes back on the shelf, but the event belongs in the register.
                record_movement(&tx, today, branch, batch_id, "return_disposed", 0, Some(return_id), staff, Some(&format!("{take} returned, not restocked")))?;
            }
            tx.execute(
                "INSERT INTO return_items (return_id, sale_item_id, quantity, restocked) VALUES (?1, ?2, ?3, ?4)",
                params![return_id, si_id, take, restock],
            )?;
            refund += take * price;
            remaining -= take;
        }
        if remaining > 0 {
            bail!("cannot return {qty} x '{canonical}': only {} left to return on sale #{sale_id}", qty - remaining);
        }
        lines.push((canonical, *qty));
    }
    tx.execute("UPDATE returns SET refund_cents = ?1 WHERE id = ?2", params![refund, return_id])?;
    tx.commit()?;
    Ok(ReturnReceipt { return_id, sale_id, refund_cents: refund, lines, restocked: restock })
}

// ---------- stock adjustments ----------

/// Manual correction (damage, theft, count error...). `delta` may be negative or positive.
pub fn adjust_stock(
    conn: &mut Connection,
    branch: i64,
    staff: Option<&Staff>,
    medicine: &str,
    batch_no: &str,
    delta: i64,
    reason: &str,
    today: NaiveDate,
) -> Result<i64> {
    if delta == 0 {
        bail!("delta must not be zero");
    }
    if reason.trim().is_empty() {
        bail!("a reason is required for stock adjustments");
    }
    let tx = conn.transaction()?;
    let (batch_id, qty): (i64, i64) = tx
        .query_row(
            "SELECT b.id, b.quantity FROM batches b JOIN medicines m ON m.id = b.medicine_id
             WHERE m.name = ?1 AND b.batch_no = ?2 AND b.branch_id = ?3",
            params![medicine, batch_no, branch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .with_context(|| format!("no batch '{batch_no}' for '{medicine}'"))?;
    if qty + delta < 0 {
        bail!("batch only holds {qty}; cannot remove {}", -delta);
    }
    tx.execute("UPDATE batches SET quantity = quantity + ?1 WHERE id = ?2", params![delta, batch_id])?;
    tx.execute(
        "INSERT INTO stock_adjustments (batch_id, delta, reason, adjusted_at, staff_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![batch_id, delta, reason, today.to_string(), staff.map(|s| s.id)],
    )?;
    let adj_id = tx.last_insert_rowid();
    record_movement(&tx, today, branch, batch_id, "adjust", delta, Some(adj_id), staff, Some(reason))?;
    tx.commit()?;
    Ok(qty + delta)
}

/// Zero out every expired batch that still holds stock and log it. Returns what was removed.
pub fn write_off_expired(conn: &mut Connection, branch: i64, staff: Option<&Staff>, today: NaiveDate) -> Result<Vec<ExpiryRow>> {
    let tx = conn.transaction()?;
    let rows: Vec<(i64, ExpiryRow)> = {
        let mut st = tx.prepare(
            "SELECT b.id, m.name, b.batch_no, b.expiry_date, b.quantity FROM batches b
             JOIN medicines m ON m.id = b.medicine_id
             WHERE b.quantity > 0 AND b.expiry_date < ?1 AND b.branch_id = ?2 ORDER BY b.expiry_date",
        )?;
        let rows = st
            .query_map(params![today.to_string(), branch], |r| {
                Ok((
                    r.get(0)?,
                    ExpiryRow { medicine: r.get(1)?, batch_no: r.get(2)?, expiry: r.get(3)?, quantity: r.get(4)? },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (id, e) in &rows {
        tx.execute("UPDATE batches SET quantity = 0 WHERE id = ?1", [id])?;
        tx.execute(
            "INSERT INTO stock_adjustments (batch_id, delta, reason, adjusted_at, staff_id) VALUES (?1, ?2, 'expired', ?3, ?4)",
            params![id, -e.quantity, today.to_string(), staff.map(|s| s.id)],
        )?;
        let adj_id = tx.last_insert_rowid();
        record_movement(&tx, today, branch, *id, "write_off", -e.quantity, Some(adj_id), staff, Some("expired"))?;
    }
    tx.commit()?;
    Ok(rows.into_iter().map(|(_, e)| e).collect())
}

// ---------- stock ledger ----------

pub struct LedgerRow {
    pub date: String,
    pub branch: String,
    pub medicine: String,
    pub batch: String,
    /// opening, receive, sale, return, return_disposed, adjust, write_off, transfer_out, transfer_in
    pub kind: String,
    /// Signed change to the batch (0 for a return that was not restocked).
    pub delta: i64,
    /// Running balance of this medicine at this branch after the row.
    pub balance: i64,
    pub patient: Option<String>,
    pub prescription_ref: Option<String>,
    pub staff: Option<String>,
    pub note: Option<String>,
}

/// The stock ledger with a running balance per branch and medicine (the balance is always
/// computed over the full history, then the date filter is applied). With `controlled_only`
/// this is the controlled-substance register: every receipt, dispensing, return, adjustment,
/// write-off and transfer, with patient, prescription and staff where they apply.
pub fn ledger(
    conn: &Connection,
    branch: Option<i64>,
    controlled_only: bool,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> Result<Vec<LedgerRow>> {
    let mut st = conn.prepare(
        "SELECT mv.id, mv.at, br.code, med.name, b.batch_no, mv.kind, mv.delta, u.username, mv.note,
                mv.branch_id, mv.medicine_id,
                (SELECT c.name FROM sales s JOIN customers c ON c.id = s.customer_id WHERE s.id =
                    CASE mv.kind WHEN 'sale' THEN mv.ref_id
                                 WHEN 'return' THEN (SELECT sale_id FROM returns WHERE id = mv.ref_id)
                                 WHEN 'return_disposed' THEN (SELECT sale_id FROM returns WHERE id = mv.ref_id) END),
                (SELECT s.prescription_ref FROM sales s WHERE s.id =
                    CASE mv.kind WHEN 'sale' THEN mv.ref_id
                                 WHEN 'return' THEN (SELECT sale_id FROM returns WHERE id = mv.ref_id)
                                 WHEN 'return_disposed' THEN (SELECT sale_id FROM returns WHERE id = mv.ref_id) END)
         FROM stock_movements mv
         JOIN medicines med ON med.id = mv.medicine_id
         JOIN branches br ON br.id = mv.branch_id
         JOIN batches b ON b.id = mv.batch_id
         LEFT JOIN staff u ON u.id = mv.staff_id
         WHERE (?1 IS NULL OR mv.branch_id = ?1) AND (?2 = 0 OR med.controlled = 1)
         ORDER BY mv.id",
    )?;
    let mut balances: std::collections::HashMap<(i64, i64), i64> = std::collections::HashMap::new();
    let (f, t) = (from.map(|d| d.to_string()), to.map(|d| d.to_string()));
    let mut out = Vec::new();
    let mut rows = st.query(params![branch, controlled_only as i64])?;
    while let Some(r) = rows.next()? {
        let delta: i64 = r.get(6)?;
        let bal = balances.entry((r.get(9)?, r.get(10)?)).or_insert(0);
        *bal += delta;
        let date: String = r.get(1)?;
        if f.as_ref().map_or(false, |f| date < *f) || t.as_ref().map_or(false, |t| date > *t) {
            continue;
        }
        out.push(LedgerRow {
            date,
            branch: r.get(2)?,
            medicine: r.get(3)?,
            batch: r.get(4)?,
            kind: r.get(5)?,
            delta,
            balance: *bal,
            staff: r.get(7)?,
            note: r.get(8)?,
            patient: r.get(11)?,
            prescription_ref: r.get(12)?,
        });
    }
    Ok(out)
}

pub fn controlled_ledger(conn: &Connection, branch: Option<i64>, from: Option<NaiveDate>, to: Option<NaiveDate>) -> Result<Vec<LedgerRow>> {
    ledger(conn, branch, true, from, to)
}

pub struct Drift {
    pub branch: String,
    pub medicine: String,
    pub batch: String,
    pub ledger_qty: i64,
    pub actual_qty: i64,
}

/// Batches whose quantity does not equal the sum of their ledger entries. Empty means the ledger
/// explains every unit on the shelf. A difference means stock changed without going through the
/// program (or the database was edited directly) and must be investigated.
pub fn ledger_drift(conn: &Connection, branch: Option<i64>) -> Result<Vec<Drift>> {
    let mut st = conn.prepare(
        "SELECT code, name, batch_no, led, quantity FROM (
             SELECT br.code, m.name, b.batch_no, b.quantity,
                    COALESCE((SELECT SUM(delta) FROM stock_movements mv WHERE mv.batch_id = b.id), 0) AS led
             FROM batches b JOIN medicines m ON m.id = b.medicine_id JOIN branches br ON br.id = b.branch_id
             WHERE (?1 IS NULL OR b.branch_id = ?1))
         WHERE led <> quantity ORDER BY code, name, batch_no",
    )?;
    let rows = st
        .query_map([branch], |r| {
            Ok(Drift { branch: r.get(0)?, medicine: r.get(1)?, batch: r.get(2)?, ledger_qty: r.get(3)?, actual_qty: r.get(4)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub struct CountResult {
    pub system_qty: i64,
    pub counted: i64,
    /// counted - system (0 when the shelf matches the records).
    pub delta: i64,
    /// system quantity minus what the ledger explains. Non-zero means stock had changed outside the
    /// program before this count; the count has now reconciled the ledger with the shelf.
    pub unexplained: i64,
}

/// Record a physical stock-take of one batch. If the count differs from the records, the batch is
/// corrected and the difference goes into the ledger as an adjustment (reason "stock take: ...").
/// Read and correction happen in one transaction, so a sale in between cannot skew the result.
#[allow(clippy::too_many_arguments)]
pub fn count_stock(
    conn: &mut Connection,
    branch: i64,
    staff: Option<&Staff>,
    medicine: &str,
    batch_no: &str,
    counted: i64,
    note: &str,
    today: NaiveDate,
) -> Result<CountResult> {
    if counted < 0 {
        bail!("the counted quantity cannot be negative");
    }
    let tx = conn.transaction()?;
    let (batch_id, system): (i64, i64) = tx
        .query_row(
            "SELECT b.id, b.quantity FROM batches b JOIN medicines m ON m.id = b.medicine_id
             WHERE m.name = ?1 AND b.batch_no = ?2 AND b.branch_id = ?3",
            params![medicine, batch_no, branch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .with_context(|| format!("no batch '{batch_no}' for '{medicine}' at this branch"))?;
    let ledger_sum: i64 =
        tx.query_row("SELECT COALESCE(SUM(delta), 0) FROM stock_movements WHERE batch_id = ?1", [batch_id], |r| r.get(0))?;
    let delta = counted - system; // change to the shelf quantity
    let ledger_delta = counted - ledger_sum; // change needed for the ledger to explain the shelf
    let base = if note.trim().is_empty() { "stock take".to_string() } else { format!("stock take: {}", note.trim()) };
    let mut adj_id = None;
    if delta != 0 {
        tx.execute("UPDATE batches SET quantity = ?1 WHERE id = ?2", params![counted, batch_id])?;
        tx.execute(
            "INSERT INTO stock_adjustments (batch_id, delta, reason, adjusted_at, staff_id) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![batch_id, delta, base, today.to_string(), staff.map(|s| s.id)],
        )?;
        adj_id = Some(tx.last_insert_rowid());
    }
    if ledger_delta != 0 {
        let reason = if system != ledger_sum {
            format!("{base} (ledger reconciled: {:+} units had changed outside the program)", system - ledger_sum)
        } else {
            base
        };
        record_movement(&tx, today, branch, batch_id, "adjust", ledger_delta, adj_id, staff, Some(&reason))?;
    }
    tx.commit()?;
    Ok(CountResult { system_qty: system, counted, delta, unexplained: system - ledger_sum })
}

// ---------- per-staff report ----------

pub struct StaffActivity {
    pub username: String,
    pub sales: i64,
    pub revenue_cents: i64,
    pub returns: i64,
    pub refund_cents: i64,
}

/// Sales and refunds per staff member for one day (only those with activity).
pub fn staff_report(conn: &Connection, branch: Option<i64>, date: NaiveDate) -> Result<Vec<StaffActivity>> {
    let mut st = conn.prepare(
        "SELECT st.username,
            (SELECT COUNT(*) FROM sales s WHERE s.staff_id = st.id AND s.sold_at = ?1 AND (?2 IS NULL OR s.branch_id = ?2)),
            (SELECT COALESCE(SUM(total_cents), 0) FROM sales s WHERE s.staff_id = st.id AND s.sold_at = ?1 AND (?2 IS NULL OR s.branch_id = ?2)),
            (SELECT COUNT(*) FROM returns r WHERE r.staff_id = st.id AND r.returned_at = ?1
                AND (?2 IS NULL OR (SELECT branch_id FROM sales WHERE id = r.sale_id) = ?2)),
            (SELECT COALESCE(SUM(refund_cents), 0) FROM returns r WHERE r.staff_id = st.id AND r.returned_at = ?1
                AND (?2 IS NULL OR (SELECT branch_id FROM sales WHERE id = r.sale_id) = ?2))
         FROM staff st ORDER BY st.username",
    )?;
    let rows = st
        .query_map(params![date.to_string(), branch], |r| {
            Ok(StaffActivity {
                username: r.get(0)?,
                sales: r.get(1)?,
                revenue_cents: r.get(2)?,
                returns: r.get(3)?,
                refund_cents: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().filter(|r| r.sales > 0 || r.returns > 0).collect())
}

// ---------- tests ----------

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn setup() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        init(&c).unwrap();
        add_medicine(&c, "Paracetamol 500mg", Some("Paracetamol"), Some("Analgesic"), 500, 10, false, false).unwrap();
        add_medicine(&c, "Amoxicillin 500mg", Some("Amoxicillin"), Some("Antibiotic"), 1500, 5, true, false).unwrap();
        c
    }

    #[test]
    fn money_parsing() {
        assert_eq!(parse_money("12.50").unwrap(), 1250);
        assert_eq!(parse_money("12.5").unwrap(), 1250);
        assert_eq!(parse_money("12").unwrap(), 1200);
        assert_eq!(parse_money(".99").unwrap(), 99);
        assert!(parse_money("1.234").is_err());
        assert!(parse_money("abc").is_err());
        assert_eq!(fmt_money(1205), "12.05");
    }

    #[test]
    fn sale_draws_earliest_expiry_first_and_skips_expired() {
        let mut c = setup();
        let today = d("2026-12-19");
        // Insert an expired batch directly (receive_stock rightly refuses it).
        c.execute(
            "INSERT INTO batches (medicine_id, batch_no, expiry_date, quantity, cost_cents, received_at)
             VALUES (1, 'OLD', '2026-01-01', 50, 100, '2025-01-01')",
            [],
        )
        .unwrap();
        receive_stock(&c, 1, None, "Paracetamol 500mg", "LATE", d("2028-01-01"), 20, 200, None, today).unwrap();
        receive_stock(&c, 1, None, "Paracetamol 500mg", "SOON", d("2027-03-01"), 5, 200, None, today).unwrap();

        let r = create_sale(&mut c, 1, None, None, &[("paracetamol 500mg".into(), 8)], None, today).unwrap();
        assert_eq!(r.total_cents, 4000);

        let b = list_batches(&c, None, Some("Paracetamol")).unwrap();
        let qty = |no: &str| b.iter().find(|x| x.batch_no == no).unwrap().quantity;
        assert_eq!(qty("OLD"), 50, "expired batch must not be sold");
        assert_eq!(b.iter().any(|x| x.batch_no == "SOON"), false, "SOON batch is fully drawn down");
        assert_eq!(qty("LATE"), 17);
    }

    #[test]
    fn prescription_required() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Amoxicillin 500mg", "A1", d("2028-01-01"), 10, 800, None, today).unwrap();
        let items = [("Amoxicillin 500mg".to_string(), 2)];
        assert!(create_sale(&mut c, 1, None, None, &items, None, today).is_err());
        assert!(create_sale(&mut c, 1, None, None, &items, Some("RX-1001"), today).is_ok());
    }

    #[test]
    fn failed_sale_rolls_back_everything() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2028-01-01"), 10, 200, None, today).unwrap();
        let items = [("Paracetamol 500mg".to_string(), 4), ("Paracetamol 500mg".to_string(), 99)];
        assert!(create_sale(&mut c, 1, None, None, &items, None, today).is_err());
        assert_eq!(list_batches(&c, None, None).unwrap()[0].quantity, 10);
        assert_eq!(list_sales(&c, None, None).unwrap().len(), 0);
    }

    #[test]
    fn alerts_and_reports() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2027-01-10"), 30, 200, None, today).unwrap();
        assert_eq!(expiring(&c, None, today, 30, false).unwrap().len(), 1);
        assert_eq!(expiring(&c, None, today, 10, false).unwrap().len(), 0);
        // Amoxicillin has zero stock -> low; Paracetamol 30 > 10 -> fine.
        let low = low_stock(&c, None, today).unwrap();
        assert_eq!(low.len(), 1);
        assert_eq!(low[0].name, "Amoxicillin 500mg");

        create_sale(&mut c, 1, None, None, &[("Paracetamol 500mg".into(), 10)], None, today).unwrap();
        let rep = daily_report(&c, None, today, today).unwrap();
        assert_eq!(rep.revenue_cents, 5000);
        assert_eq!(rep.cogs_cents, 2000);
        assert_eq!(rep.sales_count, 1);
    }

    #[test]
    fn receiving_same_batch_tops_up() {
        let c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2028-01-01"), 10, 200, None, today).unwrap();
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2028-01-01"), 5, 200, None, today).unwrap();
        assert_eq!(list_batches(&c, None, None).unwrap()[0].quantity, 15);
        assert!(receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2029-01-01"), 5, 200, None, today).is_err());
        assert!(receive_stock(&c, 1, None, "Paracetamol 500mg", "X", d("2020-01-01"), 5, 200, None, today).is_err());
    }

    #[test]
    fn partial_return_refunds_and_blocks_over_return() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2028-01-01"), 10, 200, None, today).unwrap();
        let sale = create_sale(&mut c, 1, None, None, &[("Paracetamol 500mg".into(), 6)], None, today).unwrap();

        let r = return_items(&mut c, 1, None, sale.sale_id, &[("paracetamol 500mg".into(), 2)], "wrong item", false, today).unwrap();
        assert_eq!(r.refund_cents, 1000);
        // Not restocked by default.
        assert_eq!(list_batches(&c, None, None).unwrap()[0].quantity, 4);
        // 4 remain returnable; 5 is too many and must change nothing.
        assert!(return_items(&mut c, 1, None, sale.sale_id, &[("Paracetamol 500mg".into(), 5)], "x", false, today).is_err());
        assert!(return_items(&mut c, 1, None, sale.sale_id, &[("Paracetamol 500mg".into(), 4)], "x", false, today).is_ok());
        assert!(return_items(&mut c, 1, None, sale.sale_id, &[("Paracetamol 500mg".into(), 1)], "x", false, today).is_err());
        assert!(return_items(&mut c, 1, None, sale.sale_id, &[("Amoxicillin 500mg".into(), 1)], "x", false, today).is_err());
        assert!(return_items(&mut c, 1, None, sale.sale_id, &[("Paracetamol 500mg".into(), 1)], " ", false, today).is_err());
    }

    #[test]
    fn restock_puts_stock_back_and_report_is_net() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2028-01-01"), 10, 200, None, today).unwrap();
        let sale = create_sale(&mut c, 1, None, None, &[("Paracetamol 500mg".into(), 5)], None, today).unwrap();
        return_items(&mut c, 1, None, sale.sale_id, &[("Paracetamol 500mg".into(), 2)], "dispensing error", true, today).unwrap();
        assert_eq!(list_batches(&c, None, None).unwrap()[0].quantity, 7);
        let rep = daily_report(&c, None, today, today).unwrap();
        assert_eq!(rep.refunds_cents, 1000);
        assert_eq!(rep.restocked_cost_cents, 400);
        assert_eq!(rep.revenue_cents, 2500);
    }

    #[test]
    fn cannot_restock_expired_batch() {
        let mut c = setup();
        let sold = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2027-01-01"), 10, 200, None, sold).unwrap();
        let sale = create_sale(&mut c, 1, None, None, &[("Paracetamol 500mg".into(), 3)], None, sold).unwrap();
        let later = d("2027-02-01");
        assert!(return_items(&mut c, 1, None, sale.sale_id, &[("Paracetamol 500mg".into(), 1)], "x", true, later).is_err());
        assert!(return_items(&mut c, 1, None, sale.sale_id, &[("Paracetamol 500mg".into(), 1)], "x", false, later).is_ok());
    }

    #[test]
    fn adjustments_and_expired_write_off() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2027-01-01"), 10, 200, None, d("2026-06-01")).unwrap();
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P2", d("2028-01-01"), 10, 300, None, today).unwrap();

        assert_eq!(adjust_stock(&mut c, 1, None, "Paracetamol 500mg", "P2", -3, "damaged", today).unwrap(), 7);
        assert!(adjust_stock(&mut c, 1, None, "Paracetamol 500mg", "P2", -50, "oops", today).is_err());
        assert!(adjust_stock(&mut c, 1, None, "Paracetamol 500mg", "P2", 0, "x", today).is_err());
        assert!(adjust_stock(&mut c, 1, None, "Paracetamol 500mg", "NOPE", -1, "x", today).is_err());

        let later = d("2027-02-01");
        let removed = write_off_expired(&mut c, 1, None, later).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].batch_no, "P1");
        assert_eq!(list_batches(&c, None, None).unwrap().len(), 1);
        assert!(write_off_expired(&mut c, 1, None, later).unwrap().is_empty());
        // P1 write-off: 10 * 2.00 = 20.00; P2 damage: 3 * 3.00 = 9.00 on a different day.
        assert_eq!(daily_report(&c, None, later, later).unwrap().writeoff_cents, 2000);
        assert_eq!(daily_report(&c, None, today, today).unwrap().writeoff_cents, 900);
    }

    #[test]
    fn controlled_substances_need_customer_and_are_registered() {
        let mut c = setup();
        let today = d("2026-12-19");
        add_medicine(&c, "Morphine 10mg", None, Some("Opioid"), 3000, 2, false, true).unwrap();
        let cust = add_customer(&c, "Achieng Otieno", None).unwrap();
        receive_stock(&c, 1, None, "Morphine 10mg", "M1", d("2028-01-01"), 20, 1000, None, today).unwrap();
        let items = [("Morphine 10mg".to_string(), 2)];

        // Controlled implies prescription-only, and needs a registered customer.
        assert!(create_sale(&mut c, 1, None, Some(cust), &items, None, today).is_err());
        assert!(create_sale(&mut c, 1, None, None, &items, Some("RX-9"), today).is_err());
        let sale = create_sale(&mut c, 1, None, Some(cust), &items, Some("RX-9"), today).unwrap();
        return_items(&mut c, 1, None, sale.sale_id, &items[..1].iter().map(|(n, _)| (n.clone(), 1)).collect::<Vec<_>>(), "unused", false, today).unwrap();

        let reg = controlled_ledger(&c, None, None, None).unwrap();
        // receive +20, dispense 2 (patient and Rx recorded), 1 returned but not restocked (balance unchanged)
        let shape: Vec<(&str, i64, i64)> = reg.iter().map(|r| (r.kind.as_str(), r.delta, r.balance)).collect();
        assert_eq!(shape, vec![("receive", 20, 20), ("sale", -2, 18), ("return_disposed", 0, 18)]);
        assert_eq!(reg[1].patient.as_deref(), Some("Achieng Otieno"));
        assert_eq!(reg[1].prescription_ref.as_deref(), Some("RX-9"));
        assert_eq!(reg[2].patient.as_deref(), Some("Achieng Otieno"));
        assert_eq!(controlled_ledger(&c, None, Some(d("2027-01-01")), None).unwrap().len(), 0);
        // Ordinary medicines never appear in the controlled register, but are in the full ledger.
        receive_stock(&c, 1, None, "Paracetamol 500mg", "P1", d("2028-01-01"), 5, 200, None, today).unwrap();
        create_sale(&mut c, 1, None, None, &[("Paracetamol 500mg".into(), 1)], None, today).unwrap();
        assert_eq!(controlled_ledger(&c, None, None, None).unwrap().len(), 3);
        assert_eq!(ledger(&c, None, false, None, None).unwrap().len(), 5);
        assert!(ledger_drift(&c, None).unwrap().is_empty());
    }

    #[test]
    fn migrates_old_database_without_controlled_column() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE medicines (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE,
               generic_name TEXT, category TEXT, unit_price_cents INTEGER NOT NULL,
               reorder_level INTEGER NOT NULL DEFAULT 10, requires_prescription INTEGER NOT NULL DEFAULT 0);
             INSERT INTO medicines (name, unit_price_cents) VALUES ('Old Med', 100);",
        )
        .unwrap();
        init(&c).unwrap();
        init(&c).unwrap(); // idempotent
        let m = list_medicines(&c, None, None, d("2026-12-19")).unwrap();
        assert_eq!(m.len(), 1);
        assert!(!m[0].controlled);
    }

    fn drift_summary(c: &Connection) -> Vec<(String, String, i64, i64)> {
        ledger_drift(c, None).unwrap().into_iter().map(|x| (x.medicine, x.batch, x.ledger_qty, x.actual_qty)).collect()
    }
    fn movement_count(c: &Connection) -> i64 {
        c.query_row("SELECT COUNT(*) FROM stock_movements", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn ledger_explains_the_shelf_after_every_kind_of_movement() {
        let mut c = setup();
        let (today, past) = (d("2026-12-19"), d("2026-06-01"));
        let eld = crate::branches::add_branch(&c, "ELD", "Eldoret").unwrap();
        let para = "Paracetamol 500mg";
        let ok = |c: &Connection| assert_eq!(drift_summary(c), vec![], "ledger and shelf disagree");

        receive_stock(&c, 1, None, para, "A", d("2027-01-01"), 10, 100, None, today).unwrap();
        receive_stock(&c, 1, None, para, "B", d("2028-01-01"), 20, 100, None, today).unwrap();
        receive_stock(&c, 1, None, para, "A", d("2027-01-01"), 5, 100, None, today).unwrap(); // top-up
        ok(&c);
        // Draws 15 from the earlier-expiring batch A, then 5 from B.
        let sale = create_sale(&mut c, 1, None, None, &[(para.into(), 20)], None, today).unwrap();
        ok(&c);
        return_items(&mut c, 1, None, sale.sale_id, &[(para.into(), 3)], "x", true, today).unwrap(); // back on the shelf
        return_items(&mut c, 1, None, sale.sale_id, &[(para.into(), 2)], "x", false, today).unwrap(); // disposed
        ok(&c);
        adjust_stock(&mut c, 1, None, para, "B", -4, "damaged", today).unwrap();
        receive_stock(&c, 1, None, "Amoxicillin 500mg", "OLD", d("2026-12-01"), 7, 50, None, past).unwrap();
        write_off_expired(&mut c, 1, None, today).unwrap();
        ok(&c);
        crate::branches::transfer_stock(&mut c, None, 1, eld, para, "B", 3, today).unwrap();
        ok(&c);
        count_stock(&mut c, 1, None, para, "B", 50, "found a box", today).unwrap();
        count_stock(&mut c, 1, None, para, "B", 1, "recount", today).unwrap();
        ok(&c);

        let all = ledger(&c, None, false, None, None).unwrap();
        let ledger_total: i64 = all.iter().map(|r| r.delta).sum();
        let shelf: i64 = c.query_row("SELECT SUM(quantity) FROM batches", [], |r| r.get(0)).unwrap();
        assert_eq!(ledger_total, shelf, "the ledger sums to exactly what is on the shelves");
        let kinds: std::collections::BTreeSet<&str> = all.iter().map(|r| r.kind.as_str()).collect();
        let want = ["adjust", "receive", "return", "return_disposed", "sale", "transfer_in", "transfer_out", "write_off"];
        assert_eq!(kinds.into_iter().collect::<Vec<_>>(), want);
        // The running balance of a medicine at a branch ends at what that branch holds.
        let last = ledger(&c, Some(1), false, None, None).unwrap().into_iter().filter(|r| r.medicine == para).last().unwrap();
        let held: i64 = c
            .query_row("SELECT SUM(b.quantity) FROM batches b JOIN medicines m ON m.id = b.medicine_id WHERE b.branch_id = 1 AND m.name = ?1", [para], |r| r.get(0))
            .unwrap();
        assert_eq!(last.balance, held);
    }

    #[test]
    fn failed_operations_leave_no_ledger_trace() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "A", d("2028-01-01"), 10, 100, None, today).unwrap();
        let before = movement_count(&c);
        assert!(receive_stock(&c, 1, None, "Paracetamol 500mg", "Z", d("2020-01-01"), 5, 1, None, today).is_err(), "expired");
        assert!(receive_stock(&c, 1, None, "Paracetamol 500mg", "A", d("2029-01-01"), 5, 1, None, today).is_err(), "expiry clash");
        assert!(receive_stock(&c, 1, None, "Nope", "Z", d("2028-01-01"), 5, 1, None, today).is_err());
        assert!(create_sale(&mut c, 1, None, None, &[("Paracetamol 500mg".into(), 5), ("Paracetamol 500mg".into(), 99)], None, today).is_err());
        assert!(adjust_stock(&mut c, 1, None, "Paracetamol 500mg", "A", -99, "x", today).is_err());
        assert!(count_stock(&mut c, 1, None, "Paracetamol 500mg", "NOPE", 5, "", today).is_err());
        assert!(count_stock(&mut c, 1, None, "Paracetamol 500mg", "A", -1, "", today).is_err());
        assert_eq!(movement_count(&c), before);
        assert_eq!(drift_summary(&c), vec![]);
        // A count that matches the records records nothing either.
        let r = count_stock(&mut c, 1, None, "Paracetamol 500mg", "A", 10, "", today).unwrap();
        assert_eq!((r.delta, r.unexplained), (0, 0));
        assert_eq!(movement_count(&c), before);
    }

    #[test]
    fn the_ledger_cannot_be_edited_or_deleted() {
        let c = setup();
        receive_stock(&c, 1, None, "Paracetamol 500mg", "A", d("2028-01-01"), 10, 100, None, d("2026-12-19")).unwrap();
        let e = c.execute("UPDATE stock_movements SET delta = 999", []).unwrap_err().to_string();
        assert!(e.contains("append-only"), "{e}");
        let e = c.execute("DELETE FROM stock_movements", []).unwrap_err().to_string();
        assert!(e.contains("append-only"), "{e}");
        assert_eq!(movement_count(&c), 1);
    }

    #[test]
    fn drift_is_detected_and_a_stock_take_reconciles_it() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "A", d("2028-01-01"), 10, 100, None, today).unwrap();
        // Someone edits the database behind the program's back...
        c.execute("UPDATE batches SET quantity = quantity + 5", []).unwrap();
        c.execute(
            "INSERT INTO batches (medicine_id, batch_no, expiry_date, quantity, cost_cents, received_at, branch_id)
             VALUES (1, 'GHOST', '2028-01-01', 9, 1, '2026-12-01', 1)",
            [],
        )
        .unwrap();
        assert_eq!(
            drift_summary(&c),
            vec![("Paracetamol 500mg".into(), "A".into(), 10, 15), ("Paracetamol 500mg".into(), "GHOST".into(), 0, 9)]
        );
        // ...and reopening the database does not quietly legitimise it.
        init(&c).unwrap();
        assert_eq!(drift_summary(&c).len(), 2);

        // The shelf really does hold 15 of A: the count changes nothing on the shelf but fixes the ledger.
        let r = count_stock(&mut c, 1, None, "Paracetamol 500mg", "A", 15, "checked", today).unwrap();
        assert_eq!((r.delta, r.unexplained), (0, 5));
        // GHOST: only 4 are really there, so the shelf drops by 5 and the ledger gains 4.
        let r = count_stock(&mut c, 1, None, "Paracetamol 500mg", "GHOST", 4, "recount", today).unwrap();
        assert_eq!((r.delta, r.unexplained), (-5, 9));
        assert_eq!(drift_summary(&c), vec![]);
        let notes: Vec<String> = ledger(&c, None, false, None, None).unwrap().into_iter().filter_map(|r| r.note).collect();
        assert!(notes.iter().any(|n| n.contains("changed outside the program")), "{notes:?}");
    }

    #[test]
    fn stock_take_records_who_and_why() {
        let mut c = setup();
        let today = d("2026-12-19");
        receive_stock(&c, 1, None, "Paracetamol 500mg", "A", d("2028-01-01"), 10, 100, None, today).unwrap();
        crate::staff::add_staff(&c, "phil", "Phil", crate::staff::Role::Pharmacist, "123456", None).unwrap();
        let phil = crate::staff::authenticate(&c, "phil", "123456", 0).unwrap();
        let r = count_stock(&mut c, 1, Some(&phil), "Paracetamol 500mg", "A", 7, "monthly count", today).unwrap();
        assert_eq!((r.system_qty, r.counted, r.delta), (10, 7, -3));
        let last = ledger(&c, None, false, None, None).unwrap().pop().unwrap();
        assert_eq!((last.kind.as_str(), last.delta, last.balance, last.staff.as_deref()), ("adjust", -3, 7, Some("phil")));
        assert_eq!(last.note.as_deref(), Some("stock take: monthly count"));
        assert_eq!(list_batches(&c, None, None).unwrap()[0].quantity, 7);
        let adj: (i64, String) = c.query_row("SELECT delta, reason FROM stock_adjustments", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(adj, (-3, "stock take: monthly count".into()));
    }

    #[test]
    fn reorder_levels_can_differ_by_branch() {
        let mut c = setup();
        let today = d("2026-12-19");
        let eld = crate::branches::add_branch(&c, "ELD", "Eldoret").unwrap();
        let para = "Paracetamol 500mg";
        for (br, batch) in [(1, "M1"), (eld, "E1")] {
            receive_stock(&c, br, None, para, batch, d("2028-01-01"), 15, 100, None, today).unwrap();
        }
        let low_para = |c: &Connection, b: Option<i64>| -> Vec<(String, i64, i64)> {
            low_stock(c, b, today).unwrap().into_iter().filter(|l| l.name == para).map(|l| (l.branch, l.in_stock, l.reorder_level)).collect()
        };
        let level_in_list = |c: &Connection, b: Option<i64>| list_medicines(c, b, Some("Paracetamol"), today).unwrap()[0].reorder_level;

        // Default level 10: 15 on each shelf is fine everywhere.
        assert_eq!(low_para(&c, None), vec![]);
        // Eldoret raises its own level to 20: only Eldoret is low, against its own level.
        set_reorder_level(&c, Some(eld), para, 20).unwrap();
        assert_eq!(low_para(&c, None), vec![("ELD".to_string(), 15, 20)]);
        assert_eq!(low_para(&c, Some(1)), vec![]);
        assert_eq!(low_para(&c, Some(eld)).len(), 1);
        assert_eq!((level_in_list(&c, Some(eld)), level_in_list(&c, Some(1)), level_in_list(&c, None)), (20, 10, 10));

        // Changing the default reaches branches without an override and leaves Eldoret's alone.
        set_reorder_level(&c, None, para, 30).unwrap();
        assert_eq!(low_para(&c, None), vec![("ELD".to_string(), 15, 20), ("MAIN".to_string(), 15, 30)]);
        // Clearing the override sends Eldoret back to the default.
        clear_reorder_override(&c, eld, para).unwrap();
        assert_eq!(low_para(&c, Some(eld)), vec![("ELD".to_string(), 15, 30)]);
        assert!(clear_reorder_override(&c, eld, para).is_err(), "nothing left to clear");

        // Validation, and a closed branch cannot be given a level.
        assert!(set_reorder_level(&c, Some(1), para, -1).is_err());
        assert!(set_reorder_level(&c, Some(1), para, 1_000_001).is_err());
        assert!(set_reorder_level(&c, Some(1), "Nope", 5).is_err());
        assert!(set_reorder_level(&c, Some(99), para, 5).is_err());
        // Combined low-stock view only lists open branches.
        crate::branches::transfer_stock(&mut c, None, eld, 1, para, "E1", 15, today).unwrap();
        crate::branches::set_active(&c, "ELD", false).unwrap();
        assert!(low_para(&c, None).iter().all(|(b, _, _)| b != "ELD"));
    }
}
