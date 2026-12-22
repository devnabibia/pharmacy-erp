//! Staff accounts, role-based permissions and a tamper-evident audit log.
//!
//! Security model (be realistic about it): this is a local program over a local
//! SQLite file. Accounts give *accountability* — every action is tied to a person —
//! and stop casual misuse. They do not protect against someone who can read or edit
//! the database file directly; protect the file and the machine for that.

use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Role {
    Assistant,
    Pharmacist,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Assistant => "assistant",
            Role::Pharmacist => "pharmacist",
            Role::Admin => "admin",
        }
    }
    fn parse(s: &str) -> Result<Role> {
        match s {
            "assistant" => Ok(Role::Assistant),
            "pharmacist" => Ok(Role::Pharmacist),
            "admin" => Ok(Role::Admin),
            other => bail!("corrupt role '{other}' in database"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Staff {
    pub id: i64,
    /// Branch this person works at; None = may work at any branch (typically an admin).
    pub branch_id: Option<i64>,
    pub username: String,
    pub full_name: String,
    pub role: Role,
}

pub const MIN_PIN_LEN: usize = 6;
pub const MAX_FAILED: i64 = 5;
pub const LOCK_SECONDS: i64 = 15 * 60;
const LEGACY_ITERATIONS: u32 = if cfg!(test) { 1_000 } else { 120_000 };
// OWASP's PBKDF2-HMAC-SHA256 baseline for password storage.
const PBKDF2_ITERATIONS: u32 = if cfg!(test) { 1_000 } else { 600_000 };
const INVALID: &str = "invalid username or PIN";

// ---------- hashing ----------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > block.len() {
        let digest = Sha256::digest(key);
        block[..32].copy_from_slice(&digest);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; 64];
    let mut outer_pad = [0x5cu8; 64];
    for i in 0..64 {
        inner_pad[i] ^= block[i];
        outer_pad[i] ^= block[i];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    let digest = outer.finalize();
    let mut output = [0u8; 32];
    output.copy_from_slice(&digest);
    output
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut first_block = Vec::with_capacity(salt.len() + 4);
    first_block.extend_from_slice(salt);
    first_block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &first_block);
    let mut output = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            output[i] ^= u[i];
        }
    }
    output
}

/// New hashes use PBKDF2-HMAC-SHA256. The stored prefix records the work factor so
/// it can be increased later without losing the ability to verify existing accounts.
fn hash_pin(salt: &str, pin: &str) -> String {
    let digest = pbkdf2_sha256(pin.as_bytes(), salt.as_bytes(), PBKDF2_ITERATIONS);
    "pbkdf2-sha256$".to_string() + &PBKDF2_ITERATIONS.to_string() + "$" + &hex(&digest)
}

/// Verify current PBKDF2 hashes and the previous iterated-SHA256 format.
/// Legacy hashes are upgraded after the next successful login.
fn verify_pin(salt: &str, pin: &str, stored: &str) -> bool {
    if let Some(encoded) = stored.strip_prefix("pbkdf2-sha256$") {
        let Some((rounds, expected)) = encoded.split_once("$") else { return false };
        let Ok(rounds) = rounds.parse::<u32>() else { return false };
        if !(1..=2_000_000).contains(&rounds) || expected.len() != 64 {
            return false;
        }
        let actual = hex(&pbkdf2_sha256(pin.as_bytes(), salt.as_bytes(), rounds));
        ct_eq(&actual, expected)
    } else {
        ct_eq(&legacy_hash_pin(salt, pin), stored)
    }
}

fn legacy_hash_pin(salt: &str, pin: &str) -> String {
    let mut digest = Sha256::digest([salt.as_bytes(), pin.as_bytes()].concat());
    for _ in 0..LEGACY_ITERATIONS {
        let mut h = Sha256::new();
        h.update(digest);
        h.update(salt.as_bytes());
        digest = h.finalize();
    }
    hex(&digest)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn new_salt(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("SELECT hex(randomblob(16))", [], |r| r.get(0))?)
}

fn check_pin(pin: &str) -> Result<()> {
    if pin.chars().count() < MIN_PIN_LEN {
        bail!("PIN must be at least {MIN_PIN_LEN} characters");
    }
    Ok(())
}

// ---------- accounts ----------

/// Number of staff accounts (active or not). Zero means the system is in setup mode.
pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM staff", [], |r| r.get(0))?)
}

pub fn add_staff(
    conn: &Connection,
    username: &str,
    full_name: &str,
    role: Role,
    pin: &str,
    branch: Option<i64>,
) -> Result<i64> {
    let ok_chars = username.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !(2..=32).contains(&username.len()) || !ok_chars {
        bail!("username must be 2-32 characters: letters, digits, '.', '_' or '-'");
    }
    if full_name.trim().is_empty() {
        bail!("full name is required");
    }
    check_pin(pin)?;
    let salt = new_salt(conn)?;
    conn.execute(
        "INSERT INTO staff (username, full_name, role, pin_salt, pin_hash, branch_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![username, full_name.trim(), role.as_str(), salt, hash_pin(&salt, pin), branch],
    )
    .with_context(|| format!("could not add staff '{username}' (does it already exist?)"))?;
    Ok(conn.last_insert_rowid())
}

struct Row {
    id: i64,
    username: String,
    full_name: String,
    role: String,
    salt: String,
    hash: String,
    active: bool,
    failed: i64,
    locked_until: i64,
    branch_id: Option<i64>,
}

/// Verify credentials. After `MAX_FAILED` consecutive wrong PINs the account is
/// locked for `LOCK_SECONDS`. `now` is a Unix timestamp (injected for testing).
pub fn authenticate(conn: &Connection, username: &str, pin: &str, now: i64) -> Result<Staff> {
    let row: Option<Row> = conn
        .query_row(
            "SELECT id, username, full_name, role, pin_salt, pin_hash, active, failed_attempts, locked_until, branch_id
             FROM staff WHERE username = ?1",
            [username],
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    full_name: r.get(2)?,
                    role: r.get(3)?,
                    salt: r.get(4)?,
                    hash: r.get(5)?,
                    active: r.get(6)?,
                    failed: r.get(7)?,
                    locked_until: r.get(8)?,
                    branch_id: r.get(9)?,
                })
            },
        )
        .optional()?;

    let Some(row) = row else {
        let _ = hash_pin("0000000000000000", pin); // keep timing similar for unknown users
        bail!(INVALID);
    };
    if row.locked_until > now {
        let mins = (row.locked_until - now + 59) / 60;
        bail!("account '{}' is locked after too many failed attempts; try again in {mins} minute(s)", row.username);
    }
    if !verify_pin(&row.salt, pin, &row.hash) {
        let failed = row.failed + 1;
        if failed >= MAX_FAILED {
            conn.execute(
                "UPDATE staff SET failed_attempts = 0, locked_until = ?1 WHERE id = ?2",
                params![now + LOCK_SECONDS, row.id],
            )?;
        } else {
            conn.execute("UPDATE staff SET failed_attempts = ?1 WHERE id = ?2", params![failed, row.id])?;
        }
        bail!(INVALID);
    }
    if !row.active {
        bail!("account '{}' has been deactivated", row.username);
    }
    if !row.hash.starts_with("pbkdf2-sha256$") {
        conn.execute("UPDATE staff SET pin_hash = ?1 WHERE id = ?2", params![hash_pin(&row.salt, pin), row.id])?;
    }
    conn.execute("UPDATE staff SET failed_attempts = 0, locked_until = 0 WHERE id = ?1", [row.id])?;
    Ok(Staff {
        id: row.id,
        branch_id: row.branch_id,
        username: row.username,
        full_name: row.full_name,
        role: Role::parse(&row.role)?,
    })
}

pub struct StaffRow {
    pub username: String,
    pub full_name: String,
    pub role: Role,
    pub active: bool,
    pub locked_until: i64,
    pub branch: Option<String>,
}

pub fn list_staff(conn: &Connection) -> Result<Vec<StaffRow>> {
    let mut st = conn.prepare("SELECT s.username, s.full_name, s.role, s.active, s.locked_until, b.code
         FROM staff s LEFT JOIN branches b ON b.id = s.branch_id ORDER BY s.username")?;
    let raw = st
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter()
        .map(|(username, full_name, role, active, locked_until, branch)| {
            Ok(StaffRow { username, full_name, role: Role::parse(&role)?, active, locked_until, branch })
        })
        .collect()
}

/// True if changing this account would leave the system without an active admin.
fn is_last_active_admin(conn: &Connection, username: &str) -> Result<bool> {
    let admins: i64 = conn.query_row("SELECT COUNT(*) FROM staff WHERE role = 'admin' AND active = 1", [], |r| r.get(0))?;
    let target: i64 = conn.query_row(
        "SELECT COUNT(*) FROM staff WHERE username = ?1 AND role = 'admin' AND active = 1",
        [username],
        |r| r.get(0),
    )?;
    Ok(target == 1 && admins <= 1)
}

fn touched(n: usize, username: &str) -> Result<()> {
    if n == 0 {
        bail!("no such staff member '{username}'");
    }
    Ok(())
}

pub fn set_role(conn: &Connection, username: &str, role: Role) -> Result<()> {
    if role != Role::Admin && is_last_active_admin(conn, username)? {
        bail!("'{username}' is the last active admin; promote someone else first");
    }
    touched(conn.execute("UPDATE staff SET role = ?1 WHERE username = ?2", params![role.as_str(), username])?, username)
}

pub fn set_active(conn: &Connection, username: &str, active: bool) -> Result<()> {
    if !active && is_last_active_admin(conn, username)? {
        bail!("'{username}' is the last active admin and cannot be deactivated");
    }
    if !active {
        end_sessions_of(conn, username)?;
    }
    touched(conn.execute("UPDATE staff SET active = ?1 WHERE username = ?2", params![active, username])?, username)
}

pub fn set_pin(conn: &Connection, username: &str, pin: &str) -> Result<()> {
    check_pin(pin)?;
    end_sessions_of(conn, username)?; // a PIN change logs that person out everywhere
    let salt = new_salt(conn)?;
    touched(
        conn.execute(
            "UPDATE staff SET pin_salt = ?1, pin_hash = ?2, failed_attempts = 0, locked_until = 0 WHERE username = ?3",
            params![salt, hash_pin(&salt, pin), username],
        )?,
        username,
    )
}

pub fn set_branch(conn: &Connection, username: &str, branch: Option<i64>) -> Result<()> {
    touched(conn.execute("UPDATE staff SET branch_id = ?1 WHERE username = ?2", params![branch, username])?, username)
}

pub fn unlock(conn: &Connection, username: &str) -> Result<()> {
    touched(
        conn.execute("UPDATE staff SET failed_attempts = 0, locked_until = 0 WHERE username = ?1", [username])?,
        username,
    )
}

// ---------- web sessions ----------

pub const SESSION_IDLE_SECS: i64 = 30 * 60;
pub const SESSION_MAX_SECS: i64 = 12 * 60 * 60;

fn token_hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn load_staff(conn: &Connection, id: i64) -> Result<Option<Staff>> {
    let row: Option<(i64, String, String, String, bool, Option<i64>)> = conn
        .query_row(
            "SELECT id, username, full_name, role, active, branch_id FROM staff WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    match row {
        Some((id, username, full_name, role, true, branch_id)) => {
            Ok(Some(Staff { id, branch_id, username, full_name, role: Role::parse(&role)? }))
        }
        _ => Ok(None),
    }
}

/// Start a session and return its secret token. Only a hash of the token is stored, so a copy
/// of the database does not give anyone a working session.
pub fn create_session(conn: &Connection, staff_id: i64, now: i64) -> Result<String> {
    conn.execute(
        "DELETE FROM sessions WHERE last_seen < ?1 OR created_at < ?2",
        params![now - SESSION_IDLE_SECS, now - SESSION_MAX_SECS],
    )?;
    let token: String = conn.query_row("SELECT hex(randomblob(32))", [], |r| r.get(0))?;
    conn.execute(
        "INSERT INTO sessions (token_hash, staff_id, created_at, last_seen) VALUES (?1, ?2, ?3, ?3)",
        params![token_hash(&token), staff_id, now],
    )?;
    Ok(token)
}

/// The signed-in person for a token, or None if it is unknown, idle too long, too old, or the
/// account has been deactivated. Role and branch are read fresh, so changes apply immediately.
pub fn lookup_session(conn: &Connection, token: &str, now: i64) -> Result<Option<Staff>> {
    let h = token_hash(token);
    let row: Option<(i64, i64, i64)> = conn
        .query_row("SELECT staff_id, created_at, last_seen FROM sessions WHERE token_hash = ?1", [&h], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((staff_id, created, seen)) = row else { return Ok(None) };
    if now - seen > SESSION_IDLE_SECS || now - created > SESSION_MAX_SECS {
        conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [&h])?;
        return Ok(None);
    }
    let Some(person) = load_staff(conn, staff_id)? else {
        conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [&h])?;
        return Ok(None);
    };
    conn.execute("UPDATE sessions SET last_seen = ?1 WHERE token_hash = ?2", params![now, h])?;
    Ok(Some(person))
}

pub fn end_session(conn: &Connection, token: &str) -> Result<()> {
    conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash(token)])?;
    Ok(())
}

fn end_sessions_of(conn: &Connection, username: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM sessions WHERE staff_id IN (SELECT id FROM staff WHERE username = ?1)",
        [username],
    )?;
    Ok(())
}

/// `actor == None` means setup mode (no accounts yet), where everything is allowed.
pub fn require(actor: Option<&Staff>, needed: Role) -> Result<()> {
    match actor {
        Some(s) if s.role < needed => {
            bail!("permission denied: this needs the {} role (you are {})", needed.as_str(), s.role.as_str())
        }
        _ => Ok(()),
    }
}

// ---------- audit log (hash chained) ----------

fn chain_hash(prev: &str, at: &str, staff_id: Option<i64>, username: &str, action: &str, detail: &str) -> String {
    let sid = staff_id.map(|i| i.to_string()).unwrap_or_default();
    let mut h = Sha256::new();
    for field in [prev, at, sid.as_str(), username, action, detail] {
        h.update((field.len() as u64).to_be_bytes()); // length-prefix: no ambiguity between fields
        h.update(field.as_bytes());
    }
    hex(&h.finalize())
}

/// Append an entry. Each entry's hash covers the previous one, so editing or deleting
/// an earlier row is detectable with [`verify_audit`].
pub fn log(
    conn: &Connection,
    at: &str,
    staff: Option<&Staff>,
    username: Option<&str>,
    action: &str,
    detail: &str,
) -> Result<()> {
    let prev: String = conn
        .query_row("SELECT hash FROM audit_log ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
        .optional()?
        .unwrap_or_else(|| "genesis".to_string());
    let sid = staff.map(|s| s.id);
    let uname = staff.map(|s| s.username.as_str()).or(username).unwrap_or("(setup)");
    let hash = chain_hash(&prev, at, sid, uname, action, detail);
    conn.execute(
        "INSERT INTO audit_log (at, staff_id, username, action, detail, prev_hash, hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![at, sid, uname, action, detail, prev, hash],
    )?;
    Ok(())
}

pub struct AuditRow {
    pub id: i64,
    pub at: String,
    pub username: String,
    pub action: String,
    pub detail: String,
}

/// Most recent entries first.
pub fn list_audit(
    conn: &Connection,
    user: Option<&str>,
    from: Option<chrono::NaiveDate>,
    to: Option<chrono::NaiveDate>,
    limit: i64,
) -> Result<Vec<AuditRow>> {
    let mut st = conn.prepare(
        "SELECT id, at, username, action, detail FROM audit_log
         WHERE (?1 IS NULL OR username = ?1 COLLATE NOCASE)
           AND (?2 IS NULL OR substr(at, 1, 10) >= ?2)
           AND (?3 IS NULL OR substr(at, 1, 10) <= ?3)
         ORDER BY id DESC LIMIT ?4",
    )?;
    let rows = st
        .query_map(params![user, from.map(|d| d.to_string()), to.map(|d| d.to_string()), limit], |r| {
            Ok(AuditRow { id: r.get(0)?, at: r.get(1)?, username: r.get(2)?, action: r.get(3)?, detail: r.get(4)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Re-walk the chain. Returns (entries checked, id of the first broken entry if any).
/// Cannot detect removal of the newest entries; keep periodic off-machine copies for that.
pub fn verify_audit(conn: &Connection) -> Result<(i64, Option<i64>)> {
    let mut st = conn.prepare(
        "SELECT id, at, staff_id, username, action, detail, prev_hash, hash FROM audit_log ORDER BY id",
    )?;
    let mut rows = st.query([])?;
    let mut prev = "genesis".to_string();
    let mut n = 0;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let expect = chain_hash(
            &prev,
            &r.get::<_, String>(1)?,
            r.get(2)?,
            &r.get::<_, String>(3)?,
            &r.get::<_, String>(4)?,
            &r.get::<_, String>(5)?,
        );
        let stored_prev: String = r.get(6)?;
        let stored: String = r.get(7)?;
        if stored_prev != prev || stored != expect {
            return Ok((n, Some(id)));
        }
        prev = stored;
        n += 1;
    }
    Ok((n, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use chrono::NaiveDate;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        c
    }
    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn pbkdf2_hmac_sha256_matches_rfc_vector() {
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
    }

    #[test]
    fn successful_login_upgrades_legacy_pin_hash() {
        let c = conn();
        add_staff(&c, "legacy", "Legacy User", Role::Admin, "secret1", None).unwrap();
        let salt: String = c.query_row("SELECT pin_salt FROM staff WHERE username='legacy'", [], |r| r.get(0)).unwrap();
        c.execute(
            "UPDATE staff SET pin_hash = ?1 WHERE username = 'legacy'",
            [legacy_hash_pin(&salt, "secret1")],
        ).unwrap();

        assert!(authenticate(&c, "legacy", "secret1", 1_000).is_ok());
        let stored: String = c.query_row("SELECT pin_hash FROM staff WHERE username='legacy'", [], |r| r.get(0)).unwrap();
        assert!(stored.starts_with("pbkdf2-sha256$"), "legacy hash was not upgraded");
        assert!(authenticate(&c, "legacy", "secret1", 1_001).is_ok());
        assert!(authenticate(&c, "legacy", "wrong-pin", 1_002).is_err());
    }

    #[test]
    fn administrator_pin_reset_invalidates_existing_sessions_and_replaces_pin() {
        let c = conn();
        let id = add_staff(&c, "owner", "Owner", Role::Admin, "old-pin-1", None).unwrap();
        let token = create_session(&c, id, 1_000).unwrap();
        assert!(lookup_session(&c, &token, 1_001).unwrap().is_some());
        set_pin(&c, "owner", "new-pin-2").unwrap();
        assert!(lookup_session(&c, &token, 1_002).unwrap().is_none());
        assert!(authenticate(&c, "owner", "old-pin-1", 1_003).is_err());
        assert!(authenticate(&c, "owner", "new-pin-2", 1_004).is_ok());
    }

    #[test]
    fn roles_are_ordered_and_require_works() {
        assert!(Role::Assistant < Role::Pharmacist && Role::Pharmacist < Role::Admin);
        let c = conn();
        add_staff(&c, "amy", "Amy A", Role::Assistant, "secret1", None).unwrap();
        let amy = authenticate(&c, "AMY", "secret1", 0).unwrap();
        assert!(require(Some(&amy), Role::Assistant).is_ok());
        assert!(require(Some(&amy), Role::Pharmacist).is_err());
        assert!(require(None, Role::Admin).is_ok(), "setup mode allows everything");
    }

    #[test]
    fn setup_mode_until_first_account() {
        let c = conn();
        assert_eq!(count(&c).unwrap(), 0);
        add_staff(&c, "root", "Root", Role::Admin, "abcdef", None).unwrap();
        assert_eq!(count(&c).unwrap(), 1);
    }

    #[test]
    fn validation() {
        let c = conn();
        assert!(add_staff(&c, "bob", "Bob", Role::Admin, "123", None).is_err(), "short PIN");
        assert!(add_staff(&c, "b", "Bob", Role::Admin, "123456", None).is_err(), "short username");
        assert!(add_staff(&c, "bob smith", "Bob", Role::Admin, "123456", None).is_err(), "bad chars");
        assert!(add_staff(&c, "bob", " ", Role::Admin, "123456", None).is_err(), "no name");
        add_staff(&c, "bob", "Bob", Role::Admin, "123456", None).unwrap();
        assert!(add_staff(&c, "BOB", "Other", Role::Admin, "123456", None).is_err(), "duplicate, case-insensitive");
    }

    #[test]
    fn wrong_pin_unknown_user_and_pins_are_not_stored_in_clear() {
        let c = conn();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        let e1 = authenticate(&c, "bob", "wrong!", 0).unwrap_err().to_string();
        let e2 = authenticate(&c, "nobody", "123456", 0).unwrap_err().to_string();
        assert_eq!(e1, e2, "must not reveal which usernames exist");
        let stored: String = c.query_row("SELECT pin_hash FROM staff", [], |r| r.get(0)).unwrap();
        assert!(!stored.contains("123456") && stored.len() == 64);
    }

    #[test]
    fn lockout_after_repeated_failures_then_expires() {
        let c = conn();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        for _ in 0..MAX_FAILED {
            assert!(authenticate(&c, "bob", "nope!!", 1000).is_err());
        }
        // Even the right PIN is refused while locked.
        let e = authenticate(&c, "bob", "123456", 1001).unwrap_err().to_string();
        assert!(e.contains("locked"), "{e}");
        // After the lock window it works again.
        assert!(authenticate(&c, "bob", "123456", 1000 + LOCK_SECONDS + 1).is_ok());
        // An admin can unlock early.
        for _ in 0..MAX_FAILED {
            let _ = authenticate(&c, "bob", "nope!!", 5000);
        }
        unlock(&c, "bob").unwrap();
        assert!(authenticate(&c, "bob", "123456", 5001).is_ok());
    }

    #[test]
    fn success_resets_failure_counter() {
        let c = conn();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        for _ in 0..MAX_FAILED - 1 {
            let _ = authenticate(&c, "bob", "nope!!", 0);
        }
        authenticate(&c, "bob", "123456", 0).unwrap();
        for _ in 0..MAX_FAILED - 1 {
            let _ = authenticate(&c, "bob", "nope!!", 0);
        }
        assert!(authenticate(&c, "bob", "123456", 0).is_ok(), "counter was reset, so no lockout");
    }

    #[test]
    fn deactivated_and_pin_change() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        set_active(&c, "bob", false).unwrap();
        assert!(authenticate(&c, "bob", "123456", 0).unwrap_err().to_string().contains("deactivated"));
        set_active(&c, "bob", true).unwrap();
        set_pin(&c, "bob", "newpin1").unwrap();
        assert!(authenticate(&c, "bob", "123456", 0).is_err());
        assert!(authenticate(&c, "bob", "newpin1", 0).is_ok());
        assert!(set_pin(&c, "bob", "123").is_err());
        assert!(set_pin(&c, "ghost", "123456").is_err());
    }

    #[test]
    fn cannot_remove_last_admin() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        assert!(set_role(&c, "root", Role::Pharmacist).is_err());
        assert!(set_active(&c, "root", false).is_err());
        add_staff(&c, "boss", "Boss", Role::Admin, "123456", None).unwrap();
        set_role(&c, "root", Role::Pharmacist).unwrap();
        assert!(set_active(&c, "boss", false).is_err(), "boss is now the last admin");
    }

    #[test]
    fn staff_are_recorded_on_transactions_and_controlled_needs_pharmacist() {
        let mut c = conn();
        let today = d("2026-12-19");
        db::add_medicine(&c, "Morphine 10mg", None, None, 3000, 1, false, true).unwrap();
        db::add_medicine(&c, "Paracetamol", None, None, 500, 1, false, false).unwrap();
        db::receive_stock(&c, 1, None, "Morphine 10mg", "M1", d("2028-01-01"), 10, 1000, None, today).unwrap();
        db::receive_stock(&c, 1, None, "Paracetamol", "P1", d("2028-01-01"), 10, 200, None, today).unwrap();
        let cust = db::add_customer(&c, "Pat", None).unwrap();
        add_staff(&c, "amy", "Amy", Role::Assistant, "123456", None).unwrap();
        add_staff(&c, "phil", "Phil", Role::Pharmacist, "123456", None).unwrap();
        let amy = authenticate(&c, "amy", "123456", 0).unwrap();
        let phil = authenticate(&c, "phil", "123456", 0).unwrap();

        let morphine = [("Morphine 10mg".to_string(), 1)];
        let e = db::create_sale(&mut c, 1, Some(&amy), Some(cust), &morphine, Some("RX1"), today).unwrap_err();
        assert!(e.to_string().contains("pharmacist"), "{e}");
        let ok = db::create_sale(&mut c, 1, Some(&phil), Some(cust), &morphine, Some("RX1"), today).unwrap();
        assert_eq!(ok.served_by.as_deref(), Some("phil"));
        let otc = db::create_sale(&mut c, 1, Some(&amy), None, &[("Paracetamol".to_string(), 2)], None, today).unwrap();
        assert_eq!(db::get_receipt(&c, otc.sale_id).unwrap().served_by.as_deref(), Some("amy"));

        db::return_items(&mut c, 1, Some(&phil), ok.sale_id, &morphine, "unused", false, today).unwrap();
        let reg = db::controlled_ledger(&c, None, None, None).unwrap();
        let dispensing: Vec<_> = reg.iter().filter(|r| r.kind == "sale" || r.kind == "return_disposed").collect();
        assert_eq!(dispensing.len(), 2);
        assert!(dispensing.iter().all(|r| r.staff.as_deref() == Some("phil")));

        let rep = db::staff_report(&c, None, today).unwrap();
        let amy_row = rep.iter().find(|r| r.username == "amy").unwrap();
        assert_eq!((amy_row.sales, amy_row.revenue_cents), (1, 1000));
        let phil_row = rep.iter().find(|r| r.username == "phil").unwrap();
        assert_eq!((phil_row.sales, phil_row.returns, phil_row.refund_cents), (1, 1, 3000));
    }

    #[test]
    fn sessions_expire_and_follow_account_changes() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        let phil_id = add_staff(&c, "phil", "Phil", Role::Pharmacist, "123456", None).unwrap();

        let tok = create_session(&c, phil_id, 1000).unwrap();
        assert_eq!(tok.len(), 64);
        let stored: String = c.query_row("SELECT token_hash FROM sessions", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, tok, "only a hash of the token is stored");
        assert!(lookup_session(&c, "not-a-token", 1000).unwrap().is_none());

        let s = lookup_session(&c, &tok, 1100).unwrap().unwrap();
        assert_eq!((s.username.as_str(), s.role), ("phil", Role::Pharmacist));
        // Role changes apply on the next request, no re-login needed.
        set_role(&c, "phil", Role::Assistant).unwrap();
        assert_eq!(lookup_session(&c, &tok, 1200).unwrap().unwrap().role, Role::Assistant);
        // Activity keeps an idle session alive; silence does not.
        assert!(lookup_session(&c, &tok, 1200 + SESSION_IDLE_SECS).unwrap().is_some());
        assert!(lookup_session(&c, &tok, 1200 + 2 * SESSION_IDLE_SECS + 5).unwrap().is_none(), "idle timeout");
        assert!(lookup_session(&c, &tok, 1200 + SESSION_IDLE_SECS).unwrap().is_none(), "and it is gone for good");

        // Absolute lifetime, even with constant activity.
        let tok = create_session(&c, phil_id, 0).unwrap();
        let mut t = 0;
        while t < SESSION_MAX_SECS {
            t += SESSION_IDLE_SECS - 1;
            if t <= SESSION_MAX_SECS {
                assert!(lookup_session(&c, &tok, t).unwrap().is_some());
            }
        }
        assert!(lookup_session(&c, &tok, SESSION_MAX_SECS + 1).unwrap().is_none(), "absolute limit");

        // Logout, deactivation and a PIN change all end sessions.
        let tok = create_session(&c, phil_id, 5000).unwrap();
        end_session(&c, &tok).unwrap();
        assert!(lookup_session(&c, &tok, 5001).unwrap().is_none());
        let tok = create_session(&c, phil_id, 6000).unwrap();
        set_active(&c, "phil", false).unwrap();
        assert!(lookup_session(&c, &tok, 6001).unwrap().is_none());
        set_active(&c, "phil", true).unwrap();
        let tok = create_session(&c, phil_id, 7000).unwrap();
        set_pin(&c, "phil", "brand-new-1").unwrap();
        assert!(lookup_session(&c, &tok, 7001).unwrap().is_none());
    }

    #[test]
    fn audit_chain_detects_tampering() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        let root = authenticate(&c, "root", "123456", 0).unwrap();
        for i in 0..4 {
            log(&c, "2026-12-19 10:00:00", Some(&root), None, "sale.new", &format!("sale #{i}")).unwrap();
        }
        log(&c, "2026-12-19 10:05:00", None, Some("mallory"), "auth.failed", "invalid username or PIN").unwrap();
        assert_eq!(verify_audit(&c).unwrap(), (5, None));

        // Edit an entry.
        c.execute("UPDATE audit_log SET detail = 'sale #99' WHERE id = 2", []).unwrap();
        assert_eq!(verify_audit(&c).unwrap().1, Some(2));
        c.execute("UPDATE audit_log SET detail = 'sale #1' WHERE id = 2", []).unwrap();
        assert_eq!(verify_audit(&c).unwrap(), (5, None));

        // Delete a middle entry.
        c.execute("DELETE FROM audit_log WHERE id = 3", []).unwrap();
        assert!(verify_audit(&c).unwrap().1.is_some());
    }

    #[test]
    fn audit_listing_filters() {
        let c = conn();
        log(&c, "2026-12-18 09:00:00", None, Some("amy"), "a", "").unwrap();
        log(&c, "2026-12-19 09:00:00", None, Some("bob"), "b", "").unwrap();
        log(&c, "2026-12-19 10:00:00", None, Some("amy"), "c", "").unwrap();
        assert_eq!(list_audit(&c, None, None, None, 50).unwrap().len(), 3);
        assert_eq!(list_audit(&c, Some("AMY"), None, None, 50).unwrap().len(), 2);
        assert_eq!(list_audit(&c, None, Some(d("2026-12-19")), None, 50).unwrap().len(), 2);
        assert_eq!(list_audit(&c, None, None, Some(d("2026-12-18")), 50).unwrap().len(), 1);
        let latest = list_audit(&c, None, None, None, 1).unwrap();
        assert_eq!(latest[0].action, "c");
    }
}
) else { return false };
        let Ok(rounds) = rounds.parse::<u32>() else { return false };
        if !(1..=2_000_000).contains(&rounds) || expected.len() != 64 {
            return false;
        }
        let actual = hex(&pbkdf2_sha256(pin.as_bytes(), salt.as_bytes(), rounds));
        ct_eq(&actual, expected)
    } else {
        ct_eq(&legacy_hash_pin(salt, pin), stored)
    }
}

fn legacy_hash_pin(salt: &str, pin: &str) -> String {
    let mut digest = Sha256::digest([salt.as_bytes(), pin.as_bytes()].concat());
    for _ in 0..LEGACY_ITERATIONS {
        let mut h = Sha256::new();
        h.update(digest);
        h.update(salt.as_bytes());
        digest = h.finalize();
    }
    hex(&digest)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn new_salt(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("SELECT hex(randomblob(16))", [], |r| r.get(0))?)
}

fn check_pin(pin: &str) -> Result<()> {
    if pin.chars().count() < MIN_PIN_LEN {
        bail!("PIN must be at least {MIN_PIN_LEN} characters");
    }
    Ok(())
}

// ---------- accounts ----------

/// Number of staff accounts (active or not). Zero means the system is in setup mode.
pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM staff", [], |r| r.get(0))?)
}

pub fn add_staff(
    conn: &Connection,
    username: &str,
    full_name: &str,
    role: Role,
    pin: &str,
    branch: Option<i64>,
) -> Result<i64> {
    let ok_chars = username.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !(2..=32).contains(&username.len()) || !ok_chars {
        bail!("username must be 2-32 characters: letters, digits, '.', '_' or '-'");
    }
    if full_name.trim().is_empty() {
        bail!("full name is required");
    }
    check_pin(pin)?;
    let salt = new_salt(conn)?;
    conn.execute(
        "INSERT INTO staff (username, full_name, role, pin_salt, pin_hash, branch_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![username, full_name.trim(), role.as_str(), salt, hash_pin(&salt, pin), branch],
    )
    .with_context(|| format!("could not add staff '{username}' (does it already exist?)"))?;
    Ok(conn.last_insert_rowid())
}

struct Row {
    id: i64,
    username: String,
    full_name: String,
    role: String,
    salt: String,
    hash: String,
    active: bool,
    failed: i64,
    locked_until: i64,
    branch_id: Option<i64>,
}

/// Verify credentials. After `MAX_FAILED` consecutive wrong PINs the account is
/// locked for `LOCK_SECONDS`. `now` is a Unix timestamp (injected for testing).
pub fn authenticate(conn: &Connection, username: &str, pin: &str, now: i64) -> Result<Staff> {
    let row: Option<Row> = conn
        .query_row(
            "SELECT id, username, full_name, role, pin_salt, pin_hash, active, failed_attempts, locked_until, branch_id
             FROM staff WHERE username = ?1",
            [username],
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    full_name: r.get(2)?,
                    role: r.get(3)?,
                    salt: r.get(4)?,
                    hash: r.get(5)?,
                    active: r.get(6)?,
                    failed: r.get(7)?,
                    locked_until: r.get(8)?,
                    branch_id: r.get(9)?,
                })
            },
        )
        .optional()?;

    let Some(row) = row else {
        let _ = hash_pin("0000000000000000", pin); // keep timing similar for unknown users
        bail!(INVALID);
    };
    if row.locked_until > now {
        let mins = (row.locked_until - now + 59) / 60;
        bail!("account '{}' is locked after too many failed attempts; try again in {mins} minute(s)", row.username);
    }
    if !ct_eq(&hash_pin(&row.salt, pin), &row.hash) {
        let failed = row.failed + 1;
        if failed >= MAX_FAILED {
            conn.execute(
                "UPDATE staff SET failed_attempts = 0, locked_until = ?1 WHERE id = ?2",
                params![now + LOCK_SECONDS, row.id],
            )?;
        } else {
            conn.execute("UPDATE staff SET failed_attempts = ?1 WHERE id = ?2", params![failed, row.id])?;
        }
        bail!(INVALID);
    }
    if !row.active {
        bail!("account '{}' has been deactivated", row.username);
    }
    conn.execute("UPDATE staff SET failed_attempts = 0, locked_until = 0 WHERE id = ?1", [row.id])?;
    Ok(Staff {
        id: row.id,
        branch_id: row.branch_id,
        username: row.username,
        full_name: row.full_name,
        role: Role::parse(&row.role)?,
    })
}

pub struct StaffRow {
    pub username: String,
    pub full_name: String,
    pub role: Role,
    pub active: bool,
    pub locked_until: i64,
    pub branch: Option<String>,
}

pub fn list_staff(conn: &Connection) -> Result<Vec<StaffRow>> {
    let mut st = conn.prepare("SELECT s.username, s.full_name, s.role, s.active, s.locked_until, b.code
         FROM staff s LEFT JOIN branches b ON b.id = s.branch_id ORDER BY s.username")?;
    let raw = st
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter()
        .map(|(username, full_name, role, active, locked_until, branch)| {
            Ok(StaffRow { username, full_name, role: Role::parse(&role)?, active, locked_until, branch })
        })
        .collect()
}

/// True if changing this account would leave the system without an active admin.
fn is_last_active_admin(conn: &Connection, username: &str) -> Result<bool> {
    let admins: i64 = conn.query_row("SELECT COUNT(*) FROM staff WHERE role = 'admin' AND active = 1", [], |r| r.get(0))?;
    let target: i64 = conn.query_row(
        "SELECT COUNT(*) FROM staff WHERE username = ?1 AND role = 'admin' AND active = 1",
        [username],
        |r| r.get(0),
    )?;
    Ok(target == 1 && admins <= 1)
}

fn touched(n: usize, username: &str) -> Result<()> {
    if n == 0 {
        bail!("no such staff member '{username}'");
    }
    Ok(())
}

pub fn set_role(conn: &Connection, username: &str, role: Role) -> Result<()> {
    if role != Role::Admin && is_last_active_admin(conn, username)? {
        bail!("'{username}' is the last active admin; promote someone else first");
    }
    touched(conn.execute("UPDATE staff SET role = ?1 WHERE username = ?2", params![role.as_str(), username])?, username)
}

pub fn set_active(conn: &Connection, username: &str, active: bool) -> Result<()> {
    if !active && is_last_active_admin(conn, username)? {
        bail!("'{username}' is the last active admin and cannot be deactivated");
    }
    if !active {
        end_sessions_of(conn, username)?;
    }
    touched(conn.execute("UPDATE staff SET active = ?1 WHERE username = ?2", params![active, username])?, username)
}

pub fn set_pin(conn: &Connection, username: &str, pin: &str) -> Result<()> {
    check_pin(pin)?;
    end_sessions_of(conn, username)?; // a PIN change logs that person out everywhere
    let salt = new_salt(conn)?;
    touched(
        conn.execute(
            "UPDATE staff SET pin_salt = ?1, pin_hash = ?2, failed_attempts = 0, locked_until = 0 WHERE username = ?3",
            params![salt, hash_pin(&salt, pin), username],
        )?,
        username,
    )
}

pub fn set_branch(conn: &Connection, username: &str, branch: Option<i64>) -> Result<()> {
    touched(conn.execute("UPDATE staff SET branch_id = ?1 WHERE username = ?2", params![branch, username])?, username)
}

pub fn unlock(conn: &Connection, username: &str) -> Result<()> {
    touched(
        conn.execute("UPDATE staff SET failed_attempts = 0, locked_until = 0 WHERE username = ?1", [username])?,
        username,
    )
}

// ---------- web sessions ----------

pub const SESSION_IDLE_SECS: i64 = 30 * 60;
pub const SESSION_MAX_SECS: i64 = 12 * 60 * 60;

fn token_hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn load_staff(conn: &Connection, id: i64) -> Result<Option<Staff>> {
    let row: Option<(i64, String, String, String, bool, Option<i64>)> = conn
        .query_row(
            "SELECT id, username, full_name, role, active, branch_id FROM staff WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    match row {
        Some((id, username, full_name, role, true, branch_id)) => {
            Ok(Some(Staff { id, branch_id, username, full_name, role: Role::parse(&role)? }))
        }
        _ => Ok(None),
    }
}

/// Start a session and return its secret token. Only a hash of the token is stored, so a copy
/// of the database does not give anyone a working session.
pub fn create_session(conn: &Connection, staff_id: i64, now: i64) -> Result<String> {
    conn.execute(
        "DELETE FROM sessions WHERE last_seen < ?1 OR created_at < ?2",
        params![now - SESSION_IDLE_SECS, now - SESSION_MAX_SECS],
    )?;
    let token: String = conn.query_row("SELECT hex(randomblob(32))", [], |r| r.get(0))?;
    conn.execute(
        "INSERT INTO sessions (token_hash, staff_id, created_at, last_seen) VALUES (?1, ?2, ?3, ?3)",
        params![token_hash(&token), staff_id, now],
    )?;
    Ok(token)
}

/// The signed-in person for a token, or None if it is unknown, idle too long, too old, or the
/// account has been deactivated. Role and branch are read fresh, so changes apply immediately.
pub fn lookup_session(conn: &Connection, token: &str, now: i64) -> Result<Option<Staff>> {
    let h = token_hash(token);
    let row: Option<(i64, i64, i64)> = conn
        .query_row("SELECT staff_id, created_at, last_seen FROM sessions WHERE token_hash = ?1", [&h], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((staff_id, created, seen)) = row else { return Ok(None) };
    if now - seen > SESSION_IDLE_SECS || now - created > SESSION_MAX_SECS {
        conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [&h])?;
        return Ok(None);
    }
    let Some(person) = load_staff(conn, staff_id)? else {
        conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [&h])?;
        return Ok(None);
    };
    conn.execute("UPDATE sessions SET last_seen = ?1 WHERE token_hash = ?2", params![now, h])?;
    Ok(Some(person))
}

pub fn end_session(conn: &Connection, token: &str) -> Result<()> {
    conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash(token)])?;
    Ok(())
}

fn end_sessions_of(conn: &Connection, username: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM sessions WHERE staff_id IN (SELECT id FROM staff WHERE username = ?1)",
        [username],
    )?;
    Ok(())
}

/// `actor == None` means setup mode (no accounts yet), where everything is allowed.
pub fn require(actor: Option<&Staff>, needed: Role) -> Result<()> {
    match actor {
        Some(s) if s.role < needed => {
            bail!("permission denied: this needs the {} role (you are {})", needed.as_str(), s.role.as_str())
        }
        _ => Ok(()),
    }
}

// ---------- audit log (hash chained) ----------

fn chain_hash(prev: &str, at: &str, staff_id: Option<i64>, username: &str, action: &str, detail: &str) -> String {
    let sid = staff_id.map(|i| i.to_string()).unwrap_or_default();
    let mut h = Sha256::new();
    for field in [prev, at, sid.as_str(), username, action, detail] {
        h.update((field.len() as u64).to_be_bytes()); // length-prefix: no ambiguity between fields
        h.update(field.as_bytes());
    }
    hex(&h.finalize())
}

/// Append an entry. Each entry's hash covers the previous one, so editing or deleting
/// an earlier row is detectable with [`verify_audit`].
pub fn log(
    conn: &Connection,
    at: &str,
    staff: Option<&Staff>,
    username: Option<&str>,
    action: &str,
    detail: &str,
) -> Result<()> {
    let prev: String = conn
        .query_row("SELECT hash FROM audit_log ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
        .optional()?
        .unwrap_or_else(|| "genesis".to_string());
    let sid = staff.map(|s| s.id);
    let uname = staff.map(|s| s.username.as_str()).or(username).unwrap_or("(setup)");
    let hash = chain_hash(&prev, at, sid, uname, action, detail);
    conn.execute(
        "INSERT INTO audit_log (at, staff_id, username, action, detail, prev_hash, hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![at, sid, uname, action, detail, prev, hash],
    )?;
    Ok(())
}

pub struct AuditRow {
    pub id: i64,
    pub at: String,
    pub username: String,
    pub action: String,
    pub detail: String,
}

/// Most recent entries first.
pub fn list_audit(
    conn: &Connection,
    user: Option<&str>,
    from: Option<chrono::NaiveDate>,
    to: Option<chrono::NaiveDate>,
    limit: i64,
) -> Result<Vec<AuditRow>> {
    let mut st = conn.prepare(
        "SELECT id, at, username, action, detail FROM audit_log
         WHERE (?1 IS NULL OR username = ?1 COLLATE NOCASE)
           AND (?2 IS NULL OR substr(at, 1, 10) >= ?2)
           AND (?3 IS NULL OR substr(at, 1, 10) <= ?3)
         ORDER BY id DESC LIMIT ?4",
    )?;
    let rows = st
        .query_map(params![user, from.map(|d| d.to_string()), to.map(|d| d.to_string()), limit], |r| {
            Ok(AuditRow { id: r.get(0)?, at: r.get(1)?, username: r.get(2)?, action: r.get(3)?, detail: r.get(4)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Re-walk the chain. Returns (entries checked, id of the first broken entry if any).
/// Cannot detect removal of the newest entries; keep periodic off-machine copies for that.
pub fn verify_audit(conn: &Connection) -> Result<(i64, Option<i64>)> {
    let mut st = conn.prepare(
        "SELECT id, at, staff_id, username, action, detail, prev_hash, hash FROM audit_log ORDER BY id",
    )?;
    let mut rows = st.query([])?;
    let mut prev = "genesis".to_string();
    let mut n = 0;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let expect = chain_hash(
            &prev,
            &r.get::<_, String>(1)?,
            r.get(2)?,
            &r.get::<_, String>(3)?,
            &r.get::<_, String>(4)?,
            &r.get::<_, String>(5)?,
        );
        let stored_prev: String = r.get(6)?;
        let stored: String = r.get(7)?;
        if stored_prev != prev || stored != expect {
            return Ok((n, Some(id)));
        }
        prev = stored;
        n += 1;
    }
    Ok((n, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use chrono::NaiveDate;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        c
    }
    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn administrator_pin_reset_invalidates_existing_sessions_and_replaces_pin() {
        let c = conn();
        let id = add_staff(&c, "owner", "Owner", Role::Admin, "old-pin-1", None).unwrap();
        let token = create_session(&c, id, 1_000).unwrap();
        assert!(lookup_session(&c, &token, 1_001).unwrap().is_some());
        set_pin(&c, "owner", "new-pin-2").unwrap();
        assert!(lookup_session(&c, &token, 1_002).unwrap().is_none());
        assert!(authenticate(&c, "owner", "old-pin-1", 1_003).is_err());
        assert!(authenticate(&c, "owner", "new-pin-2", 1_004).is_ok());
    }

    #[test]
    fn roles_are_ordered_and_require_works() {
        assert!(Role::Assistant < Role::Pharmacist && Role::Pharmacist < Role::Admin);
        let c = conn();
        add_staff(&c, "amy", "Amy A", Role::Assistant, "secret1", None).unwrap();
        let amy = authenticate(&c, "AMY", "secret1", 0).unwrap();
        assert!(require(Some(&amy), Role::Assistant).is_ok());
        assert!(require(Some(&amy), Role::Pharmacist).is_err());
        assert!(require(None, Role::Admin).is_ok(), "setup mode allows everything");
    }

    #[test]
    fn setup_mode_until_first_account() {
        let c = conn();
        assert_eq!(count(&c).unwrap(), 0);
        add_staff(&c, "root", "Root", Role::Admin, "abcdef", None).unwrap();
        assert_eq!(count(&c).unwrap(), 1);
    }

    #[test]
    fn validation() {
        let c = conn();
        assert!(add_staff(&c, "bob", "Bob", Role::Admin, "123", None).is_err(), "short PIN");
        assert!(add_staff(&c, "b", "Bob", Role::Admin, "123456", None).is_err(), "short username");
        assert!(add_staff(&c, "bob smith", "Bob", Role::Admin, "123456", None).is_err(), "bad chars");
        assert!(add_staff(&c, "bob", " ", Role::Admin, "123456", None).is_err(), "no name");
        add_staff(&c, "bob", "Bob", Role::Admin, "123456", None).unwrap();
        assert!(add_staff(&c, "BOB", "Other", Role::Admin, "123456", None).is_err(), "duplicate, case-insensitive");
    }

    #[test]
    fn wrong_pin_unknown_user_and_pins_are_not_stored_in_clear() {
        let c = conn();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        let e1 = authenticate(&c, "bob", "wrong!", 0).unwrap_err().to_string();
        let e2 = authenticate(&c, "nobody", "123456", 0).unwrap_err().to_string();
        assert_eq!(e1, e2, "must not reveal which usernames exist");
        let stored: String = c.query_row("SELECT pin_hash FROM staff", [], |r| r.get(0)).unwrap();
        assert!(!stored.contains("123456") && stored.len() == 64);
    }

    #[test]
    fn lockout_after_repeated_failures_then_expires() {
        let c = conn();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        for _ in 0..MAX_FAILED {
            assert!(authenticate(&c, "bob", "nope!!", 1000).is_err());
        }
        // Even the right PIN is refused while locked.
        let e = authenticate(&c, "bob", "123456", 1001).unwrap_err().to_string();
        assert!(e.contains("locked"), "{e}");
        // After the lock window it works again.
        assert!(authenticate(&c, "bob", "123456", 1000 + LOCK_SECONDS + 1).is_ok());
        // An admin can unlock early.
        for _ in 0..MAX_FAILED {
            let _ = authenticate(&c, "bob", "nope!!", 5000);
        }
        unlock(&c, "bob").unwrap();
        assert!(authenticate(&c, "bob", "123456", 5001).is_ok());
    }

    #[test]
    fn success_resets_failure_counter() {
        let c = conn();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        for _ in 0..MAX_FAILED - 1 {
            let _ = authenticate(&c, "bob", "nope!!", 0);
        }
        authenticate(&c, "bob", "123456", 0).unwrap();
        for _ in 0..MAX_FAILED - 1 {
            let _ = authenticate(&c, "bob", "nope!!", 0);
        }
        assert!(authenticate(&c, "bob", "123456", 0).is_ok(), "counter was reset, so no lockout");
    }

    #[test]
    fn deactivated_and_pin_change() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        add_staff(&c, "bob", "Bob", Role::Pharmacist, "123456", None).unwrap();
        set_active(&c, "bob", false).unwrap();
        assert!(authenticate(&c, "bob", "123456", 0).unwrap_err().to_string().contains("deactivated"));
        set_active(&c, "bob", true).unwrap();
        set_pin(&c, "bob", "newpin1").unwrap();
        assert!(authenticate(&c, "bob", "123456", 0).is_err());
        assert!(authenticate(&c, "bob", "newpin1", 0).is_ok());
        assert!(set_pin(&c, "bob", "123").is_err());
        assert!(set_pin(&c, "ghost", "123456").is_err());
    }

    #[test]
    fn cannot_remove_last_admin() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        assert!(set_role(&c, "root", Role::Pharmacist).is_err());
        assert!(set_active(&c, "root", false).is_err());
        add_staff(&c, "boss", "Boss", Role::Admin, "123456", None).unwrap();
        set_role(&c, "root", Role::Pharmacist).unwrap();
        assert!(set_active(&c, "boss", false).is_err(), "boss is now the last admin");
    }

    #[test]
    fn staff_are_recorded_on_transactions_and_controlled_needs_pharmacist() {
        let mut c = conn();
        let today = d("2026-12-19");
        db::add_medicine(&c, "Morphine 10mg", None, None, 3000, 1, false, true).unwrap();
        db::add_medicine(&c, "Paracetamol", None, None, 500, 1, false, false).unwrap();
        db::receive_stock(&c, 1, None, "Morphine 10mg", "M1", d("2028-01-01"), 10, 1000, None, today).unwrap();
        db::receive_stock(&c, 1, None, "Paracetamol", "P1", d("2028-01-01"), 10, 200, None, today).unwrap();
        let cust = db::add_customer(&c, "Pat", None).unwrap();
        add_staff(&c, "amy", "Amy", Role::Assistant, "123456", None).unwrap();
        add_staff(&c, "phil", "Phil", Role::Pharmacist, "123456", None).unwrap();
        let amy = authenticate(&c, "amy", "123456", 0).unwrap();
        let phil = authenticate(&c, "phil", "123456", 0).unwrap();

        let morphine = [("Morphine 10mg".to_string(), 1)];
        let e = db::create_sale(&mut c, 1, Some(&amy), Some(cust), &morphine, Some("RX1"), today).unwrap_err();
        assert!(e.to_string().contains("pharmacist"), "{e}");
        let ok = db::create_sale(&mut c, 1, Some(&phil), Some(cust), &morphine, Some("RX1"), today).unwrap();
        assert_eq!(ok.served_by.as_deref(), Some("phil"));
        let otc = db::create_sale(&mut c, 1, Some(&amy), None, &[("Paracetamol".to_string(), 2)], None, today).unwrap();
        assert_eq!(db::get_receipt(&c, otc.sale_id).unwrap().served_by.as_deref(), Some("amy"));

        db::return_items(&mut c, 1, Some(&phil), ok.sale_id, &morphine, "unused", false, today).unwrap();
        let reg = db::controlled_ledger(&c, None, None, None).unwrap();
        let dispensing: Vec<_> = reg.iter().filter(|r| r.kind == "sale" || r.kind == "return_disposed").collect();
        assert_eq!(dispensing.len(), 2);
        assert!(dispensing.iter().all(|r| r.staff.as_deref() == Some("phil")));

        let rep = db::staff_report(&c, None, today).unwrap();
        let amy_row = rep.iter().find(|r| r.username == "amy").unwrap();
        assert_eq!((amy_row.sales, amy_row.revenue_cents), (1, 1000));
        let phil_row = rep.iter().find(|r| r.username == "phil").unwrap();
        assert_eq!((phil_row.sales, phil_row.returns, phil_row.refund_cents), (1, 1, 3000));
    }

    #[test]
    fn sessions_expire_and_follow_account_changes() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        let phil_id = add_staff(&c, "phil", "Phil", Role::Pharmacist, "123456", None).unwrap();

        let tok = create_session(&c, phil_id, 1000).unwrap();
        assert_eq!(tok.len(), 64);
        let stored: String = c.query_row("SELECT token_hash FROM sessions", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, tok, "only a hash of the token is stored");
        assert!(lookup_session(&c, "not-a-token", 1000).unwrap().is_none());

        let s = lookup_session(&c, &tok, 1100).unwrap().unwrap();
        assert_eq!((s.username.as_str(), s.role), ("phil", Role::Pharmacist));
        // Role changes apply on the next request, no re-login needed.
        set_role(&c, "phil", Role::Assistant).unwrap();
        assert_eq!(lookup_session(&c, &tok, 1200).unwrap().unwrap().role, Role::Assistant);
        // Activity keeps an idle session alive; silence does not.
        assert!(lookup_session(&c, &tok, 1200 + SESSION_IDLE_SECS).unwrap().is_some());
        assert!(lookup_session(&c, &tok, 1200 + 2 * SESSION_IDLE_SECS + 5).unwrap().is_none(), "idle timeout");
        assert!(lookup_session(&c, &tok, 1200 + SESSION_IDLE_SECS).unwrap().is_none(), "and it is gone for good");

        // Absolute lifetime, even with constant activity.
        let tok = create_session(&c, phil_id, 0).unwrap();
        let mut t = 0;
        while t < SESSION_MAX_SECS {
            t += SESSION_IDLE_SECS - 1;
            if t <= SESSION_MAX_SECS {
                assert!(lookup_session(&c, &tok, t).unwrap().is_some());
            }
        }
        assert!(lookup_session(&c, &tok, SESSION_MAX_SECS + 1).unwrap().is_none(), "absolute limit");

        // Logout, deactivation and a PIN change all end sessions.
        let tok = create_session(&c, phil_id, 5000).unwrap();
        end_session(&c, &tok).unwrap();
        assert!(lookup_session(&c, &tok, 5001).unwrap().is_none());
        let tok = create_session(&c, phil_id, 6000).unwrap();
        set_active(&c, "phil", false).unwrap();
        assert!(lookup_session(&c, &tok, 6001).unwrap().is_none());
        set_active(&c, "phil", true).unwrap();
        let tok = create_session(&c, phil_id, 7000).unwrap();
        set_pin(&c, "phil", "brand-new-1").unwrap();
        assert!(lookup_session(&c, &tok, 7001).unwrap().is_none());
    }

    #[test]
    fn audit_chain_detects_tampering() {
        let c = conn();
        add_staff(&c, "root", "Root", Role::Admin, "123456", None).unwrap();
        let root = authenticate(&c, "root", "123456", 0).unwrap();
        for i in 0..4 {
            log(&c, "2026-12-19 10:00:00", Some(&root), None, "sale.new", &format!("sale #{i}")).unwrap();
        }
        log(&c, "2026-12-19 10:05:00", None, Some("mallory"), "auth.failed", "invalid username or PIN").unwrap();
        assert_eq!(verify_audit(&c).unwrap(), (5, None));

        // Edit an entry.
        c.execute("UPDATE audit_log SET detail = 'sale #99' WHERE id = 2", []).unwrap();
        assert_eq!(verify_audit(&c).unwrap().1, Some(2));
        c.execute("UPDATE audit_log SET detail = 'sale #1' WHERE id = 2", []).unwrap();
        assert_eq!(verify_audit(&c).unwrap(), (5, None));

        // Delete a middle entry.
        c.execute("DELETE FROM audit_log WHERE id = 3", []).unwrap();
        assert!(verify_audit(&c).unwrap().1.is_some());
    }

    #[test]
    fn audit_listing_filters() {
        let c = conn();
        log(&c, "2026-12-18 09:00:00", None, Some("amy"), "a", "").unwrap();
        log(&c, "2026-12-19 09:00:00", None, Some("bob"), "b", "").unwrap();
        log(&c, "2026-12-19 10:00:00", None, Some("amy"), "c", "").unwrap();
        assert_eq!(list_audit(&c, None, None, None, 50).unwrap().len(), 3);
        assert_eq!(list_audit(&c, Some("AMY"), None, None, 50).unwrap().len(), 2);
        assert_eq!(list_audit(&c, None, Some(d("2026-12-19")), None, 50).unwrap().len(), 2);
        assert_eq!(list_audit(&c, None, None, Some(d("2026-12-18")), 50).unwrap().len(), 1);
        let latest = list_audit(&c, None, None, None, 1).unwrap();
        assert_eq!(latest[0].action, "c");
    }
}
