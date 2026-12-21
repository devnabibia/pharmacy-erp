//! Patient allergies and drug-interaction rules, checked when a sale is made.
//!
//! IMPORTANT: this module contains NO medical knowledge. It only compares what the pharmacy
//! has recorded (allergies per customer; interaction rules loaded by the pharmacy from a
//! source it trusts) against what is being dispensed. An empty rules table means no
//! interaction is ever flagged. It is an aid for a pharmacist, never a substitute for one.
//!
//! Matching is by plain text: a medicine "has" a substance if the substance equals its
//! generic name, brand name (strengths and dose forms stripped), a single word of those,
//! or its category. Class-level allergies (e.g. "penicillin") therefore work when the
//! medicine's category or generic name says so; otherwise record the specific substances.

use std::fmt;

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension};

use crate::staff::Staff;

pub const SEVERITIES: [&str; 4] = ["minor", "moderate", "major", "contraindicated"];
/// Look-back window for "recently dispensed to this customer".
pub const RECENT_DAYS: i64 = 30;

fn severity_rank(s: &str) -> usize {
    SEVERITIES.iter().position(|x| *x == s).unwrap_or(0)
}

// ---------- warnings ----------

#[derive(Debug, Clone)]
pub struct Warning {
    /// "allergy" or "interaction"
    pub kind: &'static str,
    /// For interactions: minor..contraindicated. For allergies: "allergy".
    pub severity: String,
    pub message: String,
}

/// Returned (inside an `anyhow::Error`) when a sale is stopped by safety warnings.
#[derive(Debug)]
pub struct SafetyBlock(pub Vec<Warning>);

impl fmt::Display for SafetyBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "sale stopped by safety warnings:")?;
        for w in &self.0 {
            writeln!(f, "  - {}", w.message)?;
        }
        write!(f, "A pharmacist must review these and can override with a recorded reason.")
    }
}

impl std::error::Error for SafetyBlock {}

pub fn summary(w: &[Warning]) -> String {
    w.iter().map(|x| x.message.as_str()).collect::<Vec<_>>().join("; ")
}

// ---------- matching ----------

const FORM_WORDS: [&str; 14] = [
    "tablet", "tablets", "capsule", "capsules", "syrup", "injection", "cream", "ointment", "drops", "suspension",
    "mg", "ml", "mcg", "iu",
];

fn clean_words(part: &str) -> Vec<String> {
    part.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
        .filter(|w| !w.is_empty() && !w.chars().any(|c| c.is_ascii_digit()) && !FORM_WORDS.contains(&w.as_str()))
        .collect()
}

/// All the strings a medicine can be matched by (lowercase).
pub fn phrases(name: &str, generic: Option<&str>, category: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for src in [Some(name), generic].into_iter().flatten() {
        for part in src.split(['+', ',', '/', ';', '&']) {
            let words = clean_words(part);
            if words.is_empty() {
                continue;
            }
            out.push(words.join(" "));
            out.extend(words.iter().filter(|w| w.len() >= 4).cloned());
        }
    }
    if let Some(c) = category {
        let c = c.trim().to_lowercase();
        if !c.is_empty() {
            out.push(c);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

struct Med {
    id: i64,
    name: String,
    phrases: Vec<String>,
}

fn load_med(conn: &Connection, name: &str) -> Result<Med> {
    let (id, canonical, generic, category): (i64, String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT id, name, generic_name, category FROM medicines WHERE name = ?1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .with_context(|| format!("unknown medicine '{name}'"))?;
    Ok(Med { id, phrases: phrases(&canonical, generic.as_deref(), category.as_deref()), name: canonical })
}

fn load_med_by_id(conn: &Connection, id: i64) -> Result<Med> {
    let (name, generic, category): (String, Option<String>, Option<String>) = conn.query_row(
        "SELECT name, generic_name, category FROM medicines WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(Med { id, phrases: phrases(&name, generic.as_deref(), category.as_deref()), name })
}

// ---------- allergies ----------

pub struct Allergy {
    pub substance: String,
    pub note: Option<String>,
    pub recorded_at: String,
}

pub fn add_allergy(
    conn: &Connection,
    staff: Option<&Staff>,
    customer: i64,
    substance: &str,
    note: Option<&str>,
    today: NaiveDate,
) -> Result<()> {
    let sub = norm(substance);
    if sub.is_empty() {
        bail!("substance is required");
    }
    conn.query_row("SELECT id FROM customers WHERE id = ?1", [customer], |r| r.get::<_, i64>(0))
        .optional()?
        .with_context(|| format!("no customer with id {customer}"))?;
    conn.execute(
        "INSERT INTO customer_allergies (customer_id, substance, note, recorded_at, recorded_by)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (customer_id, substance) DO UPDATE SET note = excluded.note",
        params![customer, sub, note, today.to_string(), staff.map(|s| s.id)],
    )?;
    Ok(())
}

pub fn remove_allergy(conn: &Connection, customer: i64, substance: &str) -> Result<()> {
    let n = conn.execute(
        "DELETE FROM customer_allergies WHERE customer_id = ?1 AND substance = ?2",
        params![customer, norm(substance)],
    )?;
    if n == 0 {
        bail!("no recorded allergy '{substance}' for customer #{customer}");
    }
    Ok(())
}

pub fn list_allergies(conn: &Connection, customer: i64) -> Result<Vec<Allergy>> {
    let mut st = conn.prepare(
        "SELECT substance, note, recorded_at FROM customer_allergies WHERE customer_id = ?1 ORDER BY substance",
    )?;
    let rows = st
        .query_map([customer], |r| Ok(Allergy { substance: r.get(0)?, note: r.get(1)?, recorded_at: r.get(2)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// True once any allergy or rule has been recorded, i.e. the pharmacy is using this feature.
pub fn in_use(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM customer_allergies) + (SELECT COUNT(*) FROM interaction_rules)",
        [],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

// ---------- interaction rules ----------

pub struct Rule {
    pub a: String,
    pub b: String,
    pub severity: String,
    pub note: Option<String>,
}

fn ordered(a: &str, b: &str) -> (String, String) {
    let (a, b) = (norm(a), norm(b));
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

pub fn add_rule(conn: &Connection, a: &str, b: &str, severity: &str, note: Option<&str>) -> Result<()> {
    let severity = severity.trim().to_lowercase();
    if !SEVERITIES.contains(&severity.as_str()) {
        bail!("severity must be one of: {}", SEVERITIES.join(", "));
    }
    let (a, b) = ordered(a, b);
    if a.is_empty() || b.is_empty() {
        bail!("both substances are required");
    }
    if a == b {
        bail!("a rule needs two different substances");
    }
    conn.execute(
        "INSERT INTO interaction_rules (substance_a, substance_b, severity, note) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (substance_a, substance_b) DO UPDATE SET severity = excluded.severity, note = excluded.note",
        params![a, b, severity, note],
    )?;
    Ok(())
}

pub fn remove_rule(conn: &Connection, a: &str, b: &str) -> Result<()> {
    let (a, b) = ordered(a, b);
    if conn.execute("DELETE FROM interaction_rules WHERE substance_a = ?1 AND substance_b = ?2", params![a, b])? == 0 {
        bail!("no such rule");
    }
    Ok(())
}

pub fn list_rules(conn: &Connection) -> Result<Vec<Rule>> {
    let mut st = conn.prepare("SELECT substance_a, substance_b, severity, note FROM interaction_rules ORDER BY substance_a, substance_b")?;
    let rows = st
        .query_map([], |r| Ok(Rule { a: r.get(0)?, b: r.get(1)?, severity: r.get(2)?, note: r.get(3)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Minimal RFC 4180 CSV reader (quotes, doubled quotes, CRLF, BOM).
pub fn parse_csv(text: &str) -> Result<Vec<Vec<String>>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let (mut in_q, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (in_q, c) {
            (true, '"') => {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_q = false;
                }
            }
            (true, _) => field.push(c),
            (false, '"') if field.is_empty() => in_q = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, _) => field.push(c),
        }
    }
    if in_q {
        bail!("unterminated quote in CSV");
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| !(r.len() == 1 && r[0].trim().is_empty()));
    Ok(rows)
}

/// Load rules from CSV with the header `substance_a,substance_b,severity,note`. All or nothing:
/// one bad row rejects the whole file and says which line.
pub fn import_rules(conn: &mut Connection, csv: &str) -> Result<usize> {
    let rows = parse_csv(csv)?;
    let header: Vec<String> = rows.first().map(|h| h.iter().map(|x| x.trim().to_lowercase()).collect()).unwrap_or_default();
    if header.len() < 3 || header[0] != "substance_a" || header[1] != "substance_b" || header[2] != "severity" {
        bail!("first line must be the header: substance_a,substance_b,severity,note");
    }
    let tx = conn.transaction()?;
    let mut n = 0;
    for (i, r) in rows.iter().enumerate().skip(1) {
        if r.len() < 3 {
            bail!("line {}: expected at least substance_a, substance_b, severity", i + 1);
        }
        let note = r.get(3).map(|s| s.trim()).filter(|s| !s.is_empty());
        add_rule(&tx, &r[0], &r[1], &r[2], note).with_context(|| format!("line {}", i + 1))?;
        n += 1;
    }
    tx.commit()?;
    Ok(n)
}

// ---------- the check ----------

fn rule_hits<'a>(rules: &'a [Rule], x: &Med, y: &Med) -> Vec<&'a Rule> {
    rules
        .iter()
        .filter(|r| {
            (x.phrases.contains(&r.a) && y.phrases.contains(&r.b)) || (x.phrases.contains(&r.b) && y.phrases.contains(&r.a))
        })
        .collect()
}

/// Check a basket of medicine names (for an optional customer) and return every warning, most
/// serious first. Looks at: the customer's recorded allergies; interactions between the items
/// in the basket; interactions with medicines dispensed to the same customer in the last
/// `RECENT_DAYS` days (a rough stand-in for their current medication).
pub fn check_basket(conn: &Connection, customer: Option<i64>, items: &[String], today: NaiveDate) -> Result<Vec<Warning>> {
    let meds = items.iter().map(|n| load_med(conn, n)).collect::<Result<Vec<_>>>()?;
    let mut out: Vec<Warning> = Vec::new();

    if let Some(cid) = customer {
        let cname: String = conn
            .query_row("SELECT name FROM customers WHERE id = ?1", [cid], |r| r.get(0))
            .optional()?
            .with_context(|| format!("no customer with id {cid}"))?;
        for a in list_allergies(conn, cid)? {
            for m in &meds {
                if m.phrases.contains(&a.substance) {
                    out.push(Warning {
                        kind: "allergy",
                        severity: "allergy".into(),
                        message: format!(
                            "ALLERGY: {cname} has a recorded allergy to '{}'{}; '{}' matches it",
                            a.substance,
                            a.note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default(),
                            m.name
                        ),
                    });
                }
            }
        }
    }

    let rules = list_rules(conn)?;
    if !rules.is_empty() {
        for (i, x) in meds.iter().enumerate() {
            for y in meds.iter().skip(i + 1) {
                if x.id == y.id {
                    continue;
                }
                for r in rule_hits(&rules, x, y) {
                    out.push(interaction(r, &format!("'{}' and '{}' are in this sale", x.name, y.name)));
                }
            }
        }
        if let Some(cid) = customer {
            let since = (today - chrono::Duration::days(RECENT_DAYS)).to_string();
            let mut st = conn.prepare(
                "SELECT si.medicine_id, MAX(s.sold_at)
                 FROM sale_items si JOIN sales s ON s.id = si.sale_id
                 WHERE s.customer_id = ?1 AND s.sold_at > ?2 AND s.sold_at <= ?3
                 GROUP BY si.medicine_id
                 HAVING SUM(si.quantity) - COALESCE(SUM((SELECT SUM(ri.quantity) FROM return_items ri
                                                         WHERE ri.sale_item_id = si.id)), 0) > 0",
            )?;
            let recent: Vec<(i64, String)> = st
                .query_map(params![cid, since, today.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (mid, when) in recent {
                let past = load_med_by_id(conn, mid)?;
                for x in &meds {
                    if x.id == past.id {
                        continue; // refilling the same medicine is not an interaction
                    }
                    for r in rule_hits(&rules, x, &past) {
                        out.push(interaction(r, &format!("'{}' was dispensed to this customer on {when}; now '{}'", past.name, x.name)));
                    }
                }
            }
        }
    }

    out.sort_by_key(|w| std::cmp::Reverse(if w.kind == "allergy" { 99 } else { severity_rank(&w.severity) }));
    out.dedup_by(|a, b| a.message == b.message);
    Ok(out)
}

fn interaction(r: &Rule, context: &str) -> Warning {
    Warning {
        kind: "interaction",
        severity: r.severity.clone(),
        message: format!(
            "INTERACTION [{}]: {} + {}{} ({context})",
            r.severity.to_uppercase(),
            r.a,
            r.b,
            r.note.as_ref().map(|n| format!(": {n}")).unwrap_or_default()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::staff::{self, Role};

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Medicines are made up for testing only; the rules below are test fixtures, not medical advice.
    fn setup() -> (Connection, i64) {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        db::add_medicine(&c, "Alpha 500mg Tablets", Some("Alphacillin"), Some("Penicillin"), 100, 1, false, false).unwrap();
        db::add_medicine(&c, "Beta 10mg", Some("Betazole + Gammate"), Some("Antifungal"), 100, 1, false, false).unwrap();
        db::add_medicine(&c, "Delta", Some("Deltaprin"), Some("Analgesic"), 100, 1, false, false).unwrap();
        db::add_medicine(&c, "Epsilon", None, None, 100, 1, false, false).unwrap();
        let cust = db::add_customer(&c, "Pat Patient", None).unwrap();
        for m in ["Alpha 500mg Tablets", "Beta 10mg", "Delta", "Epsilon"] {
            db::receive_stock(&c, 1, None, m, "B1", d("2028-01-01"), 100, 10, None, d("2026-12-01")).unwrap();
        }
        (c, cust)
    }

    #[test]
    fn phrase_extraction() {
        let p = phrases("Alpha 500mg Tablets", Some("Alphacillin"), Some("Penicillin"));
        for want in ["alpha", "alphacillin", "penicillin"] {
            assert!(p.contains(&want.to_string()), "{p:?}");
        }
        assert!(!p.iter().any(|x| x.contains("500") || x.contains("tablets")), "{p:?}");
        let p = phrases("Beta 10mg", Some("Betazole + Gammate"), None);
        assert!(p.contains(&"betazole".to_string()) && p.contains(&"gammate".to_string()), "{p:?}");
        let p = phrases("Amoxicillin clavulanic acid", Some("Amoxicillin / Clavulanic acid"), None);
        assert!(p.contains(&"clavulanic acid".to_string()) && p.contains(&"amoxicillin".to_string()));
    }

    #[test]
    fn allergy_blocks_and_only_a_pharmacist_can_override() {
        let (mut c, cust) = setup();
        let today = d("2026-12-19");
        add_allergy(&c, None, cust, " Penicillin ", Some("rash"), today).unwrap();
        add_allergy(&c, None, cust, "penicillin", Some("anaphylaxis"), today).unwrap(); // updates, not duplicates
        assert_eq!(list_allergies(&c, cust).unwrap().len(), 1);
        assert!(add_allergy(&c, None, 99, "x", None, today).is_err());

        let items = [("Alpha 500mg Tablets".to_string(), 1)];
        let err = db::create_sale(&mut c, 1, None, Some(cust), &items, None, today).unwrap_err();
        let block = err.downcast_ref::<SafetyBlock>().expect("typed error for the UI");
        assert_eq!(block.0.len(), 1);
        assert!(block.0[0].message.contains("anaphylaxis"), "{}", block.0[0].message);
        assert_eq!(db::list_sales(&c, None, None).unwrap().len(), 0, "nothing was sold");
        assert_eq!(db::list_batches(&c, None, Some("Alpha")).unwrap()[0].quantity, 100);

        staff::add_staff(&c, "amy", "Amy", Role::Assistant, "123456", None).unwrap();
        staff::add_staff(&c, "phil", "Phil", Role::Pharmacist, "123456", None).unwrap();
        let amy = staff::authenticate(&c, "amy", "123456", 0).unwrap();
        let phil = staff::authenticate(&c, "phil", "123456", 0).unwrap();
        let ov = |c: &mut Connection, who: &Staff, reason: Option<&str>| {
            db::create_sale_checked(c, 1, Some(who), Some(cust), &items, None, reason, today)
        };
        assert!(ov(&mut c, &amy, Some("customer insists")).is_err(), "assistants cannot override");
        assert!(ov(&mut c, &phil, Some("   ")).is_err(), "a reason is required");
        let r = ov(&mut c, &phil, Some("prescriber confirmed, tolerated before")).unwrap();
        assert!(r.safety_override.as_deref().unwrap().contains("prescriber confirmed"));
        let again = db::get_receipt(&c, r.sale_id).unwrap();
        assert!(again.safety_override.unwrap().contains("ALLERGY"), "stored with the sale");

        // Other customers, and walk-in sales, are not affected by this allergy.
        let other = db::add_customer(&c, "Other", None).unwrap();
        assert!(db::create_sale(&mut c, 1, None, Some(other), &items, None, today).is_ok());
        assert!(db::create_sale(&mut c, 1, None, None, &items, None, today).is_ok());

        remove_allergy(&c, cust, "PENICILLIN").unwrap();
        assert!(remove_allergy(&c, cust, "penicillin").is_err());
        assert!(db::create_sale(&mut c, 1, None, Some(cust), &items, None, today).is_ok());
    }

    #[test]
    fn override_is_not_recorded_when_there_are_no_warnings() {
        let (mut c, cust) = setup();
        let r = db::create_sale_checked(&mut c, 1, None, Some(cust), &[("Delta".into(), 1)], None, Some("just in case"), d("2026-12-19"))
            .unwrap();
        assert!(r.safety_override.is_none());
    }

    #[test]
    fn interactions_in_basket_and_with_recent_purchases() {
        let (mut c, cust) = setup();
        let today = d("2026-12-19");
        assert!(check_basket(&c, Some(cust), &names(&["Beta 10mg", "Delta"]), today).unwrap().is_empty(), "no rules, no flags");

        add_rule(&c, "Gammate", "Deltaprin", "Major", Some("test rule")).unwrap(); // order and case do not matter
        add_rule(&c, "alpha", "epsilon", "minor", None).unwrap();
        assert!(add_rule(&c, "a", "a", "minor", None).is_err());
        assert!(add_rule(&c, "a", "b", "severe", None).is_err());
        assert_eq!(list_rules(&c).unwrap().len(), 2);

        let w = check_basket(&c, Some(cust), &names(&["Delta", "Beta 10mg", "Epsilon"]), today).unwrap();
        assert_eq!(w.len(), 1);
        assert!(w[0].message.contains("MAJOR") && w[0].message.contains("test rule"), "{}", w[0].message);

        // Same pair across time: Beta sold on 12-10, Delta now.
        db::create_sale(&mut c, 1, None, Some(cust), &[("Beta 10mg".into(), 1)], None, d("2026-12-10")).unwrap();
        let w = check_basket(&c, Some(cust), &names(&["Delta"]), today).unwrap();
        assert_eq!(w.len(), 1);
        assert!(w[0].message.contains("2026-12-10"), "{}", w[0].message);
        // A walk-in has no history; another customer neither.
        assert!(check_basket(&c, None, &names(&["Delta"]), today).unwrap().is_empty());
        // Outside the 30-day window it no longer counts.
        assert!(check_basket(&c, Some(cust), &names(&["Delta"]), d("2027-02-01")).unwrap().is_empty());
        // Re-dispensing the same medicine is not an interaction with itself.
        assert!(check_basket(&c, Some(cust), &names(&["Beta 10mg"]), today).unwrap().is_empty());
        // A fully returned purchase no longer counts.
        let sale = db::get_receipt(&c, 1).unwrap().sale_id;
        db::return_items(&mut c, 1, None, sale, &[("Beta 10mg".into(), 1)], "unused", false, today).unwrap();
        assert!(check_basket(&c, Some(cust), &names(&["Delta"]), today).unwrap().is_empty());
    }

    #[test]
    fn warnings_are_sorted_most_serious_first_and_allergies_lead() {
        let (c, cust) = setup();
        let today = d("2026-12-19");
        add_rule(&c, "alpha", "epsilon", "minor", None).unwrap();
        add_rule(&c, "alpha", "delta", "contraindicated", None).unwrap();
        add_allergy(&c, None, cust, "epsilon", None, today).unwrap();
        let w = check_basket(&c, Some(cust), &names(&["Alpha 500mg Tablets", "Delta", "Epsilon"]), today).unwrap();
        let kinds: Vec<_> = w.iter().map(|x| x.severity.as_str()).collect();
        assert_eq!(kinds, vec!["allergy", "contraindicated", "minor"]);
        assert!(check_basket(&c, None, &names(&["Nope"]), today).is_err());
    }

    #[test]
    fn csv_import_is_all_or_nothing() {
        let (mut c, _) = setup();
        let good = "\u{feff}substance_a,substance_b,severity,note\r\nalpha,beta,major,\"takes, with a comma\"\r\ndelta,epsilon,Moderate,\"says \"\"careful\"\"\"\r\n\r\n";
        assert_eq!(import_rules(&mut c, good).unwrap(), 2);
        let rules = list_rules(&c).unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].note.as_deref(), Some("takes, with a comma"));
        assert_eq!(rules[1].note.as_deref(), Some("says \"careful\""));
        assert_eq!(rules[1].severity, "moderate");

        // Re-import updates in place rather than duplicating.
        assert_eq!(import_rules(&mut c, "substance_a,substance_b,severity,note\nbeta,alpha,minor,\n").unwrap(), 1);
        assert_eq!(list_rules(&c).unwrap().len(), 2);

        let bad = "substance_a,substance_b,severity,note\nx,y,minor,ok\nx,z,catastrophic,bad severity\n";
        let e = import_rules(&mut c, bad).unwrap_err();
        assert!(format!("{e:#}").contains("line 3"), "{e:#}");
        assert_eq!(list_rules(&c).unwrap().len(), 2, "the good row on line 2 was rolled back too");
        assert!(import_rules(&mut c, "a,b,c\n1,2,3\n").is_err(), "wrong header");
        assert!(import_rules(&mut c, "").is_err());
        assert!(parse_csv("a,\"b").is_err());
        assert!(in_use(&c).unwrap());
    }
}
