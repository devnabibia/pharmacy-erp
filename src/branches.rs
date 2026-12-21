//! Multiple branches. Medicines, suppliers and customers are shared across the whole
//! business; stock (batches), sales and purchase orders belong to one branch.

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension};

use crate::db;
use crate::staff::{Role, Staff};

/// The single branch an operation acts at: the requested code (admins may pick any, everyone
/// else only their own), else the person's assigned branch, else the only open branch.
pub fn op_branch(conn: &Connection, who: Option<&Staff>, requested: Option<&str>) -> Result<i64> {
    let is_admin = who.map_or(true, |s| s.role == Role::Admin); // setup mode counts as admin
    let assigned = who.and_then(|s| s.branch_id);
    match requested {
        Some(code) => {
            let b = by_code(conn, code)?;
            if !is_admin && assigned != Some(b.id) {
                bail!("you can only act at your own branch; ask an admin");
            }
            Ok(b.id)
        }
        None => match assigned {
            Some(id) => Ok(id),
            None => sole_active(conn)?.context(
                "several branches exist: choose one with --branch CODE (or assign the account with `staff set-branch`)",
            ),
        },
    }
}

pub struct Branch {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub active: bool,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Branch> {
    Ok(Branch { id: r.get(0)?, code: r.get(1)?, name: r.get(2)?, active: r.get(3)? })
}

pub fn add_branch(conn: &Connection, code: &str, name: &str) -> Result<i64> {
    let ok = (2..=12).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        bail!("branch code must be 2-12 characters: letters, digits, '-' or '_'");
    }
    if name.trim().is_empty() {
        bail!("branch name is required");
    }
    conn.execute("INSERT INTO branches (code, name) VALUES (?1, ?2)", params![code.to_uppercase(), name.trim()])
        .with_context(|| format!("could not add branch '{code}' (does it already exist?)"))?;
    Ok(conn.last_insert_rowid())
}

pub fn list_branches(conn: &Connection) -> Result<Vec<Branch>> {
    let mut st = conn.prepare("SELECT id, code, name, active FROM branches ORDER BY code")?;
    let rows = st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn by_code(conn: &Connection, code: &str) -> Result<Branch> {
    conn.query_row("SELECT id, code, name, active FROM branches WHERE code = ?1", [code], row)
        .optional()?
        .with_context(|| format!("unknown branch '{code}'"))
}

pub fn get(conn: &Connection, id: i64) -> Result<Branch> {
    conn.query_row("SELECT id, code, name, active FROM branches WHERE id = ?1", [id], row)
        .optional()?
        .with_context(|| format!("unknown branch #{id}"))
}

/// Errors unless the branch exists and is active.
pub fn require_active(conn: &Connection, id: i64) -> Result<()> {
    let b = get(conn, id)?;
    if !b.active {
        bail!("branch {} is closed", b.code);
    }
    Ok(())
}

pub fn active_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM branches WHERE active = 1", [], |r| r.get(0))?)
}

/// The only active branch, if there is exactly one.
pub fn sole_active(conn: &Connection) -> Result<Option<i64>> {
    if active_count(conn)? != 1 {
        return Ok(None);
    }
    Ok(Some(conn.query_row("SELECT id FROM branches WHERE active = 1", [], |r| r.get(0))?))
}

/// Close or reopen a branch. A branch can only be closed once it holds no stock and has no
/// active staff assigned, and the last open branch can never be closed.
pub fn set_active(conn: &Connection, code: &str, active: bool) -> Result<()> {
    let b = by_code(conn, code)?;
    if !active {
        if active_count(conn)? <= 1 && b.active {
            bail!("{} is the only open branch and cannot be closed", b.code);
        }
        let stock: i64 =
            conn.query_row("SELECT COALESCE(SUM(quantity), 0) FROM batches WHERE branch_id = ?1", [b.id], |r| r.get(0))?;
        if stock > 0 {
            bail!("{} still holds {stock} units of stock; transfer or write it off first", b.code);
        }
        let staff: i64 =
            conn.query_row("SELECT COUNT(*) FROM staff WHERE branch_id = ?1 AND active = 1", [b.id], |r| r.get(0))?;
        if staff > 0 {
            bail!("{} still has {staff} active staff assigned; reassign them first", b.code);
        }
    }
    conn.execute("UPDATE branches SET active = ?1 WHERE id = ?2", params![active, b.id])?;
    Ok(())
}

/// Move stock of one batch between branches. The batch keeps its number, expiry and cost.
/// Expired stock cannot be moved (write it off instead). All-or-nothing, and logged in
/// `stock_transfers`.
#[allow(clippy::too_many_arguments)]
pub fn transfer_stock(
    conn: &mut Connection,
    staff: Option<&Staff>,
    from: i64,
    to: i64,
    medicine: &str,
    batch_no: &str,
    qty: i64,
    today: NaiveDate,
) -> Result<()> {
    if qty <= 0 {
        bail!("quantity must be positive");
    }
    if from == to {
        bail!("source and destination branch are the same");
    }
    let tx = conn.transaction()?;
    require_active(&tx, from)?;
    require_active(&tx, to)?;
    let med_id = db::medicine_id(&tx, medicine)?;
    let (src_id, have, expiry, cost, supplier): (i64, i64, String, i64, Option<i64>) = tx
        .query_row(
            "SELECT id, quantity, expiry_date, cost_cents, supplier_id FROM batches
             WHERE branch_id = ?1 AND medicine_id = ?2 AND batch_no = ?3",
            params![from, med_id, batch_no],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .with_context(|| format!("no batch '{batch_no}' of '{medicine}' at the source branch"))?;
    if qty > have {
        bail!("batch {batch_no} holds only {have} at the source branch");
    }
    if expiry.as_str() < today.to_string().as_str() {
        bail!("batch {batch_no} expired on {expiry}; write it off instead of transferring it");
    }
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, expiry_date FROM batches WHERE branch_id = ?1 AND medicine_id = ?2 AND batch_no = ?3",
            params![to, med_id, batch_no],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let dest_id = match existing {
        Some((id, exp)) => {
            if exp != expiry {
                bail!("the destination already has batch {batch_no} with a different expiry ({exp})");
            }
            tx.execute("UPDATE batches SET quantity = quantity + ?1 WHERE id = ?2", params![qty, id])?;
            id
        }
        None => {
            tx.execute(
                "INSERT INTO batches (branch_id, medicine_id, supplier_id, batch_no, expiry_date, quantity, cost_cents, received_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![to, med_id, supplier, batch_no, expiry, qty, cost, today.to_string()],
            )?;
            tx.last_insert_rowid()
        }
    };
    tx.execute("UPDATE batches SET quantity = quantity - ?1 WHERE id = ?2", params![qty, src_id])?;
    tx.execute(
        "INSERT INTO stock_transfers (at, from_branch, to_branch, from_batch_id, to_batch_id, quantity, staff_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![today.to_string(), from, to, src_id, dest_id, qty, staff.map(|s| s.id)],
    )?;
    let transfer_id = tx.last_insert_rowid();
    db::record_movement(&tx, today, from, src_id, "transfer_out", -qty, Some(transfer_id), staff, None)?;
    db::record_movement(&tx, today, to, dest_id, "transfer_in", qty, Some(transfer_id), staff, None)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    /// Two branches (MAIN = 1, ELD = 2) and two medicines.
    fn setup() -> (Connection, i64) {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        let eld = add_branch(&c, "eld", "Eldoret").unwrap();
        db::add_medicine(&c, "Para", None, None, 500, 5, false, false).unwrap();
        db::add_medicine(&c, "Amox", None, None, 1500, 5, true, false).unwrap();
        (c, eld)
    }

    #[test]
    fn branch_validation_and_defaults() {
        let (c, _) = setup();
        let all = list_branches(&c).unwrap();
        assert_eq!(all.iter().map(|b| b.code.as_str()).collect::<Vec<_>>(), vec!["ELD", "MAIN"]);
        assert!(add_branch(&c, "x", "Too short").is_err());
        assert!(add_branch(&c, "has space", "Bad").is_err());
        assert!(add_branch(&c, "ELD", "Duplicate").is_err());
        assert!(add_branch(&c, "NEW", "  ").is_err());
        assert_eq!(by_code(&c, "main").unwrap().id, 1, "codes are case-insensitive");
        assert!(by_code(&c, "NOPE").is_err());
        assert_eq!(sole_active(&c).unwrap(), None, "two open branches");
    }

    #[test]
    fn stock_and_sales_are_isolated_per_branch() {
        let (mut c, eld) = setup();
        let today = d("2026-12-19");
        db::receive_stock(&c, 1, None, "Para", "B1", d("2028-01-01"), 10, 100, None, today).unwrap();
        db::receive_stock(&c, eld, None, "Para", "B1", d("2029-01-01"), 3, 120, None, today).unwrap(); // same batch no, other branch

        // ELD has only 3, even though MAIN has 10.
        assert!(db::create_sale(&mut c, eld, None, None, &[("Para".into(), 5)], None, today).is_err());
        db::create_sale(&mut c, eld, None, None, &[("Para".into(), 3)], None, today).unwrap();
        assert_eq!(db::list_batches(&c, Some(1), None).unwrap()[0].quantity, 10, "MAIN untouched");
        assert_eq!(db::list_batches(&c, Some(eld), None).unwrap().len(), 0);

        // Per-branch vs all-branch views.
        db::create_sale(&mut c, 1, None, None, &[("Para".into(), 4)], None, today).unwrap();
        let med = |b: Option<i64>| db::list_medicines(&c, b, Some("Para"), today).unwrap()[0].in_stock;
        assert_eq!((med(Some(1)), med(Some(eld)), med(None)), (6, 0, 6));
        let rep = |b: Option<i64>| db::daily_report(&c, b, today, today).unwrap();
        assert_eq!((rep(Some(1)).revenue_cents, rep(Some(eld)).revenue_cents, rep(None).revenue_cents), (2000, 1500, 3500));
        assert_eq!(db::list_sales(&c, Some(eld), None).unwrap().len(), 1);
        assert_eq!(db::list_sales(&c, None, None).unwrap().len(), 2);
        assert_eq!(db::low_stock(&c, Some(eld), today).unwrap().len(), 2, "both medicines are out at ELD");
        assert_eq!(db::get_receipt(&c, 1).unwrap().branch, "Eldoret");
    }

    #[test]
    fn returns_and_adjustments_are_branch_bound() {
        let (mut c, eld) = setup();
        let today = d("2026-12-19");
        db::receive_stock(&c, 1, None, "Para", "B1", d("2028-01-01"), 10, 100, None, today).unwrap();
        let sale = db::create_sale(&mut c, 1, None, None, &[("Para".into(), 4)], None, today).unwrap();
        let items = [("Para".to_string(), 1)];
        assert!(db::return_items(&mut c, eld, None, sale.sale_id, &items, "x", false, today).is_err());
        assert!(db::return_items(&mut c, 1, None, sale.sale_id, &items, "x", false, today).is_ok());
        assert!(db::adjust_stock(&mut c, eld, None, "Para", "B1", -1, "x", today).is_err(), "batch is at MAIN");
        assert!(db::adjust_stock(&mut c, 1, None, "Para", "B1", -1, "x", today).is_ok());
        assert_eq!(db::sale_branch(&c, sale.sale_id).unwrap(), 1);
    }

    #[test]
    fn transfers_move_stock_atomically() {
        let (mut c, eld) = setup();
        let today = d("2026-12-19");
        db::receive_stock(&c, 1, None, "Para", "B1", d("2028-01-01"), 10, 100, None, today).unwrap();
        db::receive_stock(&c, 1, None, "Para", "OLD", d("2026-12-01") + chrono::Duration::days(0), 5, 100, None, d("2026-11-01")).unwrap();

        transfer_stock(&mut c, None, 1, eld, "Para", "B1", 4, today).unwrap();
        fn at(c: &Connection, b: i64) -> Vec<db::BatchRow> {
            db::list_batches(c, Some(b), Some("Para")).unwrap()
        }
        assert_eq!(at(&c, 1).iter().find(|x| x.batch_no == "B1").unwrap().quantity, 6);
        let moved = &at(&c, eld)[0];
        assert_eq!((moved.batch_no.as_str(), moved.quantity, moved.cost_cents, moved.expiry.as_str()), ("B1", 4, 100, "2028-01-01"));
        // Top-up of the same batch at the destination.
        transfer_stock(&mut c, None, 1, eld, "para", "B1", 2, today).unwrap();
        assert_eq!(at(&c, eld)[0].quantity, 6);

        assert!(transfer_stock(&mut c, None, 1, eld, "Para", "B1", 99, today).is_err(), "more than held");
        assert!(transfer_stock(&mut c, None, 1, eld, "Para", "B1", 0, today).is_err());
        assert!(transfer_stock(&mut c, None, 1, 1, "Para", "B1", 1, today).is_err(), "same branch");
        assert!(transfer_stock(&mut c, None, 1, eld, "Para", "NOPE", 1, today).is_err());
        assert!(transfer_stock(&mut c, None, 1, 77, "Para", "B1", 1, today).is_err(), "unknown branch");
        assert!(transfer_stock(&mut c, None, 1, eld, "Para", "OLD", 1, today).is_err(), "expired stock stays");
        // A conflicting expiry for the same batch number at the destination is refused, and nothing moves.
        db::receive_stock(&c, eld, None, "Amox", "X1", d("2029-05-05"), 1, 100, None, today).unwrap();
        db::receive_stock(&c, 1, None, "Amox", "X1", d("2028-02-02"), 5, 100, None, today).unwrap();
        assert!(transfer_stock(&mut c, None, 1, eld, "Amox", "X1", 2, today).is_err());
        assert_eq!(db::list_batches(&c, Some(1), Some("Amox")).unwrap()[0].quantity, 5);
        let log: i64 = c.query_row("SELECT COUNT(*) FROM stock_transfers", [], |r| r.get(0)).unwrap();
        assert_eq!(log, 2, "only the two successful transfers are logged");
    }

    #[test]
    fn closing_rules() {
        let (mut c, eld) = setup();
        let today = d("2026-12-19");
        db::receive_stock(&c, eld, None, "Para", "B1", d("2028-01-01"), 3, 100, None, today).unwrap();
        assert!(set_active(&c, "ELD", false).is_err(), "still holds stock");
        transfer_stock(&mut c, None, eld, 1, "Para", "B1", 3, today).unwrap();
        crate::staff::add_staff(&c, "amy", "Amy", crate::staff::Role::Assistant, "123456", Some(eld)).unwrap();
        assert!(set_active(&c, "ELD", false).is_err(), "active staff assigned");
        crate::staff::set_branch(&c, "amy", None).unwrap();
        set_active(&c, "ELD", false).unwrap();
        assert!(db::receive_stock(&c, eld, None, "Para", "B2", d("2028-01-01"), 1, 1, None, today).is_err(), "closed");
        assert!(create_sale_fails_when_closed(&mut c, eld, today));
        assert!(set_active(&c, "MAIN", false).is_err(), "last open branch");
        set_active(&c, "ELD", true).unwrap();
        assert_eq!(active_count(&c).unwrap(), 2);
    }

    fn create_sale_fails_when_closed(c: &mut Connection, branch: i64, today: NaiveDate) -> bool {
        db::create_sale(c, branch, None, None, &[("Para".into(), 1)], None, today).is_err()
    }

    #[test]
    fn staff_can_be_assigned_to_a_branch() {
        let (c, eld) = setup();
        crate::staff::add_staff(&c, "amy", "Amy", crate::staff::Role::Assistant, "123456", Some(eld)).unwrap();
        crate::staff::add_staff(&c, "root", "Root", crate::staff::Role::Admin, "123456", None).unwrap();
        let amy = crate::staff::authenticate(&c, "amy", "123456", 0).unwrap();
        let root = crate::staff::authenticate(&c, "root", "123456", 0).unwrap();
        assert_eq!((amy.branch_id, root.branch_id), (Some(eld), None));
        let list = crate::staff::list_staff(&c).unwrap();
        assert_eq!(list.iter().find(|s| s.username == "amy").unwrap().branch.as_deref(), Some("ELD"));
        assert!(crate::staff::set_branch(&c, "ghost", None).is_err());
    }

    #[test]
    fn upgrades_a_pre_branch_database_without_losing_stock_or_links() {
        let c = Connection::open_in_memory().unwrap();
        // The schema as it was before branches: UNIQUE (medicine_id, batch_no) and no branch columns.
        c.execute_batch(
            "CREATE TABLE medicines (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                generic_name TEXT, category TEXT, unit_price_cents INTEGER NOT NULL,
                reorder_level INTEGER NOT NULL DEFAULT 10, requires_prescription INTEGER NOT NULL DEFAULT 0,
                controlled INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE suppliers (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE, phone TEXT);
             CREATE TABLE batches (id INTEGER PRIMARY KEY, medicine_id INTEGER NOT NULL REFERENCES medicines(id),
                supplier_id INTEGER REFERENCES suppliers(id), batch_no TEXT NOT NULL, expiry_date TEXT NOT NULL,
                quantity INTEGER NOT NULL CHECK (quantity >= 0), cost_cents INTEGER NOT NULL CHECK (cost_cents >= 0),
                received_at TEXT NOT NULL, UNIQUE (medicine_id, batch_no));
             CREATE TABLE sales (id INTEGER PRIMARY KEY, customer_id INTEGER, sold_at TEXT NOT NULL,
                total_cents INTEGER NOT NULL, prescription_ref TEXT);
             CREATE TABLE sale_items (id INTEGER PRIMARY KEY, sale_id INTEGER NOT NULL REFERENCES sales(id),
                medicine_id INTEGER NOT NULL REFERENCES medicines(id), batch_id INTEGER NOT NULL REFERENCES batches(id),
                quantity INTEGER NOT NULL CHECK (quantity > 0), unit_price_cents INTEGER NOT NULL);
             INSERT INTO medicines (id, name, unit_price_cents) VALUES (1, 'Old Med', 100);
             INSERT INTO batches (id, medicine_id, batch_no, expiry_date, quantity, cost_cents, received_at)
                VALUES (7, 1, 'LEGACY', '2028-01-01', 40, 60, '2026-01-01');
             INSERT INTO sales (id, sold_at, total_cents) VALUES (1, '2026-06-01', 200);
             INSERT INTO sale_items (sale_id, medicine_id, batch_id, quantity, unit_price_cents) VALUES (1, 1, 7, 2, 100);",
        )
        .unwrap();

        db::init(&c).unwrap();
        db::init(&c).unwrap(); // idempotent

        let b = db::list_batches(&c, Some(1), None).unwrap();
        assert_eq!((b[0].batch_no.as_str(), b[0].quantity), ("LEGACY", 40), "stock moved to MAIN");
        let bad: i64 = c.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).unwrap();
        assert_eq!(bad, 0, "sale_items still point at the rebuilt batches table");
        assert_eq!(db::sale_branch(&c, 1).unwrap(), 1, "old sales belong to MAIN");
        // The relaxed uniqueness works: the same batch number can now exist at another branch.
        let eld = add_branch(&c, "ELD", "Eldoret").unwrap();
        db::receive_stock(&c, eld, None, "Old Med", "LEGACY", d("2028-01-01"), 5, 60, None, d("2026-12-19")).unwrap();
        assert_eq!(db::list_batches(&c, None, None).unwrap().len(), 2);
        let ix: i64 = c
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_batches_branch_med_exp'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ix, 1);

        // Existing stock got exactly one 'opening' ledger entry, so the ledger explains the shelf from day one.
        let led = db::ledger(&c, Some(1), false, None, None).unwrap();
        assert_eq!((led[0].kind.as_str(), led[0].delta, led[0].balance), ("opening", 40, 40));
        assert_eq!(led.len(), 1);
        assert!(db::ledger_drift(&c, None).unwrap().is_empty());
        let flag: i64 = c.query_row("SELECT COUNT(*) FROM meta WHERE key = 'ledger_started'", [], |r| r.get(0)).unwrap();
        assert_eq!(flag, 1);
        // A batch slipped in behind the program's back is NOT given an opening balance on the next start.
        c.execute(
            "INSERT INTO batches (medicine_id, batch_no, expiry_date, quantity, cost_cents, received_at, branch_id)
             VALUES (1, 'SNEAKY', '2028-01-01', 3, 1, '2026-12-01', 1)",
            [],
        )
        .unwrap();
        db::init(&c).unwrap();
        assert_eq!(db::ledger_drift(&c, None).unwrap().len(), 1);
    }
}
