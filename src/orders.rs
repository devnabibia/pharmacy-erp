//! Purchase orders: manual orders, data-driven reorder suggestions, auto-drafting per
//! supplier, and receiving deliveries (including partial ones) into stock batches.
//!
//! Lifecycle: draft -> ordered -> received   (draft or untouched ordered -> cancelled)

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension};

use crate::db;
use crate::staff::Staff;

/// Which branch an order belongs to (it is delivered to and paid for by that branch's stock).
pub fn po_branch(conn: &Connection, po_id: i64) -> Result<i64> {
    conn.query_row("SELECT branch_id FROM purchase_orders WHERE id = ?1", [po_id], |r| r.get(0))
        .optional()?
        .with_context(|| format!("no purchase order #{po_id}"))
}

fn status_of(conn: &Connection, po_id: i64) -> Result<String> {
    conn.query_row("SELECT status FROM purchase_orders WHERE id = ?1", [po_id], |r| r.get(0))
        .optional()?
        .with_context(|| format!("no purchase order #{po_id}"))
}

fn last_cost(conn: &Connection, medicine_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT cost_cents FROM batches WHERE medicine_id = ?1 ORDER BY received_at DESC, id DESC LIMIT 1",
            [medicine_id],
            |r| r.get(0),
        )
        .optional()?)
}

fn last_supplier(conn: &Connection, medicine_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT s.name FROM batches b JOIN suppliers s ON s.id = b.supplier_id
             WHERE b.medicine_id = ?1 ORDER BY b.received_at DESC, b.id DESC LIMIT 1",
            [medicine_id],
            |r| r.get(0),
        )
        .optional()?)
}

// ---------- building an order ----------

pub fn create_po(
    conn: &Connection,
    branch: i64,
    staff: Option<&Staff>,
    supplier: &str,
    note: Option<&str>,
    today: NaiveDate,
) -> Result<i64> {
    crate::branches::require_active(conn, branch)?;
    let sid: i64 = conn
        .query_row("SELECT id FROM suppliers WHERE name = ?1", [supplier], |r| r.get(0))
        .optional()?
        .with_context(|| format!("unknown supplier '{supplier}' (add it first)"))?;
    conn.execute(
        "INSERT INTO purchase_orders (supplier_id, created_at, note, created_by, branch_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![sid, today.to_string(), note, staff.map(|s| s.id), branch],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Add a line to a draft, or change its quantity/cost if the medicine is already on it.
/// With no explicit cost, the cost of the most recently received batch is used.
pub fn add_line(conn: &Connection, po_id: i64, medicine: &str, qty: i64, cost_cents: Option<i64>) -> Result<()> {
    if qty <= 0 {
        bail!("quantity must be positive");
    }
    let st = status_of(conn, po_id)?;
    if st != "draft" {
        bail!("PO #{po_id} is {st}; only draft orders can be edited");
    }
    let med_id = db::medicine_id(conn, medicine)?;
    let cost = match cost_cents {
        Some(c) => c,
        None => last_cost(conn, med_id)?
            .with_context(|| format!("no cost on record for '{medicine}'; pass --cost"))?,
    };
    conn.execute(
        "INSERT INTO po_lines (po_id, medicine_id, qty_ordered, unit_cost_cents) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (po_id, medicine_id) DO UPDATE SET
             qty_ordered = excluded.qty_ordered, unit_cost_cents = excluded.unit_cost_cents",
        params![po_id, med_id, qty, cost],
    )?;
    Ok(())
}

pub fn remove_line(conn: &Connection, po_id: i64, medicine: &str) -> Result<()> {
    let st = status_of(conn, po_id)?;
    if st != "draft" {
        bail!("PO #{po_id} is {st}; only draft orders can be edited");
    }
    let med_id = db::medicine_id(conn, medicine)?;
    let n = conn.execute("DELETE FROM po_lines WHERE po_id = ?1 AND medicine_id = ?2", params![po_id, med_id])?;
    if n == 0 {
        bail!("'{medicine}' is not on PO #{po_id}");
    }
    Ok(())
}

pub fn send_po(conn: &Connection, po_id: i64, today: NaiveDate) -> Result<()> {
    let st = status_of(conn, po_id)?;
    if st != "draft" {
        bail!("PO #{po_id} is already {st}");
    }
    let lines: i64 = conn.query_row("SELECT COUNT(*) FROM po_lines WHERE po_id = ?1", [po_id], |r| r.get(0))?;
    if lines == 0 {
        bail!("PO #{po_id} has no lines");
    }
    conn.execute(
        "UPDATE purchase_orders SET status = 'ordered', ordered_at = ?1 WHERE id = ?2",
        params![today.to_string(), po_id],
    )?;
    Ok(())
}

pub fn cancel_po(conn: &Connection, po_id: i64) -> Result<()> {
    match status_of(conn, po_id)?.as_str() {
        "draft" => {}
        "ordered" => {
            let got: i64 = conn.query_row(
                "SELECT COALESCE(SUM(qty_received), 0) FROM po_lines WHERE po_id = ?1",
                [po_id],
                |r| r.get(0),
            )?;
            if got > 0 {
                bail!("PO #{po_id} is partly received and cannot be cancelled");
            }
        }
        other => bail!("PO #{po_id} is {other} and cannot be cancelled"),
    }
    conn.execute("UPDATE purchase_orders SET status = 'cancelled' WHERE id = ?1", [po_id])?;
    Ok(())
}

// ---------- viewing ----------

pub struct PoSummary {
    pub id: i64,
    pub branch: String,
    pub supplier: String,
    pub status: String,
    pub created_at: String,
    pub lines: i64,
    pub total_cents: i64,
}

pub fn list_pos(conn: &Connection, branch: Option<i64>, status: Option<&str>) -> Result<Vec<PoSummary>> {
    let mut st = conn.prepare(
        "SELECT p.id, br.code, s.name, p.status, p.created_at, COUNT(l.id),
                COALESCE(SUM(l.qty_ordered * l.unit_cost_cents), 0)
         FROM purchase_orders p JOIN suppliers s ON s.id = p.supplier_id
         JOIN branches br ON br.id = p.branch_id
         LEFT JOIN po_lines l ON l.po_id = p.id
         WHERE (?1 IS NULL OR p.status = ?1) AND (?2 IS NULL OR p.branch_id = ?2)
         GROUP BY p.id ORDER BY p.id DESC LIMIT 100",
    )?;
    let rows = st
        .query_map(params![status, branch], |r| {
            Ok(PoSummary {
                id: r.get(0)?,
                branch: r.get(1)?,
                supplier: r.get(2)?,
                status: r.get(3)?,
                created_at: r.get(4)?,
                lines: r.get(5)?,
                total_cents: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub struct PoLine {
    pub medicine: String,
    pub qty_ordered: i64,
    pub qty_received: i64,
    pub unit_cost_cents: i64,
}

pub struct PoDetail {
    pub id: i64,
    pub branch: String,
    pub supplier: String,
    pub status: String,
    pub created_at: String,
    pub ordered_at: Option<String>,
    pub note: Option<String>,
    pub created_by: Option<String>,
    pub lines: Vec<PoLine>,
    pub total_cents: i64,
}

pub fn get_po(conn: &Connection, po_id: i64) -> Result<PoDetail> {
    let (supplier, status, created_at, ordered_at, note, created_by, branch): (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    ) = conn
        .query_row(
            "SELECT s.name, p.status, p.created_at, p.ordered_at, p.note, u.username, br.code
             FROM purchase_orders p JOIN suppliers s ON s.id = p.supplier_id
             JOIN branches br ON br.id = p.branch_id
             LEFT JOIN staff u ON u.id = p.created_by WHERE p.id = ?1",
            [po_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?
        .with_context(|| format!("no purchase order #{po_id}"))?;
    let mut st = conn.prepare(
        "SELECT m.name, l.qty_ordered, l.qty_received, l.unit_cost_cents
         FROM po_lines l JOIN medicines m ON m.id = l.medicine_id WHERE l.po_id = ?1 ORDER BY m.name",
    )?;
    let lines = st
        .query_map([po_id], |r| {
            Ok(PoLine {
                medicine: r.get(0)?,
                qty_ordered: r.get(1)?,
                qty_received: r.get(2)?,
                unit_cost_cents: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let total_cents = lines.iter().map(|l| l.qty_ordered * l.unit_cost_cents).sum();
    Ok(PoDetail { id: po_id, branch, supplier, status, created_at, ordered_at, note, created_by, lines, total_cents })
}

// ---------- receiving ----------

pub struct ReceiveLine {
    pub medicine: String,
    pub qty: i64,
    pub batch: String,
    pub expiry: NaiveDate,
}

/// Book a (possibly partial) delivery against an ordered PO. Creates the stock batches at the
/// PO's agreed cost, from the PO's supplier. All-or-nothing. Returns the PO's new status.
pub fn receive_po(conn: &mut Connection, branch: i64, staff: Option<&Staff>, po_id: i64, lines: &[ReceiveLine], today: NaiveDate) -> Result<String> {
    if lines.is_empty() {
        bail!("nothing to receive");
    }
    let tx = conn.transaction()?;
    let st = status_of(&tx, po_id)?;
    if st != "ordered" {
        bail!("PO #{po_id} is {st}; only ordered POs can be received (draft orders must be sent first)");
    }
    let po_br: i64 = tx.query_row("SELECT branch_id FROM purchase_orders WHERE id = ?1", [po_id], |r| r.get(0))?;
    if po_br != branch {
        bail!("PO #{po_id} is for another branch; it must be received there");
    }
    let supplier: String = tx.query_row(
        "SELECT s.name FROM purchase_orders p JOIN suppliers s ON s.id = p.supplier_id WHERE p.id = ?1",
        [po_id],
        |r| r.get(0),
    )?;
    for rl in lines {
        if rl.qty <= 0 {
            bail!("quantity for '{}' must be positive", rl.medicine);
        }
        let (line_id, ordered, received, cost, name): (i64, i64, i64, i64, String) = tx
            .query_row(
                "SELECT l.id, l.qty_ordered, l.qty_received, l.unit_cost_cents, m.name
                 FROM po_lines l JOIN medicines m ON m.id = l.medicine_id
                 WHERE l.po_id = ?1 AND m.name = ?2",
                params![po_id, rl.medicine],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
            .with_context(|| format!("'{}' is not on PO #{po_id}", rl.medicine))?;
        let outstanding = ordered - received;
        if rl.qty > outstanding {
            bail!("'{name}': delivered {} but only {outstanding} outstanding on PO #{po_id}", rl.qty);
        }
        db::receive_stock(&tx, branch, staff, &name, &rl.batch, rl.expiry, rl.qty, cost, Some(&supplier), today)?;
        tx.execute("UPDATE po_lines SET qty_received = qty_received + ?1 WHERE id = ?2", params![rl.qty, line_id])?;
    }
    let open: i64 = tx.query_row(
        "SELECT COUNT(*) FROM po_lines WHERE po_id = ?1 AND qty_received < qty_ordered",
        [po_id],
        |r| r.get(0),
    )?;
    let new_status = if open == 0 { "received" } else { "ordered" };
    tx.execute("UPDATE purchase_orders SET status = ?1 WHERE id = ?2", params![new_status, po_id])?;
    tx.commit()?;
    Ok(new_status.to_string())
}

// ---------- reorder suggestions ----------

pub struct Suggestion {
    pub medicine: String,
    pub in_stock: i64,
    /// Outstanding quantity on draft and ordered POs.
    pub pending: i64,
    pub reorder_level: i64,
    /// Net units sold during the look-back window.
    pub sold: i64,
    pub qty: i64,
    pub unit_cost_cents: Option<i64>,
    pub supplier: Option<String>,
}

/// Suggest what to buy. A medicine qualifies when unexpired stock plus what is already on
/// order is at or below its reorder level. The target level is the larger of twice the
/// reorder level and `cover_days` of sales at the recent rate (net of returns, measured over
/// `lookback_days`); the suggestion is target minus stock minus pending.
pub fn suggest(conn: &Connection, branch: i64, today: NaiveDate, lookback_days: i64, cover_days: i64) -> Result<Vec<Suggestion>> {
    if lookback_days <= 0 || cover_days <= 0 {
        bail!("lookback and cover days must be positive");
    }
    let start = (today - chrono::Duration::days(lookback_days)).to_string();
    let today_s = today.to_string();
    let meds: Vec<(i64, String, i64)> = {
        let mut st = conn.prepare(
            "SELECT m.id, m.name, COALESCE((SELECT r.reorder_level FROM branch_reorder_levels r
                                            WHERE r.medicine_id = m.id AND r.branch_id = ?1), m.reorder_level)
             FROM medicines m ORDER BY m.name",
        )?;
        let rows = st
            .query_map([branch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut out = Vec::new();
    for (id, name, reorder) in meds {
        let stock: i64 = conn.query_row(
            "SELECT COALESCE(SUM(quantity), 0) FROM batches WHERE medicine_id = ?1 AND expiry_date >= ?2 AND branch_id = ?3",
            params![id, today_s, branch],
            |r| r.get(0),
        )?;
        let pending: i64 = conn.query_row(
            "SELECT COALESCE(SUM(l.qty_ordered - l.qty_received), 0)
             FROM po_lines l JOIN purchase_orders p ON p.id = l.po_id
             WHERE l.medicine_id = ?1 AND p.status IN ('draft', 'ordered') AND p.branch_id = ?2",
            params![id, branch],
            |r| r.get(0),
        )?;
        if stock + pending > reorder {
            continue;
        }
        let sold: i64 = conn.query_row(
            "SELECT
               (SELECT COALESCE(SUM(si.quantity), 0) FROM sale_items si JOIN sales s ON s.id = si.sale_id
                 WHERE si.medicine_id = ?1 AND s.sold_at > ?2 AND s.sold_at <= ?3 AND s.branch_id = ?4)
             - (SELECT COALESCE(SUM(ri.quantity), 0) FROM return_items ri
                 JOIN returns r ON r.id = ri.return_id JOIN sale_items si ON si.id = ri.sale_item_id
                 WHERE si.medicine_id = ?1 AND r.returned_at > ?2 AND r.returned_at <= ?3 AND (SELECT branch_id FROM sales WHERE id = si.sale_id) = ?4)",
            params![id, start, today_s, branch],
            |r| r.get(0),
        )?;
        let sold = sold.max(0);
        let by_velocity = (sold * cover_days + lookback_days - 1) / lookback_days;
        let target = (reorder * 2).max(by_velocity);
        let qty = target - stock - pending;
        if qty <= 0 {
            continue;
        }
        out.push(Suggestion {
            medicine: name,
            in_stock: stock,
            pending,
            reorder_level: reorder,
            sold,
            qty,
            unit_cost_cents: last_cost(conn, id)?,
            supplier: last_supplier(conn, id)?,
        });
    }
    Ok(out)
}

#[derive(Debug, Default)]
pub struct AutoDraft {
    pub po_ids: Vec<i64>,
    /// Medicines left out because no supplier is on record and no default was given.
    pub skipped: Vec<String>,
    /// Lines drafted at cost 0 because no purchase cost is on record; fix before sending.
    pub no_cost: Vec<String>,
}

/// Turn the current suggestions into one draft PO per supplier. Medicines already covered by
/// a draft or ordered PO are not suggested again, so running this twice does not duplicate.
pub fn auto_draft(
    conn: &mut Connection,
    branch: i64,
    staff: Option<&Staff>,
    today: NaiveDate,
    lookback_days: i64,
    cover_days: i64,
    default_supplier: Option<&str>,
) -> Result<AutoDraft> {
    let suggestions = suggest(conn, branch, today, lookback_days, cover_days)?;
    let tx = conn.transaction()?;
    let mut result = AutoDraft::default();
    let mut groups: Vec<(String, Vec<&Suggestion>)> = Vec::new();
    for s in &suggestions {
        let Some(sup) = s.supplier.clone().or_else(|| default_supplier.map(str::to_owned)) else {
            result.skipped.push(s.medicine.clone());
            continue;
        };
        match groups.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&sup)) {
            Some((_, v)) => v.push(s),
            None => groups.push((sup, vec![s])),
        }
    }
    for (supplier, items) in groups {
        let po = create_po(&tx, branch, staff, &supplier, Some("auto-drafted from reorder suggestions"), today)?;
        for s in items {
            if s.unit_cost_cents.is_none() {
                result.no_cost.push(s.medicine.clone());
            }
            add_line(&tx, po, &s.medicine, s.qty, Some(s.unit_cost_cents.unwrap_or(0)))?;
        }
        result.po_ids.push(po);
    }
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn setup() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        db::add_supplier(&c, "Acme", None).unwrap();
        db::add_supplier(&c, "Bolt", None).unwrap();
        db::add_medicine(&c, "A", None, None, 500, 10, false, false).unwrap();
        db::add_medicine(&c, "B", None, None, 900, 10, false, false).unwrap();
        db::add_medicine(&c, "C", None, None, 100, 5, false, false).unwrap();
        c
    }

    fn rl(m: &str, qty: i64, batch: &str, exp: &str) -> ReceiveLine {
        ReceiveLine { medicine: m.into(), qty, batch: batch.into(), expiry: d(exp) }
    }

    #[test]
    fn lifecycle_with_partial_receipt() {
        let mut c = setup();
        let today = d("2026-12-19");
        let po = create_po(&c, 1, None, "Acme", Some("weekly"), today).unwrap();
        assert!(send_po(&c, po, today).is_err(), "empty PO cannot be sent");
        add_line(&c, po, "A", 50, Some(200)).unwrap();
        add_line(&c, po, "B", 20, Some(300)).unwrap();
        add_line(&c, po, "a", 60, Some(210)).unwrap(); // case-insensitive upsert replaces the A line
        let detail = get_po(&c, po).unwrap();
        assert_eq!(detail.lines.len(), 2);
        assert_eq!(detail.total_cents, 60 * 210 + 20 * 300);

        assert!(receive_po(&mut c, 1, None, po, &[rl("A", 1, "X", "2028-01-01")], today).is_err(), "draft cannot be received");
        send_po(&c, po, today).unwrap();
        assert!(add_line(&c, po, "C", 1, Some(1)).is_err(), "sent POs are frozen");
        assert!(remove_line(&c, po, "A").is_err());

        // Partial delivery: stays 'ordered'; stock appears at the PO cost and supplier.
        let s = receive_po(&mut c, 1, None, po, &[rl("A", 40, "A-1", "2028-01-01"), rl("B", 20, "B-1", "2028-01-01")], today).unwrap();
        assert_eq!(s, "ordered");
        let batches = db::list_batches(&c, None, Some("A")).unwrap();
        assert_eq!((batches[0].quantity, batches[0].cost_cents), (40, 210));
        let sup: String = c
            .query_row("SELECT s.name FROM batches b JOIN suppliers s ON s.id=b.supplier_id WHERE b.batch_no='A-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sup, "Acme");

        // Cannot over-receive, cannot receive something not on the PO.
        assert!(receive_po(&mut c, 1, None, po, &[rl("A", 21, "A-2", "2028-01-01")], today).is_err());
        assert!(receive_po(&mut c, 1, None, po, &[rl("C", 1, "C-1", "2028-01-01")], today).is_err());
        assert!(cancel_po(&c, po).is_err(), "partly received POs cannot be cancelled");

        assert_eq!(receive_po(&mut c, 1, None, po, &[rl("A", 20, "A-2", "2028-06-01")], today).unwrap(), "received");
        assert!(receive_po(&mut c, 1, None, po, &[rl("A", 1, "A-3", "2028-01-01")], today).is_err(), "already complete");
        assert_eq!(list_pos(&c, None, Some("received")).unwrap().len(), 1);
        assert_eq!(list_pos(&c, None, Some("draft")).unwrap().len(), 0);
    }

    #[test]
    fn failed_receipt_changes_nothing() {
        let mut c = setup();
        let today = d("2026-12-19");
        let po = create_po(&c, 1, None, "Acme", None, today).unwrap();
        add_line(&c, po, "A", 10, Some(100)).unwrap();
        add_line(&c, po, "B", 10, Some(100)).unwrap();
        send_po(&c, po, today).unwrap();
        // Second line is already expired, so the first must be rolled back too.
        let r = receive_po(&mut c, 1, None, po, &[rl("A", 10, "A-1", "2028-01-01"), rl("B", 10, "B-1", "2020-01-01")], today);
        assert!(r.is_err());
        assert_eq!(db::list_batches(&c, None, None).unwrap().len(), 0);
        assert_eq!(get_po(&c, po).unwrap().lines.iter().map(|l| l.qty_received).sum::<i64>(), 0);
    }

    #[test]
    fn cost_defaults_to_last_batch_and_cancel_rules() {
        let c = setup();
        let today = d("2026-12-19");
        let po = create_po(&c, 1, None, "Acme", None, today).unwrap();
        assert!(add_line(&c, po, "A", 5, None).is_err(), "no cost on record yet");
        assert!(add_line(&c, po, "A", 0, Some(1)).is_err());
        assert!(add_line(&c, po, "Nope", 5, Some(1)).is_err());
        assert!(create_po(&c, 1, None, "Nobody", None, today).is_err());
        db::receive_stock(&c, 1, None, "A", "OLD", d("2028-01-01"), 1, 123, None, d("2026-10-01")).unwrap();
        add_line(&c, po, "A", 5, None).unwrap();
        assert_eq!(get_po(&c, po).unwrap().lines[0].unit_cost_cents, 123);
        cancel_po(&c, po).unwrap();
        assert!(cancel_po(&c, po).is_err());
        assert!(send_po(&c, po, today).is_err());
        assert!(get_po(&c, 999).is_err());
    }

    #[test]
    fn suggestions_use_velocity_pending_and_supplier_history() {
        let mut c = setup();
        let today = d("2026-12-19");
        let old = d("2026-10-01");
        db::receive_stock(&c, 1, None, "A", "A0", d("2028-01-01"), 5, 200, Some("Acme"), old).unwrap();
        db::receive_stock(&c, 1, None, "B", "B0", d("2028-01-01"), 100, 300, Some("Acme"), old).unwrap();
        db::create_sale(&mut c, 1, None, None, &[("A".into(), 5)], None, today).unwrap();
        db::create_sale(&mut c, 1, None, None, &[("B".into(), 90)], None, today).unwrap();
        // A sale outside the window must not count towards velocity.
        db::receive_stock(&c, 1, None, "C", "C0", d("2028-01-01"), 50, 40, None, old).unwrap();
        db::create_sale(&mut c, 1, None, None, &[("C".into(), 50)], None, d("2026-10-02")).unwrap();

        let sug = suggest(&c, 1, today, 30, 60).unwrap();
        let by = |n: &str| sug.iter().find(|s| s.medicine == n).unwrap();
        assert_eq!(sug.len(), 3);
        assert_eq!((by("A").qty, by("A").unit_cost_cents, by("A").supplier.as_deref()), (20, Some(200), Some("Acme")));
        // B: stock 10, sold 90 in 30d, cover 60d -> target 180 -> buy 170.
        assert_eq!((by("B").in_stock, by("B").sold, by("B").qty), (10, 90, 170));
        assert_eq!((by("C").sold, by("C").qty), (0, 10), "old sales are outside the window");
        assert_eq!(by("C").supplier, None);

        let res = auto_draft(&mut c, 1, None, today, 30, 60, None).unwrap();
        assert_eq!(res.po_ids.len(), 1);
        assert_eq!(res.skipped, vec!["C".to_string()]);
        let po = get_po(&c, res.po_ids[0]).unwrap();
        assert_eq!(po.supplier, "Acme");
        assert_eq!(po.total_cents, 20 * 200 + 170 * 300);

        // Drafts count as pending, so nothing is duplicated.
        let again = auto_draft(&mut c, 1, None, today, 30, 60, None).unwrap();
        assert!(again.po_ids.is_empty());
        assert_eq!(list_pos(&c, None, None).unwrap().len(), 1);
        assert_eq!(suggest(&c, 1, today, 30, 60).unwrap().len(), 1);

        // A default supplier picks up the leftovers; unknown cost is reported.
        let third = auto_draft(&mut c, 1, None, today, 30, 60, Some("Bolt")).unwrap();
        assert_eq!(third.po_ids.len(), 1);
        assert!(third.no_cost.is_empty(), "C has a recorded cost from its old batch (40)");
        assert_eq!(get_po(&c, third.po_ids[0]).unwrap().supplier, "Bolt");
    }

    #[test]
    fn auto_draft_flags_missing_cost_and_enough_stock_means_no_suggestion() {
        let mut c = setup();
        let today = d("2026-12-19");
        // Nothing in stock, no history anywhere: A, B, C all qualify but have no supplier or cost.
        let res = auto_draft(&mut c, 1, None, today, 30, 30, Some("Acme")).unwrap();
        assert_eq!(res.po_ids.len(), 1);
        assert_eq!(res.no_cost.len(), 3);
        // Receiving above reorder level removes the suggestion.
        db::receive_stock(&c, 1, None, "A", "A1", d("2028-01-01"), 500, 100, None, today).unwrap();
        assert!(suggest(&c, 1, today, 30, 30).unwrap().iter().all(|s| s.medicine != "A"));
        assert!(suggest(&c, 1, today, 0, 30).is_err());
    }

    #[test]
    fn suggestions_use_the_branchs_own_reorder_level() {
        let c = setup();
        let today = d("2026-12-19");
        let eld = crate::branches::add_branch(&c, "ELD", "Eldoret").unwrap();
        for (br, batch) in [(1, "M1"), (eld, "E1")] {
            db::receive_stock(&c, br, None, "A", batch, d("2028-01-01"), 15, 100, None, today).unwrap();
        }
        let for_a = |c: &Connection, br: i64| suggest(c, br, today, 30, 30).unwrap().into_iter().find(|s| s.medicine == "A");
        assert!(for_a(&c, 1).is_none() && for_a(&c, eld).is_none(), "15 is above the default level of 10 everywhere");

        db::set_reorder_level(&c, Some(eld), "A", 20).unwrap();
        let s = for_a(&c, eld).expect("Eldoret now needs A");
        assert_eq!((s.in_stock, s.reorder_level, s.qty), (15, 20, 25), "target = 2 x 20, minus 15 in stock");
        assert!(for_a(&c, 1).is_none(), "MAIN keeps the default");
    }
}
