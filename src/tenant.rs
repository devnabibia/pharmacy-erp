//! Central registry for independent pharmacy tenants.
//!
//! The registry contains tenant metadata only. Operational pharmacy data stays in
//! a separate SQLite database per tenant; never put patient or stock data here.
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::fs;
use crate::{branches, db, staff::{self, Role}};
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

/// Provision an isolated tenant database and its first administrator.
/// Registry metadata is committed only after the tenant database has been initialised.
pub fn provision(
    registry: &Connection,
    root: &Path,
    slug: &str,
    name: &str,
    admin_username: &str,
    admin_name: &str,
    admin_pin: &str,
) -> Result<Pharmacy> {
    validate_slug(slug)?;
    if get_by_slug(registry, slug)?.is_some() {
        bail!("pharmacy URL '{slug}' is already registered");
    }
    fs::create_dir_all(root).with_context(|| format!("cannot create tenant directory {}", root.display()))?;
    let root = root.canonicalize().context("cannot resolve tenant directory")?;
    let filename = database_file(slug)?;
    let path = root.join(&filename);
    if path.exists() {
        bail!("tenant database already exists at {}; refusing to overwrite it", path.display());
    }

    let setup = (|| -> Result<Pharmacy> {
        let tenant_db = db::open(path.to_str().context("tenant database path is not valid UTF-8")?)?;
        let main_branch = branches::by_code(&tenant_db, "MAIN")?;
        staff::add_staff(&tenant_db, admin_username, admin_name, Role::Admin, admin_pin, Some(main_branch.id))?;
        let pharmacy = register(registry, slug, name)?;
        Ok(pharmacy)
    })();

    if setup.is_err() {
        let _ = fs::remove_file(&path);
    }
    setup
}

/// Resolve an active tenant database path beneath the configured tenant directory.
/// Suspended/cancelled tenants are denied before their database is opened.
pub fn active_database_path(registry: &Connection, root: &Path, slug: &str) -> Result<std::path::PathBuf> {
    validate_slug(slug)?;
    let tenant = get_by_slug(registry, slug)?.context("pharmacy account not found")?;
    if tenant.status != "active" {
        bail!("this pharmacy account is {}; contact Nabibia Systems", tenant.status);
    }
    let root = root.canonicalize().context("tenant directory does not exist")?;
    let path = root.join(database_file(slug)?);
    if !path.exists() {
        bail!("pharmacy database is missing; contact support");
    }
    let resolved = path.canonicalize().context("cannot resolve pharmacy database")?;
    if !resolved.starts_with(&root) {
        bail!("pharmacy database path is outside the tenant directory");
    }
    Ok(resolved)
}

/// Open an active pharmacy database using the central registry.
pub fn open_active_database(registry_path: &Path, root: &Path, slug: &str) -> Result<Connection> {
    let registry = Connection::open(registry_path)
        .with_context(|| format!("cannot open pharmacy registry {}", registry_path.display()))?;
    let path = active_database_path(&registry, root, slug)?;
    db::open(path.to_str().context("tenant database path is not valid UTF-8")?)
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

/// Update the subscription plan recorded for a pharmacy.
pub fn set_plan(conn: &Connection, id: i64, plan: &str) -> Result<()> {
    if !matches!(plan, "trial" | "starter" | "business" | "enterprise") {
        bail!("invalid pharmacy plan");
    }
    let changed = conn.execute(
        "UPDATE pharmacies SET plan = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
        params![plan, id],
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

/// Back up the registry and every tenant (including suspended/cancelled tenants) into a new,
/// private directory. The output directory must be outside both the tenant root and registry.
pub fn backup_all(registry: &Connection, registry_path: &Path, root: &Path, destination: &Path) -> Result<Vec<(String, crate::export::BackupInfo)>> {
    use std::fs::OpenOptions;
    let root = root.canonicalize().context("tenant directory does not exist")?;
    let registry_path = registry_path.canonicalize().context("cannot resolve registry database")?;
    fs::create_dir(destination).with_context(|| format!("backup directory {} must not already exist", destination.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = fs::set_permissions(destination, fs::Permissions::from_mode(0o700)) {
            let _ = fs::remove_dir(destination);
            return Err(error).context("cannot restrict backup directory permissions");
        }
    }
    let dest = destination.canonicalize().context("cannot resolve backup directory")?;
    if dest.starts_with(&root) || root.starts_with(&dest) || dest == registry_path.parent().unwrap_or(Path::new("/")) {
        let _ = fs::remove_dir(&dest);
        bail!("backup directory must be separate from the tenant directory and registry location");
    }

    let result = (|| -> Result<Vec<(String, crate::export::BackupInfo)>> {
        let registry_copy = dest.join("registry.sqlite3");
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        drop(opts.open(&registry_copy).context("cannot create registry backup file")?);
        let registry_copy_str = registry_copy.to_str().context("backup path must be valid UTF-8")?;
        registry.execute("VACUUM INTO ?1", [registry_copy_str]).context("could not back up registry")?;
        let registry_check = Connection::open(&registry_copy)?;
        let registry_integrity: String = registry_check.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if registry_integrity != "ok" { bail!("registry backup failed integrity check: {registry_integrity}"); }
        crate::export::verify_foreign_keys(&registry_check, "registry backup")?;
        drop(registry_check);

        let mut results = Vec::new();
        for pharmacy in list(registry)? {
            validate_slug(&pharmacy.slug)?;
            let expected_file = database_file(&pharmacy.slug)?;
            if pharmacy.database_file != expected_file {
                bail!("registry database filename for {} does not match its validated slug", pharmacy.slug);
            }
            let source = root.join(&expected_file);
            let resolved = source.canonicalize().with_context(|| format!("tenant database missing for {}", pharmacy.slug))?;
            if !resolved.starts_with(&root) {
                bail!("tenant database for {} resolves outside the tenant directory", pharmacy.slug);
            }
            let source_conn = Connection::open(&resolved).with_context(|| format!("cannot open tenant database for {}", pharmacy.slug))?;
            let output = dest.join(format!("{}.sqlite3", pharmacy.slug));
            let info = crate::export::backup(&source_conn, &output)
                .with_context(|| format!("backup failed for pharmacy {}", pharmacy.slug))?;
            results.push((pharmacy.slug, info));
        }
        Ok(results)
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&dest);
    }
    result
}

/// Restore a previously verified backup set into new, non-existing destinations.
/// Never merges into or overwrites an existing registry or tenant directory.
pub fn restore_all(backup_dir: &Path, registry_destination: &Path, tenant_root_destination: &Path) -> Result<usize> {
    use std::fs::OpenOptions;
    let backup = backup_dir.canonicalize().context("backup directory does not exist")?;
    let source_registry = backup.join("registry.sqlite3").canonicalize().context("backup set has no registry.sqlite3")?;
    if !source_registry.starts_with(&backup) { bail!("registry backup resolves outside the backup directory"); }
    let source_registry_conn = Connection::open(&source_registry)?;
    let integrity: String = source_registry_conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" { bail!("registry backup failed integrity check: {integrity}"); }
    crate::export::verify_foreign_keys(&source_registry_conn, "source registry backup")?;
    let pharmacies = list(&source_registry_conn)?;

    let registry_parent = registry_destination.parent().unwrap_or(Path::new("."));
    let tenant_parent = tenant_root_destination.parent().unwrap_or(Path::new("."));
    let registry_parent = registry_parent.canonicalize().context("registry destination parent must exist")?;
    let tenant_parent = tenant_parent.canonicalize().context("tenant destination parent must exist")?;
    let registry_dest = registry_parent.join(registry_destination.file_name().context("registry destination filename is required")?);
    let tenant_dest = tenant_parent.join(tenant_root_destination.file_name().context("tenant directory name is required")?);
    if registry_dest.exists() || tenant_dest.exists() { bail!("restore destinations must not already exist; refusing to overwrite data"); }
    if registry_dest.starts_with(&tenant_dest) || tenant_dest.starts_with(&registry_dest) {
        bail!("registry file and tenant directory destinations must be separate");
    }
    if registry_dest.starts_with(&backup) || tenant_dest.starts_with(&backup) || backup.starts_with(&tenant_dest) {
        bail!("restore destinations and backup source must be separate");
    }

    // Validate every source file before creating either destination.
    let mut sources = Vec::new();
    for pharmacy in &pharmacies {
        validate_slug(&pharmacy.slug)?;
        let expected = database_file(&pharmacy.slug)?;
        if pharmacy.database_file != expected { bail!("invalid database filename in backup registry for {}", pharmacy.slug); }
        let source = backup.join(&expected).canonicalize()
            .with_context(|| format!("backup database missing for {}", pharmacy.slug))?;
        if !source.starts_with(&backup) { bail!("backup database for {} resolves outside backup directory", pharmacy.slug); }
        let conn = Connection::open(&source)?;
        let check: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if check != "ok" { bail!("backup database for {} failed integrity check: {check}", pharmacy.slug); }
        let (_, broken) = staff::verify_audit(&conn)?;
        if broken.is_some() { bail!("backup database for {} has a broken audit chain", pharmacy.slug); }
        sources.push((pharmacy.slug.clone(), source));
    }

    let result = (|| -> Result<usize> {
        fs::create_dir(&tenant_dest).context("cannot create restore tenant directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tenant_dest, fs::Permissions::from_mode(0o700))
                .context("cannot restrict restored tenant directory permissions")?;
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        drop(opts.open(&registry_dest).context("cannot create restored registry file")?);
        fs::copy(&source_registry, &registry_dest).context("cannot copy registry backup")?;

        for (slug, source) in &sources {
            let destination = tenant_dest.join(database_file(slug)?);
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            drop(opts.open(&destination).with_context(|| format!("cannot create restored database for {slug}"))?);
            fs::copy(source, &destination).with_context(|| format!("cannot restore pharmacy database for {slug}"))?;
        }

        let restored_registry = Connection::open(&registry_dest)?;
        let restored_integrity: String = restored_registry.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if restored_integrity != "ok" { bail!("restored registry failed integrity check: {restored_integrity}"); }
        crate::export::verify_foreign_keys(&restored_registry, "restored registry")?;
        for pharmacy in list(&restored_registry)? {
            let path = tenant_dest.join(database_file(&pharmacy.slug)?);
            let conn = Connection::open(path)?;
            let check: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            if check != "ok" { bail!("restored database for {} failed integrity check: {check}", pharmacy.slug); }
            crate::export::verify_foreign_keys(&conn, &format!("restored database for {}", pharmacy.slug))?;
            let (_, broken) = staff::verify_audit(&conn)?;
            if broken.is_some() { bail!("restored database for {} has a broken audit chain", pharmacy.slug); }
        }
        Ok(sources.len())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&registry_dest);
        let _ = fs::remove_dir_all(&tenant_dest);
    }
    result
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
        set_plan(&conn, second.id, "business").unwrap();
        assert_eq!(get_by_slug(&conn, "town-chemist").unwrap().unwrap().plan, "business");
        assert!(set_plan(&conn, second.id, "unlimited").is_err());
        assert_eq!(list(&conn).unwrap().len(), 2);
    }

    #[test]
    fn duplicate_slug_is_rejected() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        register(&conn, "nabibia-pharmacy", "Nabibia Pharmacy").unwrap();
        assert!(register(&conn, "nabibia-pharmacy", "Another Pharmacy").is_err());
    }

    #[test]
    fn backup_all_copies_registry_and_every_tenant_and_verifies_audit() {
        let base = std::env::temp_dir().join(format!("pharmacy-backup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let root = base.join("tenants");
        fs::create_dir_all(&root).unwrap();
        let registry_path = base.join("registry.sqlite3");
        let registry = Connection::open(&registry_path).unwrap();
        init(&registry).unwrap();
        provision(&registry, &root, "green-pharmacy", "Green Pharmacy", "owner", "Owner", "unique-pin-1").unwrap();
        let dest = base.join("backup-set");
        let result = backup_all(&registry, &registry_path, &root, &dest).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].0, "green-pharmacy");
        assert!(result[0].1.audit_intact);
        assert!(dest.join("registry.sqlite3").is_file());
        assert!(dest.join("green-pharmacy.sqlite3").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(dest.join("registry.sqlite3")).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(dest.join("green-pharmacy.sqlite3")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(backup_all(&registry, &registry_path, &root, &dest).is_err(), "must not overwrite existing backups");
        drop(registry);
        let restored_registry_path = base.join("restored-registry.sqlite3");
        let restored_root = base.join("restored-tenants");
        assert_eq!(restore_all(&dest, &restored_registry_path, &restored_root).unwrap(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&restored_root).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(&restored_registry_path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(restored_root.join("green-pharmacy.sqlite3")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let restored_registry = Connection::open(&restored_registry_path).unwrap();
        let restored_path = active_database_path(&restored_registry, &restored_root, "green-pharmacy").unwrap();
        let restored_db = Connection::open(restored_path).unwrap();
        assert!(staff::authenticate(&restored_db, "owner", "unique-pin-1", 10_000).is_ok());
        drop(restored_db);
        drop(restored_registry);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn provisioning_creates_a_separate_database_with_its_own_admin() {
        let dir = std::env::temp_dir().join(format!("pharmacy-tenant-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let registry = Connection::open_in_memory().unwrap();
        init(&registry).unwrap();
        let p = provision(&registry, &dir, "first-pharmacy", "First Pharmacy", "owner1", "Owner One", "123456").unwrap();
        let path = active_database_path(&registry, &dir, &p.slug).unwrap();
        let tenant_db = db::open(path.to_str().unwrap()).unwrap();
        assert_eq!(staff::count(&tenant_db).unwrap(), 1);
        assert!(staff::authenticate(&tenant_db, "owner1", "123456", 1).is_ok());
        assert!(get_by_slug(&registry, "second-pharmacy").unwrap().is_none());
        drop(tenant_db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_a_tenant_database_keeps_pharmacy_data_separate() {
        let dir = std::env::temp_dir().join(format!("pharmacy-tenant-isolation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let registry_path = dir.join("registry.sqlite3");
        let tenants = dir.join("tenants");
        let registry = Connection::open(&registry_path).unwrap();
        init(&registry).unwrap();
        provision(&registry, &tenants, "alpha-pharmacy", "Alpha Pharmacy", "alpha", "Alpha Owner", "123456").unwrap();
        provision(&registry, &tenants, "beta-pharmacy", "Beta Pharmacy", "beta", "Beta Owner", "654321").unwrap();
        drop(registry);

        let alpha = open_active_database(&registry_path, &tenants, "alpha-pharmacy").unwrap();
        let beta = open_active_database(&registry_path, &tenants, "beta-pharmacy").unwrap();
        assert!(staff::authenticate(&alpha, "beta", "654321", 1).is_err());
        assert!(staff::authenticate(&beta, "alpha", "123456", 1).is_err());
        drop(alpha);
        drop(beta);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pharmacy_inventory_is_isolated_between_tenant_databases() {
        let dir = std::env::temp_dir().join(format!("pharmacy-tenant-inventory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let registry_path = dir.join("registry.sqlite3");
        let tenants = dir.join("tenants");
        let registry = Connection::open(&registry_path).unwrap();
        init(&registry).unwrap();
        provision(&registry, &tenants, "alpha-store", "Alpha Store", "alpha", "Alpha Owner", "123456").unwrap();
        provision(&registry, &tenants, "beta-store", "Beta Store", "beta", "Beta Owner", "654321").unwrap();
        drop(registry);

        let alpha = open_active_database(&registry_path, &tenants, "alpha-store").unwrap();
        let beta = open_active_database(&registry_path, &tenants, "beta-store").unwrap();
        db::add_medicine(&alpha, "Paracetamol", None, None, 100, 5, false, false).unwrap();
        assert_eq!(db::list_medicines(&alpha, None, None, chrono::Local::now().date_naive()).unwrap().len(), 1);
        assert_eq!(db::list_medicines(&beta, None, None, chrono::Local::now().date_naive()).unwrap().len(), 0);
        drop(alpha);
        drop(beta);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_sessions_are_isolated_between_pharmacies() {
        let dir = std::env::temp_dir().join(format!("pharmacy-tenant-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let registry_path = dir.join("registry.sqlite3");
        let tenants = dir.join("tenants");
        let registry = Connection::open(&registry_path).unwrap();
        init(&registry).unwrap();
        provision(&registry, &tenants, "alpha-clinic", "Alpha Clinic", "alpha", "Alpha Owner", "123456").unwrap();
        provision(&registry, &tenants, "beta-clinic", "Beta Clinic", "beta", "Beta Owner", "654321").unwrap();
        drop(registry);

        let alpha = open_active_database(&registry_path, &tenants, "alpha-clinic").unwrap();
        let beta = open_active_database(&registry_path, &tenants, "beta-clinic").unwrap();
        let owner = staff::authenticate(&alpha, "alpha", "123456", 1).unwrap();
        let token = staff::create_session(&alpha, owner.id, 1).unwrap();

        assert!(staff::lookup_session(&alpha, &token, 2).unwrap().is_some());
        assert!(staff::lookup_session(&beta, &token, 2).unwrap().is_none());

        drop(alpha);
        drop(beta);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_tenant_database_symlink_escape() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("pharmacy-tenant-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tenants = dir.join("tenants");
        std::fs::create_dir_all(&tenants).unwrap();
        let outside = dir.join("outside.sqlite3");
        Connection::open(&outside).unwrap();
        symlink(&outside, tenants.join("safe-pharmacy.sqlite3")).unwrap();

        let registry = Connection::open_in_memory().unwrap();
        init(&registry).unwrap();
        register(&registry, "safe-pharmacy", "Safe Pharmacy").unwrap();

        assert!(active_database_path(&registry, &tenants, "safe-pharmacy").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suspended_tenant_cannot_resolve_database() {
        let dir = std::env::temp_dir().join(format!("pharmacy-tenant-suspended-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let registry = Connection::open_in_memory().unwrap();
        init(&registry).unwrap();
        let p = provision(&registry, &dir, "suspended-clinic", "Suspended Clinic", "owner2", "Owner Two", "654321").unwrap();
        set_status(&registry, p.id, "suspended").unwrap();
        assert!(active_database_path(&registry, &dir, &p.slug).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
