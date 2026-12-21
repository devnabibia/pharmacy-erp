//! Central registry for independent pharmacy tenants.
//!
//! The registry contains tenant metadata only. Operational pharmacy data stays in
//! a separate SQLite database per tenant; never put patient or stock data here.
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Component, Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pharmacy {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub database_file: String,
    pub status: String,
    pub plan: String,
}

pub fn init(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS pharmacies (
            id INTEGER PRIMARY KEY,
            slug TEXT NOT NULL UNIQUE COLLATE NOCASE,
            name TEXT NOT NULL,
            database_file TEXT NOT NULL UNIQUE,
            status TEXT NOT NULL DEFAULT 'active'
              CHECK (status IN ('active', 'suspended', 'cancelled')),
            plan TEXT NOT NULL DEFAULT 'trial'
              CHECK (plan IN ('trial', 'starter', 'business', 'enterprise')),
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
         );
         CREATE INDEX IF NOT EXISTS idx_pharmacies_status ON pharmacies(status);"
    ).context("could not initialise pharmacy registry")?;
    Ok(())
}

/// Slugs are public tenant identifiers, not filesystem paths.
pub fn validate_slug(slug: &str) -> Result<()> {
    let valid = (3..=40).contains(&slug.len())
        && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--");
    if !valid {
        bail!("pharmacy URL must be 3-40 lowercase letters, numbers or single hyphens");
    }
    Ok(())
}

pub fn database_file(slug: &str) -> Result<String> {
    validate_slug(slug)?;
    let file = format!("{slug}.sqlite3");
    let path = Path::new(&file);
    if path.components().any(|part| !matches!(part, Component::Normal(_))) {
        bail!("invalid pharmacy database path");
    }
    Ok(file)
}

/// Create registry metadata only. The caller must initialise the returned tenant
/// database and create its first administrator before marking onboarding complete.
pub fn register(conn: &Connection, slug: &str, name: &str) -> Result<Pharmacy> {
    validate_slug(slug)?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        bail!("pharmacy name must be between 1 and 120 characters");
    }
    let file = database_file(slug)?;
    conn.execute(
        "INSERT INTO pharmacies (slug, name, database_file) VALUES (?1, ?2, ?3)",
        params![slug, name, file],
    ).with_context(|| format!("could not register pharmacy '{slug}'"))?;
    get_by_slug(conn, slug)?.context("newly registered pharmacy was not found")
}

pub fn get_by_slug(conn: &Connection, slug: &str) -> Result<Option<Pharmacy>> {
    Ok(conn.query_row(
        "SELECT id, slug, name, database_file, status, plan FROM pharmacies WHERE slug = ?1 COLLATE NOCASE",
        [slug],
        |r| Ok(Pharmacy {
            id: r.get(0)?, slug: r.get(1)?, name: r.get(2)?,
            database_file: r.get(3)?, status: r.get(4)?, plan: r.get(5)?,
        }),
    ).optional()?)
}

pub fn set_status(conn: &Connection, id: i64, status: &str) -> Result<()> {
    if !matches!(status, "active" | "suspended" | "cancelled") {
        bail!("invalid pharmacy status");
    }
    let changed = conn.execute(
        "UPDATE pharmacies SET status = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
        params![status, id],
    )?;
    if changed != 1 { bail!("pharmacy not found"); }
    Ok(())
}

pub fn list(conn: &Connection) -> Result<Vec<Pharmacy>> {
    let mut stmt = conn.prepare(
        "SELECT id, slug, name, database_file, status, plan FROM pharmacies ORDER BY name COLLATE NOCASE"
    )?;
    let rows = stmt.query_map([], |r| Ok(Pharmacy {
        id: r.get(0)?, slug: r.get(1)?, name: r.get(2)?,
        database_file: r.get(3)?, status: r.get(4)?, plan: r.get(5)?,
    }))?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_and_unsafe_slugs() {
        for bad in ["../other", "a", "-clinic", "clinic-", "two--words", "UpperCase", "a_b"] {
            assert!(validate_slug(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn registration_creates_separate_database_filename_and_status_can_be_changed() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        let first = register(&conn, "nabibia-pharmacy", "Nabibia Pharmacy").unwrap();
        let second = register(&conn, "town-chemist", "Town Chemist").unwrap();
        assert_eq!(first.database_file, "nabibia-pharmacy.sqlite3");
        assert_ne!(first.database_file, second.database_file);
        set_status(&conn, first.id, "suspended").unwrap();
        assert_eq!(get_by_slug(&conn, "nabibia-pharmacy").unwrap().unwrap().status, "suspended");
        assert_eq!(list(&conn).unwrap().len(), 2);
    }

    #[test]
    fn duplicate_slug_is_rejected() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        register(&conn, "nabibia-pharmacy", "Nabibia Pharmacy").unwrap();
        assert!(register(&conn, "nabibia-pharmacy", "Another Pharmacy").is_err());
    }
}
