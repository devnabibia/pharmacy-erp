//! Supplier invoices and payments (accounts payable): record what you owe, what you have
//! paid, what is overdue, and an ageing summary per supplier.
//!
//! An invoice can be linked to a purchase order; if the invoiced total is more than the
//! value actually received against that order, a warning is returned (a basic 3-way match).

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension};

use crate::staff::Staff;

pub const METHODS: [&str; 5] = ["cash", "bank", "mobile", "cheque", "other"];

fn label(status: &str, amount: i64, paid: i64, due: &str, today: &str) -> &'static str {
    if status == "void" {
        "void"
    } else if paid >= amount {
        "paid"
    } else if due < today {
        "overdue"
    } else if paid > 0 {
        "partial"
    } else {
        "open"
    }
}

fn supplier_id(conn: &Connection, name: &str) -> Result<i64> {
    conn.query_row("SELECT id FROM suppliers WHERE name = ?1", [name], |r| r.get(0))
        .optional()?
        .with_context(|| format!("unknown supplier '{name}'"))
}

pub struct Added {
    pub id: i64,
    /// Set when the invoice looks inconsistent with the purchase order it is linked to.
    pub warning: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn add_invoice(
    conn: &Connection,
    staff: Option<&Staff>,
    supplier: &str,
    invoice_no: &str,
    amount_cents: i64,
    issued: NaiveDate,
    due: NaiveDate,
    po_id: Option<i64>,
    note: Option<&str>,
    today: NaiveDate,
) -> Result<Added> {
    if invoice_no.trim().is_empty() {
        bail!("an invoice number is required");
    }
    if amount_cents <= 0 {
        bail!("invoice amount must be positive");
    }
    if due < issued {
        bail!("due date {due} is before the issue date {issued}");
    }
    let sid = supplier_id(conn, supplier)?;
    if let Some(po) = po_id {
        let po_sup: i64 = conn
            .query_row("SELECT supplier_id FROM purchase_orders WHERE id = ?1", [po], |r| r.get(0))
            .optional()?
            .with_context(|| format!("no purchase order #{po}"))?;
        if po_sup != sid {
            bail!("PO #{po} is for a different supplier than '{supplier}'");
        }
    }
    conn.execute(
        "INSERT INTO supplier_invoices (supplier_id, invoice_no, po_id, issued_on, due_on, amount_cents, note, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![sid, invoice_no.trim(), po_id, issued.to_string(), due.to_string(), amount_cents, note, staff.map(|s| s.id), today.to_string()],
    )
    .with_context(|| format!("could not record invoice '{invoice_no}' (already recorded for {supplier}?)"))?;
    let id = conn.last_insert_rowid();

    let warning = match po_id {
        Some(po) => {
            let received: i64 = conn.query_row(
                "SELECT COALESCE(SUM(qty_received * unit_cost_cents), 0) FROM po_lines WHERE po_id = ?1",
                [po],
                |r| r.get(0),
            )?;
            let invoiced: i64 = conn.query_row(
                "SELECT COALESCE(SUM(amount_cents), 0) FROM supplier_invoices WHERE po_id = ?1 AND status = 'open'",
                [po],
                |r| r.get(0),
            )?;
            (invoiced > received).then(|| {
                format!(
                    "invoices on PO #{po} now total {} but only {} has been received against it",
                    crate::db::fmt_money(invoiced),
                    crate::db::fmt_money(received)
                )
            })
        }
        None => None,
    };
    Ok(Added { id, warning })
}

pub struct PaymentRow {
    pub paid_on: String,
    pub amount_cents: i64,
    pub method: String,
    pub reference: Option<String>,
    pub paid_by: Option<String>,
}

pub struct InvoiceDetail {
    pub id: i64,
    pub supplier: String,
    pub invoice_no: String,
    pub po_id: Option<i64>,
    pub issued_on: String,
    pub due_on: String,
    pub amount_cents: i64,
    pub paid_cents: i64,
    pub status: &'static str,
    pub note: Option<String>,
    pub payments: Vec<PaymentRow>,
}

pub fn get_invoice(conn: &Connection, id: i64, today: NaiveDate) -> Result<InvoiceDetail> {
    let (supplier, invoice_no, po_id, issued_on, due_on, amount, status, note): (
        String,
        String,
        Option<i64>,
        String,
        String,
        i64,
        String,
        Option<String>,
    ) = conn
        .query_row(
            "SELECT s.name, i.invoice_no, i.po_id, i.issued_on, i.due_on, i.amount_cents, i.status, i.note
             FROM supplier_invoices i JOIN suppliers s ON s.id = i.supplier_id WHERE i.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
        )
        .optional()?
        .with_context(|| format!("no invoice #{id}"))?;
    let mut st = conn.prepare(
        "SELECT p.paid_on, p.amount_cents, p.method, p.reference, u.username
         FROM supplier_payments p LEFT JOIN staff u ON u.id = p.paid_by WHERE p.invoice_id = ?1 ORDER BY p.id",
    )?;
    let payments = st
        .query_map([id], |r| {
            Ok(PaymentRow {
                paid_on: r.get(0)?,
                amount_cents: r.get(1)?,
                method: r.get(2)?,
                reference: r.get(3)?,
                paid_by: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let paid_cents: i64 = payments.iter().map(|p| p.amount_cents).sum();
    let status = label(&status, amount, paid_cents, &due_on, &today.to_string());
    Ok(InvoiceDetail { id, supplier, invoice_no, po_id, issued_on, due_on, amount_cents: amount, paid_cents, status, note, payments })
}

/// Record a payment. Partial payments are fine; paying more than the balance is not.
pub fn pay_invoice(
    conn: &mut Connection,
    staff: Option<&Staff>,
    id: i64,
    amount_cents: i64,
    method: &str,
    reference: Option<&str>,
    today: NaiveDate,
) -> Result<i64> {
    if amount_cents <= 0 {
        bail!("payment must be positive");
    }
    if !METHODS.contains(&method) {
        bail!("payment method must be one of: {}", METHODS.join(", "));
    }
    let tx = conn.transaction()?;
    let (amount, status): (i64, String) = tx
        .query_row("SELECT amount_cents, status FROM supplier_invoices WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .with_context(|| format!("no invoice #{id}"))?;
    if status == "void" {
        bail!("invoice #{id} is void");
    }
    let paid: i64 =
        tx.query_row("SELECT COALESCE(SUM(amount_cents), 0) FROM supplier_payments WHERE invoice_id = ?1", [id], |r| r.get(0))?;
    let balance = amount - paid;
    if balance <= 0 {
        bail!("invoice #{id} is already fully paid");
    }
    if amount_cents > balance {
        bail!("payment of {} exceeds the outstanding balance of {}", crate::db::fmt_money(amount_cents), crate::db::fmt_money(balance));
    }
    tx.execute(
        "INSERT INTO supplier_payments (invoice_id, paid_on, amount_cents, method, reference, paid_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, today.to_string(), amount_cents, method, reference, staff.map(|s| s.id)],
    )?;
    tx.commit()?;
    Ok(balance - amount_cents)
}

/// Void a mistaken invoice. Only possible while nothing has been paid against it.
pub fn void_invoice(conn: &Connection, id: i64) -> Result<()> {
    let status: String = conn
        .query_row("SELECT status FROM supplier_invoices WHERE id = ?1", [id], |r| r.get(0))
        .optional()?
        .with_context(|| format!("no invoice #{id}"))?;
    if status == "void" {
        bail!("invoice #{id} is already void");
    }
    let paid: i64 =
        conn.query_row("SELECT COALESCE(SUM(amount_cents), 0) FROM supplier_payments WHERE invoice_id = ?1", [id], |r| r.get(0))?;
    if paid > 0 {
        bail!("invoice #{id} has payments recorded and cannot be voided");
    }
    conn.execute("UPDATE supplier_invoices SET status = 'void' WHERE id = ?1", [id])?;
    Ok(())
}

pub struct InvoiceRow {
    pub id: i64,
    pub supplier: String,
    pub invoice_no: String,
    pub issued_on: String,
    pub due_on: String,
    pub amount_cents: i64,
    pub paid_cents: i64,
    pub status: &'static str,
}

impl InvoiceRow {
    pub fn balance(&self) -> i64 {
        if self.status == "void" {
            0
        } else {
            self.amount_cents - self.paid_cents
        }
    }
}

pub fn list_invoices(conn: &Connection, supplier: Option<&str>, unpaid_only: bool, today: NaiveDate) -> Result<Vec<InvoiceRow>> {
    let mut st = conn.prepare(
        "SELECT i.id, s.name, i.invoice_no, i.issued_on, i.due_on, i.amount_cents, i.status,
                COALESCE((SELECT SUM(p.amount_cents) FROM supplier_payments p WHERE p.invoice_id = i.id), 0)
         FROM supplier_invoices i JOIN suppliers s ON s.id = i.supplier_id
         WHERE (?1 IS NULL OR s.name = ?1) ORDER BY i.due_on, i.id",
    )?;
    let today_s = today.to_string();
    let rows = st
        .query_map([supplier], |r| {
            let status: String = r.get(6)?;
            let amount: i64 = r.get(5)?;
            let due: String = r.get(4)?;
            let paid: i64 = r.get(7)?;
            Ok(InvoiceRow {
                id: r.get(0)?,
                supplier: r.get(1)?,
                invoice_no: r.get(2)?,
                issued_on: r.get(3)?,
                status: label(&status, amount, paid, &due, &today_s),
                due_on: due,
                amount_cents: amount,
                paid_cents: paid,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(if unpaid_only { rows.into_iter().filter(|r| !matches!(r.status, "paid" | "void")).collect() } else { rows })
}

#[derive(Default)]
pub struct AgingRow {
    pub supplier: String,
    /// Not yet due.
    pub current_cents: i64,
    pub days_1_30: i64,
    pub days_31_60: i64,
    pub days_61_plus: i64,
}

impl AgingRow {
    pub fn total(&self) -> i64 {
        self.current_cents + self.days_1_30 + self.days_31_60 + self.days_61_plus
    }
}

/// Outstanding balances per supplier, bucketed by how many days past due they are.
pub fn aging(conn: &Connection, today: NaiveDate) -> Result<Vec<AgingRow>> {
    let mut by: BTreeMap<String, AgingRow> = BTreeMap::new();
    for inv in list_invoices(conn, None, true, today)? {
        let due = NaiveDate::parse_from_str(&inv.due_on, "%Y-%m-%d")?;
        let late = (today - due).num_days();
        let row = by.entry(inv.supplier.clone()).or_insert_with(|| AgingRow { supplier: inv.supplier.clone(), ..Default::default() });
        let bal = inv.balance();
        match late {
            i64::MIN..=0 => row.current_cents += bal,
            1..=30 => row.days_1_30 += bal,
            31..=60 => row.days_31_60 += bal,
            _ => row.days_61_plus += bal,
        }
    }
    Ok(by.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db, orders};

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn setup() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        db::add_supplier(&c, "Acme", None).unwrap();
        db::add_supplier(&c, "Bolt", None).unwrap();
        c
    }

    fn add(c: &Connection, sup: &str, no: &str, amt: i64, due: &str) -> Result<Added> {
        add_invoice(c, None, sup, no, amt, d("2026-01-01"), d(due), None, None, d("2026-12-19"))
    }

    #[test]
    fn validation_and_uniqueness() {
        let c = setup();
        assert!(add(&c, "Acme", "INV-1", 10000, "2026-12-31").is_ok());
        assert!(add(&c, "Acme", "INV-1", 5000, "2026-12-31").is_err(), "duplicate number for the same supplier");
        assert!(add(&c, "Bolt", "INV-1", 5000, "2026-12-31").is_ok(), "same number, different supplier");
        assert!(add(&c, "Acme", " ", 5000, "2026-12-31").is_err());
        assert!(add(&c, "Acme", "X", 0, "2026-12-31").is_err());
        assert!(add(&c, "Acme", "X", 100, "2025-12-01").is_err(), "due before issued");
        assert!(add(&c, "Nobody", "X", 100, "2026-12-31").is_err());
    }

    #[test]
    fn payments_partial_full_and_overpay() {
        let mut c = setup();
        let today = d("2026-12-19");
        let id = add(&c, "Acme", "INV-1", 10000, "2026-12-31").unwrap().id;
        assert_eq!(get_invoice(&c, id, today).unwrap().status, "open");

        assert!(pay_invoice(&mut c, None, id, 0, "bank", None, today).is_err());
        assert!(pay_invoice(&mut c, None, id, 100, "bitcoin", None, today).is_err(), "unknown method");
        assert_eq!(pay_invoice(&mut c, None, id, 4000, "mobile", Some("QWE123"), today).unwrap(), 6000);
        let inv = get_invoice(&c, id, today).unwrap();
        assert_eq!((inv.status, inv.paid_cents), ("partial", 4000));
        assert_eq!(inv.payments[0].reference.as_deref(), Some("QWE123"));

        assert!(pay_invoice(&mut c, None, id, 6001, "bank", None, today).is_err(), "overpayment");
        assert_eq!(pay_invoice(&mut c, None, id, 6000, "bank", None, today).unwrap(), 0);
        assert_eq!(get_invoice(&c, id, today).unwrap().status, "paid");
        assert!(pay_invoice(&mut c, None, id, 1, "bank", None, today).is_err(), "already paid");
        assert!(void_invoice(&c, id).is_err(), "has payments");
    }

    #[test]
    fn void_rules_and_overdue_label() {
        let mut c = setup();
        let today = d("2026-12-19");
        let late = add(&c, "Acme", "LATE", 5000, "2026-12-01").unwrap().id;
        assert_eq!(get_invoice(&c, late, today).unwrap().status, "overdue");
        pay_invoice(&mut c, None, late, 1000, "cash", None, today).unwrap();
        assert_eq!(get_invoice(&c, late, today).unwrap().status, "overdue", "part-paid but still late");
        assert_eq!(get_invoice(&c, late, d("2026-11-30")).unwrap().status, "partial", "same invoice, earlier date");

        let oops = add(&c, "Acme", "OOPS", 999, "2026-12-31").unwrap().id;
        void_invoice(&c, oops).unwrap();
        assert!(void_invoice(&c, oops).is_err());
        assert!(pay_invoice(&mut c, None, oops, 1, "cash", None, today).is_err(), "void");
        assert_eq!(get_invoice(&c, oops, today).unwrap().status, "void");
        assert!(get_invoice(&c, 999, today).is_err());
    }

    #[test]
    fn linked_purchase_order_checks() {
        let mut c = setup();
        let today = d("2026-12-19");
        db::add_medicine(&c, "A", None, None, 500, 5, false, false).unwrap();
        let po = orders::create_po(&c, 1, None, "Acme", None, today).unwrap();
        orders::add_line(&c, po, "A", 10, Some(100)).unwrap(); // 10 x 1.00
        orders::send_po(&c, po, today).unwrap();
        let inv = |c: &Connection, sup: &str, no: &str, amt: i64, po: i64| {
            add_invoice(c, None, sup, no, amt, d("2026-12-01"), d("2026-12-31"), Some(po), None, today)
        };

        assert!(inv(&c, "Bolt", "B1", 100, po).is_err(), "PO belongs to Acme");
        assert!(inv(&c, "Acme", "Z", 1, 99).is_err(), "unknown PO");
        // Nothing received yet, so any invoice exceeds the received value and is flagged.
        assert!(inv(&c, "Acme", "A1", 1000, po).unwrap().warning.unwrap().contains("PO #"));

        let delivery = [orders::ReceiveLine { medicine: "A".into(), qty: 10, batch: "X".into(), expiry: d("2028-01-01") }];
        orders::receive_po(&mut c, 1, None, po, &delivery, today).unwrap();
        // Received 10.00. The first invoice (10.00) is now covered, a second one pushes the total over.
        assert!(inv(&c, "Acme", "A2", 1, po).unwrap().warning.is_some());

        // A fresh order whose single invoice equals the value received raises no warning.
        let po2 = orders::create_po(&c, 1, None, "Acme", None, today).unwrap();
        orders::add_line(&c, po2, "A", 5, Some(200)).unwrap();
        orders::send_po(&c, po2, today).unwrap();
        let delivery2 = [orders::ReceiveLine { medicine: "A".into(), qty: 5, batch: "Y".into(), expiry: d("2028-01-01") }];
        orders::receive_po(&mut c, 1, None, po2, &delivery2, today).unwrap();
        assert!(inv(&c, "Acme", "OK", 1000, po2).unwrap().warning.is_none());
    }

    #[test]
    fn aging_buckets_exclude_paid_and_void() {
        let mut c = setup();
        let today = d("2026-12-19");
        add(&c, "Acme", "CUR", 1000, "2026-12-19").unwrap(); // due today: not late yet
        add(&c, "Acme", "D9", 2000, "2026-12-10").unwrap(); // 9 days
        add(&c, "Acme", "D30", 400, "2026-11-19").unwrap(); // exactly 30 days
        add(&c, "Acme", "D48", 3000, "2026-11-01").unwrap(); // 48 days
        let d109 = add(&c, "Acme", "D109", 5000, "2026-09-01").unwrap().id;
        add(&c, "Bolt", "B", 700, "2026-12-30").unwrap();
        let paid = add(&c, "Bolt", "PAID", 9999, "2026-10-01").unwrap().id;
        let voided = add(&c, "Bolt", "VOID", 8888, "2026-10-01").unwrap().id;
        pay_invoice(&mut c, None, paid, 9999, "bank", None, today).unwrap();
        void_invoice(&c, voided).unwrap();
        pay_invoice(&mut c, None, d109, 1500, "bank", None, today).unwrap(); // part payment reduces the bucket

        let ag = aging(&c, today).unwrap();
        assert_eq!(ag.len(), 2);
        let acme = &ag[0];
        assert_eq!(acme.supplier, "Acme");
        assert_eq!((acme.current_cents, acme.days_1_30, acme.days_31_60, acme.days_61_plus), (1000, 2400, 3000, 3500));
        assert_eq!(acme.total(), 9900);
        let bolt = &ag[1];
        assert_eq!((bolt.current_cents, bolt.total()), (700, 700));

        assert_eq!(list_invoices(&c, Some("Bolt"), false, today).unwrap().len(), 3);
        assert_eq!(list_invoices(&c, Some("Bolt"), true, today).unwrap().len(), 1);
        assert_eq!(list_invoices(&c, None, true, today).unwrap().iter().map(|r| r.balance()).sum::<i64>(), 9900 + 700);
    }
}
