//! Web interface and REST API for the counter: catalogue, sales, batch stock counts, alerts,
//! customers and allergies, returns, purchasing, supplier invoices and the daily report.
//! Staff/branch administration, pharmacy receipt settings and audit review are available in the browser;
//! exports and backups also have command-line workflows.
//!
//! Security model, in short:
//!  * Listens on localhost only unless `--allow-remote` is given: there is no TLS here, so
//!    anything beyond a trusted machine/VPN needs a TLS-terminating reverse proxy in front.
//!  * Log in with the same staff accounts and PINs as the CLI (same lockout, same audit log).
//!    A random session token is returned; only its hash is stored; sessions expire when idle
//!    and after 12 hours; deactivating an account or changing its PIN ends its sessions.
//!  * The token travels in an `Authorization: Bearer` header (never a cookie), so other
//!    websites cannot make the browser act on its behalf. No CORS headers are sent.
//!  * `Host` headers are checked, which blocks DNS-rebinding attacks against the local server.
//!  * Strict Content-Security-Policy; the page builds its DOM without innerHTML.
//!  * Every role, branch and safety rule is enforced here on the server, not in the page.

use std::collections::HashMap;
use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{Local, NaiveDate};
use rusqlite::Connection;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::staff::{self, Role, Staff};
use crate::{branches, db, orders, payables, safety, tenant};

const INDEX: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const APP_CSS: &str = include_str!("../web/app.css");
const CONTROL_INDEX: &str = include_str!("../web/control.html");
const CONTROL_JS: &str = include_str!("../web/control.js");
const CONTROL_CSS: &str = include_str!("../web/control.css");
const MAX_BODY: usize = 1_000_000;

pub struct Config {
    pub db_path: String,
    pub registry_path: Option<String>,
    pub tenant_root: Option<String>,
    pub bind: String,
    pub allow_remote: bool,
    /// Extra Host header values to accept (needed behind a reverse proxy or on a LAN name).
    pub allowed_hosts: Vec<String>,
    /// Fixed "today" for testing; normally the real date.
    pub today: Option<NaiveDate>,
    pub workers: usize,
}

// ---------- replies and errors ----------

struct Reply {
    status: u16,
    ctype: &'static str,
    body: Vec<u8>,
    html: bool,
}

fn json_reply(status: u16, v: Value) -> Reply {
    Reply { status, ctype: "application/json", body: v.to_string().into_bytes(), html: false }
}

fn ok(v: Value) -> Result<Reply, ApiError> {
    Ok(json_reply(200, v))
}

fn created(v: Value) -> Result<Reply, ApiError> {
    Ok(json_reply(201, v))
}

struct ApiError {
    status: u16,
    message: String,
    warnings: Option<Value>,
}

impl ApiError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        ApiError { status, message: message.into(), warnings: None }
    }
    fn bad(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }
    fn into_reply(self) -> Reply {
        let mut v = json!({ "error": self.message });
        if let Some(w) = self.warnings {
            v["warnings"] = w;
        }
        json_reply(self.status, v)
    }
}

fn warnings_json(w: &[safety::Warning]) -> Value {
    Value::Array(w.iter().map(|x| json!({ "kind": x.kind, "severity": x.severity, "message": x.message })).collect())
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        if let Some(block) = e.downcast_ref::<safety::SafetyBlock>() {
            return ApiError {
                status: 409,
                message: "The sale was stopped by safety warnings.".into(),
                warnings: Some(warnings_json(&block.0)),
            };
        }
        if let Some(re) = e.downcast_ref::<rusqlite::Error>() {
            let constraint = matches!(re, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation);
            if !constraint {
                eprintln!("internal error: {e:#}");
                return ApiError::new(500, "internal error");
            }
        }
        let msg = format!("{e:#}");
        let forbidden = msg.starts_with("permission denied")
            || msg.contains("only a pharmacist or admin")
            || msg.contains("you can only act at your own branch")
            || msg.contains("was made at another branch");
        ApiError::new(if forbidden { 403 } else { 400 }, msg)
    }
}

// ---------- small helpers ----------

struct Ctx {
    today: NaiveDate,
    ts: i64,
    at: String,
}

fn header<'a>(req: &'a Request, name: &'static str) -> Option<&'a str> {
    req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => {
                    out.push(v);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (url_decode(k), url_decode(v))
        })
        .collect()
}

fn read_json(req: &mut Request) -> Result<Value, ApiError> {
    if req.body_length().map_or(false, |n| n > MAX_BODY) {
        return Err(ApiError::new(413, "request too large"));
    }
    let mut buf = Vec::new();
    req.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut buf).map_err(|_| ApiError::bad("could not read request"))?;
    if buf.len() > MAX_BODY {
        return Err(ApiError::new(413, "request too large"));
    }
    serde_json::from_slice(&buf).map_err(|_| ApiError::bad("the request body must be valid JSON"))
}

fn text_field(v: &Value, key: &str, max: usize) -> Result<Option<String>, ApiError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.chars().count() > max {
                return Err(ApiError::bad(format!("'{key}' is too long")));
            }
            Ok(if s.is_empty() { None } else { Some(s.to_string()) })
        }
        _ => Err(ApiError::bad(format!("'{key}' must be text"))),
    }
}

fn parse_items(v: &Value) -> Result<Vec<(String, i64)>, ApiError> {
    let arr = v.get("items").and_then(Value::as_array).ok_or_else(|| ApiError::bad("'items' must be a list"))?;
    if arr.is_empty() || arr.len() > 100 {
        return Err(ApiError::bad("a sale needs between 1 and 100 items"));
    }
    arr.iter()
        .map(|it| {
            let name = it.get("medicine").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let qty = it.get("qty").and_then(Value::as_i64).filter(|q| (1..=100_000).contains(q));
            match (name, qty) {
                (Some(n), Some(q)) => Ok((n.to_string(), q)),
                _ => Err(ApiError::bad("each item needs a 'medicine' name and a 'qty' between 1 and 100000")),
            }
        })
        .collect()
}

fn opt_i64(v: &Value, key: &str) -> Result<Option<i64>, ApiError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => x.as_i64().map(Some).ok_or_else(|| ApiError::bad(format!("'{key}' must be a number"))),
    }
}

fn date_param(q: &HashMap<String, String>, key: &str, default: NaiveDate) -> Result<NaiveDate, ApiError> {
    match q.get(key).filter(|s| !s.is_empty()) {
        None => Ok(default),
        Some(s) => s.parse().map_err(|_| ApiError::bad(format!("'{key}' must be a date like 2026-12-31"))),
    }
}

fn audit(conn: &Connection, ctx: &Ctx, who: &Staff, action: &str, detail: &str) {
    if let Err(e) = staff::log(conn, &ctx.at, Some(who), None, action, detail) {
        eprintln!("could not write audit entry {action}: {e:#}");
    }
}

fn receipt_json(r: &db::Receipt) -> Value {
    json!({
        "sale_id": r.sale_id, "branch": r.branch, "date": r.date, "customer": r.customer,
        "served_by": r.served_by, "prescription_ref": r.prescription_ref,
        "safety_override": r.safety_override, "total_cents": r.total_cents,
        "lines": r.lines.iter().map(|l| json!({
            "medicine": l.medicine, "quantity": l.quantity, "unit_price_cents": l.unit_price_cents
        })).collect::<Vec<_>>(),
    })
}

fn me_json(conn: &Connection, s: &Staff, today: NaiveDate) -> Result<Value> {
    let branch = match s.branch_id {
        Some(id) => Some(branches::get(conn, id)?.code),
        None => None,
    };
    let open: Vec<Value> = branches::list_branches(conn)?
        .into_iter()
        .filter(|b| b.active)
        .map(|b| json!({ "code": b.code, "name": b.name }))
        .collect();
    Ok(json!({
        "username": s.username, "full_name": s.full_name, "role": s.role.as_str(),
        "branch": branch, "branches": open, "today": today.to_string(),
    }))
}

// ---------- the server ----------

pub fn serve(cfg: Config) -> Result<()> {
    let addr: SocketAddr = cfg.bind.to_socket_addrs().with_context(|| format!("bad --bind address '{}'", cfg.bind))?.next().context("bad --bind address")?;
    if !addr.ip().is_loopback() && !cfg.allow_remote {
        bail!(
            "refusing to listen on {addr}: this server has no TLS, so PINs and patient data would cross the network in \
             clear text. Keep it on 127.0.0.1 and put a TLS reverse proxy in front, or pass --allow-remote if you accept \
             that risk (for example on a trusted private network or VPN)."
        );
    }
    let mut hosts: Vec<String> = cfg.allowed_hosts.iter().map(|h| h.to_lowercase()).collect();
    if addr.ip().is_loopback() {
        hosts.extend(["localhost".to_string(), "127.0.0.1".to_string(), "[::1]".to_string()]);
    }
    let server = Arc::new(Server::http(addr).map_err(|e| anyhow!("cannot listen on {addr}: {e}"))?);
    let cfg = Arc::new(cfg);
    let hosts = Arc::new(hosts);

    println!("Pharmacy web interface: http://{addr}/   (Ctrl-C to stop)");
    if !addr.ip().is_loopback() {
        eprintln!("WARNING: listening beyond localhost without TLS. Use only on a trusted network or behind a TLS proxy.");
    }
    let mut handles = Vec::new();
    for _ in 0..cfg.workers.max(1) {
        let (server, cfg, hosts) = (server.clone(), cfg.clone(), hosts.clone());
        handles.push(std::thread::spawn(move || {
            let mut conn = match Connection::open(&cfg.db_path) {
                Ok(c) => c,
                Err(e) => return eprintln!("worker could not open the database: {e}"),
            };
            let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
            let _ = conn.busy_timeout(Duration::from_secs(5));
            while let Ok(req) = server.recv() {
                // A bug while serving one request must not kill this worker (four dead workers
                // would silently stop the server). The request is dropped; the next one is served.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(&mut conn, &cfg, &hosts, req)));
                if outcome.is_err() {
                    eprintln!("internal error: a request handler panicked; the request was dropped");
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn handle(conn: &mut Connection, cfg: &Config, hosts: &[String], mut req: Request) {
    let now = Local::now();
    let today = cfg.today.unwrap_or_else(|| now.date_naive());
    let ctx = Ctx { today, ts: now.timestamp(), at: format!("{} {}", today, now.format("%H:%M:%S")) };
    let result = if let (Some(registry), Some(root)) = (&cfg.registry_path, &cfg.tenant_root) {
        let url = req.url().to_string();
        let path = url.split('?').next().unwrap_or(&url);
        if path == "/control" || path.starts_with("/control/") {
            dispatch(conn, hosts, &mut req, &ctx, Some("/control"), cfg.registry_path.as_deref(), cfg.tenant_root.as_deref())
        } else {
        let mut parts = path.split('/').filter(|p| !p.is_empty());
        match (parts.next(), parts.next()) {
            (Some("p"), Some(slug)) => {
                let prefix = format!("/p/{slug}");
                match tenant::open_active_database(std::path::Path::new(registry), std::path::Path::new(root), slug) {
                    Ok(mut tenant_conn) => {
                        let _ = tenant_conn.execute_batch("PRAGMA foreign_keys = ON;");
                        let _ = tenant_conn.busy_timeout(Duration::from_secs(5));
                        dispatch(&mut tenant_conn, hosts, &mut req, &ctx, Some(&prefix), None, None)
                    }
                    Err(e) => { eprintln!("tenant request denied: {e:#}"); Err(ApiError::new(404, "pharmacy unavailable or inactive")) },
                }
            }
            _ => Err(ApiError::new(404, "open your pharmacy's private URL: /p/{pharmacy-url}")),
        }
        }
    } else {
        dispatch(conn, hosts, &mut req, &ctx, None, None, None)
    };
    let reply = result.unwrap_or_else(ApiError::into_reply);

    let mut resp = Response::from_data(reply.body).with_status_code(reply.status);
    let mut add = |k: &str, v: &str| {
        if let Ok(h) = Header::from_bytes(k.as_bytes(), v.as_bytes()) {
            resp.add_header(h);
        }
    };
    add("Content-Type", reply.ctype);
    add("X-Content-Type-Options", "nosniff");
    add("Referrer-Policy", "no-referrer");
    add("Cross-Origin-Resource-Policy", "same-origin");
    if reply.html {
        add("X-Frame-Options", "DENY");
        add(
            "Content-Security-Policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        );
    } else {
        add("Cache-Control", "no-store");
    }
    let _ = req.respond(resp);
}

fn dispatch(conn: &mut Connection, hosts: &[String], req: &mut Request, ctx: &Ctx, prefix: Option<&str>, registry_path: Option<&str>, tenant_root: Option<&str>) -> Result<Reply, ApiError> {
    let method = req.method().clone();
    let url = req.url().to_string();
    let (raw_path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let path = match prefix {
        Some(p) => raw_path.strip_prefix(p).filter(|rest| rest.is_empty() || rest.starts_with('/')).unwrap_or("/__invalid_tenant_path"),
        None => raw_path,
    };

    if !hosts.is_empty() {
        let host = header(req, "Host").unwrap_or("").to_lowercase();
        let name = match host.find(']') {
            Some(end) => host[..=end].to_string(), // "[::1]:8080" -> "[::1]"
            None => host.split(':').next().unwrap_or("").to_string(),
        };
        if !hosts.contains(&name) {
            return Err(ApiError::bad("unrecognised Host header"));
        }
    }

    if method == Method::Get {
        let asset = |body: &str, ctype: &'static str, html: bool| Reply { status: 200, ctype, body: body.as_bytes().to_vec(), html };
        match path {
            "/" | "/index.html" if prefix == Some("/control") => return Ok(asset(CONTROL_INDEX, "text/html; charset=utf-8", true)),
            "" if prefix == Some("/control") => return Ok(asset(CONTROL_INDEX, "text/html; charset=utf-8", true)),
            "/control.js" if prefix == Some("/control") => return Ok(asset(CONTROL_JS, "text/javascript; charset=utf-8", true)),
            "/control.css" if prefix == Some("/control") => return Ok(asset(CONTROL_CSS, "text/css; charset=utf-8", true)),
            "/" | "/index.html" => return Ok(asset(INDEX, "text/html; charset=utf-8", true)),
            "/app.js" => return Ok(asset(APP_JS, "text/javascript; charset=utf-8", true)),
            "/app.css" => return Ok(asset(APP_CSS, "text/css; charset=utf-8", true)),
            _ => {}
        }
    }
    let Some(rest) = path.strip_prefix("/api/") else { return Err(ApiError::new(404, "not found")) };
    let segs: Vec<String> = rest.split('/').filter(|s| !s.is_empty()).map(url_decode).collect();
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();

    if method == Method::Get && segs == ["health"] {
        return ok(json!({ "ok": true }));
    }
    if method == Method::Post && segs == ["login"] {
        return login(conn, req, ctx);
    }

    // ----- everything below needs a valid session -----
    let token = header(req, "Authorization").and_then(|v| v.strip_prefix("Bearer ")).map(str::trim).map(str::to_string);
    let token = token.ok_or_else(|| ApiError::new(401, "not logged in"))?;
    let me = staff::lookup_session(conn, &token, ctx.ts)?
        .ok_or_else(|| ApiError::new(401, "your session has ended; please log in again"))?;
    let bh = header(req, "X-Branch").map(str::to_string);
    let q = parse_query(query);

    if let (Some(registry), Some("tenants")) = (registry_path, segs.first().copied()) {
        need(conn, ctx, &me, Role::Admin, "tenant.admin")?;
        let registry_conn = Connection::open(registry).map_err(|e| ApiError::new(500, format!("could not open tenant registry: {e}")))?;
        if method == Method::Get && segs.len() == 1 {
            let rows = tenant::list(&registry_conn)?;
            audit(conn, ctx, &me, "tenant.list", &format!("listed {} pharmacy accounts", rows.len()));
            return ok(Value::Array(rows.into_iter().map(|p| json!({
                "id": p.id, "slug": p.slug, "name": p.name, "status": p.status, "plan": p.plan
            })).collect()));
        }
        if method == Method::Post && segs.len() == 2 && segs[1] == "provision" {
            let root = tenant_root.ok_or_else(|| ApiError::new(500, "tenant storage is not configured"))?;
            let body = read_json(req)?;
            let slug = text_field(&body, "slug", 40)?.ok_or_else(|| ApiError::bad("pharmacy URL slug is required"))?;
            let name = text_field(&body, "name", 120)?.ok_or_else(|| ApiError::bad("pharmacy name is required"))?;
            let admin_username = text_field(&body, "admin_username", 32)?.ok_or_else(|| ApiError::bad("first admin username is required"))?;
            let admin_name = text_field(&body, "admin_name", 120)?.ok_or_else(|| ApiError::bad("first admin full name is required"))?;
            let admin_pin = text_field(&body, "admin_pin", 256)?.ok_or_else(|| ApiError::bad("first admin PIN is required"))?;
            let pharmacy = tenant::provision(&registry_conn, std::path::Path::new(root), &slug, &name, &admin_username, &admin_name, &admin_pin)
                .map_err(ApiError::from)?;
            audit(conn, ctx, &me, "tenant.provision", &format!("provisioned pharmacy {} ({})", pharmacy.name, pharmacy.slug));
            return created(json!({"ok": true, "slug": pharmacy.slug, "name": pharmacy.name, "status": pharmacy.status, "plan": pharmacy.plan}));
        }
        if method == Method::Post && segs.len() == 3 && segs[2] == "status" {
            let body = read_json(req)?;
            let status = text_field(&body, "status", 20)?.ok_or_else(|| ApiError::bad("status is required"))?;
            let pharmacy = tenant::get_by_slug(&registry_conn, segs[1])?.ok_or_else(|| ApiError::new(404, "pharmacy not found"))?;
            tenant::set_status(&registry_conn, pharmacy.id, &status)?;
            audit(conn, ctx, &me, "tenant.status", &format!("{} status changed to {}", pharmacy.slug, status));
            return ok(json!({"ok": true, "slug": pharmacy.slug, "status": status}));
        }
        if method == Method::Post && segs.len() == 3 && segs[2] == "plan" {
            let body = read_json(req)?;
            let plan = text_field(&body, "plan", 20)?.ok_or_else(|| ApiError::bad("plan is required"))?;
            let pharmacy = tenant::get_by_slug(&registry_conn, segs[1])?.ok_or_else(|| ApiError::new(404, "pharmacy not found"))?;
            tenant::set_plan(&registry_conn, pharmacy.id, &plan)?;
            audit(conn, ctx, &me, "tenant.plan", &format!("{} plan changed to {}", pharmacy.slug, plan));
            return ok(json!({"ok": true, "slug": pharmacy.slug, "plan": plan}));
        }
    }

    match (&method, segs.as_slice()) {
        (Method::Get, ["branches"]) => {
            need(conn, ctx, &me, Role::Admin, "branch.list")?;
            let rows = branches::list_branches(conn)?;
            audit(conn, ctx, &me, "branch.list", &format!("listed {} branches", rows.len()));
            ok(Value::Array(rows.into_iter().map(|b| json!({
                "id": b.id, "code": b.code, "name": b.name, "active": b.active
            })).collect()))
        }
        (Method::Post, ["branches"]) => {
            need(conn, ctx, &me, Role::Admin, "branch.add")?;
            let body = read_json(req)?;
            let code = text_field(&body, "code", 12)?.ok_or_else(|| ApiError::bad("branch code is required"))?;
            let name = text_field(&body, "name", 120)?.ok_or_else(|| ApiError::bad("branch name is required"))?;
            let id = branches::add_branch(conn, &code, &name)?;
            audit(conn, ctx, &me, "branch.add", &format!("branch {} ({})", code.to_uppercase(), name));
            created(json!({ "id": id, "code": code.to_uppercase(), "name": name, "active": true }))
        }
        (Method::Post, ["branches", code, "close"]) => {
            need(conn, ctx, &me, Role::Admin, "branch.close")?;
            branches::set_active(conn, code, false)?;
            audit(conn, ctx, &me, "branch.close", &format!("closed branch {}", code.to_uppercase()));
            ok(json!({ "code": code.to_uppercase(), "active": false }))
        }
        (Method::Post, ["branches", code, "open"]) => {
            need(conn, ctx, &me, Role::Admin, "branch.open")?;
            branches::set_active(conn, code, true)?;
            audit(conn, ctx, &me, "branch.open", &format!("reopened branch {}", code.to_uppercase()));
            ok(json!({ "code": code.to_uppercase(), "active": true }))
        }
        (Method::Post, ["staff"]) => {
            need(conn, ctx, &me, Role::Admin, "staff.add")?;
            let body = read_json(req)?;
            let username = text_field(&body, "username", 32)?.ok_or_else(|| ApiError::bad("username is required"))?;
            let full_name = text_field(&body, "full_name", 120)?.ok_or_else(|| ApiError::bad("full name is required"))?;
            let role_text = text_field(&body, "role", 20)?.ok_or_else(|| ApiError::bad("role is required"))?;
            let role = match role_text.as_str() {
                "assistant" => Role::Assistant,
                "pharmacist" => Role::Pharmacist,
                "admin" => Role::Admin,
                _ => return Err(ApiError::bad("role must be assistant, pharmacist or admin")),
            };
            let pin = text_field(&body, "pin", 256)?.ok_or_else(|| ApiError::bad("initial PIN is required"))?;
            let branch_code = text_field(&body, "branch", 12)?;
            let branch_id = match branch_code.as_deref() {
                Some(code) => {
                    let b = branches::by_code(conn, code)?;
                    branches::require_active(conn, b.id)?;
                    Some(b.id)
                }
                None => None,
            };
            let id = staff::add_staff(conn, &username, &full_name, role, &pin, branch_id)?;
            audit(conn, ctx, &me, "staff.add", &format!("created {role_text} account '{username}'"));
            created(json!({ "id": id, "username": username, "full_name": full_name, "role": role_text, "branch": branch_code }))
        }
        (Method::Get, ["audit"]) => {
            need(conn, ctx, &me, Role::Admin, "audit.list")?;
            let user = q.get("user").map(String::as_str).filter(|s| !s.trim().is_empty());
            let from = q.get("from").filter(|s| !s.is_empty()).map(|s| {
                s.parse::<NaiveDate>().map_err(|_| ApiError::bad("'from' must be a date like 2026-12-31"))
            }).transpose()?;
            let to = q.get("to").filter(|s| !s.is_empty()).map(|s| {
                s.parse::<NaiveDate>().map_err(|_| ApiError::bad("'to' must be a date like 2026-12-31"))
            }).transpose()?;
            if matches!((from, to), (Some(a), Some(b)) if a > b) {
                return Err(ApiError::bad("'from' must not be after 'to'"));
            }
            let limit = q.get("limit").map(|s| s.parse::<i64>()
                .map_err(|_| ApiError::bad("'limit' must be a number"))).transpose()?.unwrap_or(100);
            if !(1..=500).contains(&limit) {
                return Err(ApiError::bad("'limit' must be between 1 and 500"));
            }
            let rows = staff::list_audit(conn, user, from, to, limit)?;
            let (verified, broken_at) = staff::verify_audit(conn)?;
            ok(json!({
                "entries": rows.into_iter().map(|row| json!({
                    "id": row.id, "at": row.at, "username": row.username,
                    "action": row.action, "detail": row.detail
                })).collect::<Vec<_>>(),
                "integrity": { "verified": broken_at.is_none(), "checked": verified, "broken_at": broken_at }
            }))
        }
        (Method::Get, ["staff"]) => {
            need(conn, ctx, &me, Role::Admin, "staff.list")?;
            let rows = staff::list_staff(conn)?;
            audit(conn, ctx, &me, "staff.list", &format!("listed {} staff accounts", rows.len()));
            ok(Value::Array(rows.into_iter().map(|person| json!({
                "username": person.username,
                "full_name": person.full_name,
                "role": person.role.as_str(),
                "active": person.active,
                "locked_until": person.locked_until,
                "branch": person.branch
            })).collect()))
        }
        (Method::Post, ["staff", username, "pin"]) => {
            need(conn, ctx, &me, Role::Admin, "staff.pin_reset")?;
            let body = read_json(req)?;
            let new_pin = text_field(&body, "new_pin", 256)?.ok_or_else(|| ApiError::bad("new PIN is required"))?;
            staff::set_pin(conn, username, &new_pin)?;
            audit(conn, ctx, &me, "staff.pin_reset", &format!("administrator reset PIN for staff account '{username}'"));
            ok(json!({"ok": true, "username": username, "sessions_revoked": true}))
        }
        (Method::Post, ["logout"]) => {
            staff::end_session(conn, &token)?;
            audit(conn, ctx, &me, "web.logout", "");
            ok(json!({ "ok": true }))
        }
        (Method::Get, ["pharmacy", "profile"]) => {
            let keys = ["pharmacy_name", "address", "phone", "email", "kra_pin", "license_no", "receipt_footer"];
            let mut profile = serde_json::Map::new();
            for key in keys {
                let value: String = conn.query_row("SELECT COALESCE((SELECT value FROM meta WHERE key = ?1), '')", [key], |r| r.get(0))
                    .map_err(|e| ApiError::new(500, format!("could not read pharmacy profile: {e}")))?;
                profile.insert(key.to_string(), Value::String(value));
            }
            ok(Value::Object(profile))
        }
        (Method::Put, ["pharmacy", "profile"]) => {
            need(conn, ctx, &me, Role::Admin, "pharmacy.profile.update")?;
            let body = read_json(req)?;
            let fields = [
                ("pharmacy_name", 120usize), ("address", 240), ("phone", 40),
                ("email", 120), ("kra_pin", 40), ("license_no", 80), ("receipt_footer", 240),
            ];
            for (key, max) in fields {
                if body.get(key).is_some() {
                    let value = text_field(&body, key, max)?.unwrap_or_default();
                    conn.execute(
                        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        rusqlite::params![key, value],
                    ).map_err(|e| ApiError::new(500, format!("could not save pharmacy profile: {e}")))?;
                }
            }
            audit(conn, ctx, &me, "pharmacy.profile.update", "updated pharmacy receipt profile");
            let keys = ["pharmacy_name", "address", "phone", "email", "kra_pin", "license_no", "receipt_footer"];
            let mut profile = serde_json::Map::new();
            for key in keys {
                let value: String = conn.query_row("SELECT COALESCE((SELECT value FROM meta WHERE key = ?1), '')", [key], |r| r.get(0))
                    .map_err(|e| ApiError::new(500, format!("could not read pharmacy profile: {e}")))?;
                profile.insert(key.to_string(), Value::String(value));
            }
            ok(Value::Object(profile))
        }
        (Method::Get, ["me"]) => ok(me_json(conn, &me, ctx.today)?),


        // ----- suppliers, purchasing and accounts payable -----
        (Method::Get, ["suppliers"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "suppliers.list")?;
            let rows = db::list_suppliers(conn)?;
            ok(Value::Array(rows.into_iter().map(|(id, name, phone)| json!({"id": id, "name": name, "phone": phone})).collect()))
        }
        (Method::Post, ["suppliers"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "suppliers.add")?;
            let body = read_json(req)?;
            let name = text_field(&body, "name", 160)?.ok_or_else(|| ApiError::bad("supplier name is required"))?;
            let phone = text_field(&body, "phone", 50)?;
            let id = db::add_supplier(conn, &name, phone.as_deref())?;
            audit(conn, ctx, &me, "supplier.add", &format!("supplier #{id}: {name}"));
            created(json!({"id": id, "name": name, "phone": phone}))
        }
        (Method::Get, ["purchase-orders"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "purchase_orders.list")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let status = q.get("status").map(String::as_str).filter(|s| !s.is_empty());
            let rows = orders::list_pos(conn, Some(br), status)?;
            ok(Value::Array(rows.into_iter().map(|p| json!({
                "id": p.id, "branch": p.branch, "supplier": p.supplier, "status": p.status,
                "created_at": p.created_at, "lines": p.lines, "total_cents": p.total_cents
            })).collect()))
        }
        (Method::Post, ["purchase-orders"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "purchase_orders.create")?;
            let body = read_json(req)?;
            let supplier = text_field(&body, "supplier", 160)?.ok_or_else(|| ApiError::bad("supplier is required"))?;
            let note = text_field(&body, "note", 500)?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let id = orders::create_po(conn, br, Some(&me), &supplier, note.as_deref(), ctx.today)?;
            audit(conn, ctx, &me, "purchase_order.create", &format!("PO #{id} for {supplier}"));
            created(json!({"id": id, "status": "draft"}))
        }
        (Method::Get, ["purchase-orders", id]) => {
            need(conn, ctx, &me, Role::Pharmacist, "purchase_orders.show")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad purchase order id"))?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            if orders::po_branch(conn, id)? != br { return Err(ApiError::new(403, "purchase order belongs to another branch")); }
            let p = orders::get_po(conn, id)?;
            ok(json!({
                "id": p.id, "branch": p.branch, "supplier": p.supplier, "status": p.status,
                "created_at": p.created_at, "ordered_at": p.ordered_at, "note": p.note,
                "created_by": p.created_by, "total_cents": p.total_cents,
                "lines": p.lines.into_iter().map(|l| json!({
                    "medicine": l.medicine, "qty_ordered": l.qty_ordered,
                    "qty_received": l.qty_received, "unit_cost_cents": l.unit_cost_cents
                })).collect::<Vec<_>>()
            }))
        }
        (Method::Post, ["purchase-orders", id, "lines"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "purchase_orders.edit")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad purchase order id"))?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            if orders::po_branch(conn, id)? != br { return Err(ApiError::new(403, "purchase order belongs to another branch")); }
            let body = read_json(req)?;
            let medicine = text_field(&body, "medicine", 160)?.ok_or_else(|| ApiError::bad("medicine is required"))?;
            let qty = body.get("qty").and_then(Value::as_i64).filter(|n| (1..=100000).contains(n))
                .ok_or_else(|| ApiError::bad("qty must be between 1 and 100000"))?;
            let cost = text_field(&body, "unit_cost", 40)?.map(|s| db::parse_money(&s)).transpose()?;
            orders::add_line(conn, id, &medicine, qty, cost)?;
            audit(conn, ctx, &me, "purchase_order.line", &format!("PO #{id}: {medicine} x{qty}"));
            ok(json!({"ok": true}))
        }
        (Method::Post, ["purchase-orders", id, "send"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "purchase_orders.send")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad purchase order id"))?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            if orders::po_branch(conn, id)? != br { return Err(ApiError::new(403, "purchase order belongs to another branch")); }
            orders::send_po(conn, id, ctx.today)?;
            audit(conn, ctx, &me, "purchase_order.send", &format!("PO #{id}"));
            ok(json!({"ok": true, "status": "ordered"}))
        }
        (Method::Post, ["purchase-orders", id, "receive"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "purchase_orders.receive")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad purchase order id"))?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            if orders::po_branch(conn, id)? != br { return Err(ApiError::new(403, "purchase order belongs to another branch")); }
            let body = read_json(req)?;
            let rows = body.get("lines").and_then(Value::as_array).ok_or_else(|| ApiError::bad("lines must be a list"))?;
            if rows.is_empty() || rows.len() > 100 { return Err(ApiError::bad("receive between 1 and 100 lines")); }
            let lines = rows.iter().map(|line| {
                let medicine = text_field(line, "medicine", 160)?.ok_or_else(|| ApiError::bad("medicine is required"))?;
                let qty = line.get("qty").and_then(Value::as_i64).filter(|n| (1..=100000).contains(n))
                    .ok_or_else(|| ApiError::bad("qty must be between 1 and 100000"))?;
                let batch = text_field(line, "batch", 100)?.ok_or_else(|| ApiError::bad("batch number is required"))?;
                let expiry = text_field(line, "expiry", 10)?.ok_or_else(|| ApiError::bad("expiry date is required"))?
                    .parse::<NaiveDate>().map_err(|_| ApiError::bad("expiry must be YYYY-MM-DD"))?;
                Ok(orders::ReceiveLine { medicine, qty, batch, expiry })
            }).collect::<std::result::Result<Vec<_>, ApiError>>()?;
            let status = orders::receive_po(conn, br, Some(&me), id, &lines, ctx.today)?;
            audit(conn, ctx, &me, "purchase_order.receive", &format!("PO #{id}; status {status}"));
            ok(json!({"ok": true, "status": status}))
        }
        (Method::Get, ["supplier-invoices"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "supplier_invoices.list")?;
            let supplier = q.get("supplier").map(String::as_str).filter(|s| !s.is_empty());
            let unpaid = q.get("unpaid").map(|s| s == "true").unwrap_or(false);
            let rows = payables::list_invoices(conn, supplier, unpaid, ctx.today)?;
            ok(Value::Array(rows.into_iter().map(|i| json!({
                "id": i.id, "supplier": i.supplier, "invoice_no": i.invoice_no,
                "issued_on": i.issued_on, "due_on": i.due_on, "amount_cents": i.amount_cents,
                "paid_cents": i.paid_cents, "balance_cents": i.balance(), "status": i.status
            })).collect()))
        }
        (Method::Post, ["supplier-invoices"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "supplier_invoices.add")?;
            let body = read_json(req)?;
            let supplier = text_field(&body, "supplier", 160)?.ok_or_else(|| ApiError::bad("supplier is required"))?;
            let invoice_no = text_field(&body, "invoice_no", 100)?.ok_or_else(|| ApiError::bad("invoice number is required"))?;
            let amount = text_field(&body, "amount", 40)?.ok_or_else(|| ApiError::bad("amount is required"))?;
            let amount_cents = db::parse_money(&amount)?;
            let issued = text_field(&body, "issued_on", 10)?.ok_or_else(|| ApiError::bad("issue date is required"))?
                .parse::<NaiveDate>().map_err(|_| ApiError::bad("issued_on must be YYYY-MM-DD"))?;
            let due = text_field(&body, "due_on", 10)?.ok_or_else(|| ApiError::bad("due date is required"))?
                .parse::<NaiveDate>().map_err(|_| ApiError::bad("due_on must be YYYY-MM-DD"))?;
            let po_id = opt_i64(&body, "po_id")?;
            let note = text_field(&body, "note", 500)?;
            let added = payables::add_invoice(conn, Some(&me), &supplier, &invoice_no, amount_cents, issued, due, po_id, note.as_deref(), ctx.today)?;
            audit(conn, ctx, &me, "supplier_invoice.add", &format!("invoice #{} for {supplier}, amount {}", added.id, db::fmt_money(amount_cents)));
            created(json!({"id": added.id, "warning": added.warning}))
        }
        (Method::Get, ["supplier-invoices", id]) => {
            need(conn, ctx, &me, Role::Pharmacist, "supplier_invoices.show")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad invoice id"))?;
            let i = payables::get_invoice(conn, id, ctx.today)?;
            ok(json!({
                "id": i.id, "supplier": i.supplier, "invoice_no": i.invoice_no, "po_id": i.po_id,
                "issued_on": i.issued_on, "due_on": i.due_on, "amount_cents": i.amount_cents,
                "paid_cents": i.paid_cents, "balance_cents": i.amount_cents - i.paid_cents,
                "status": i.status, "note": i.note,
                "payments": i.payments.into_iter().map(|p| json!({
                    "paid_on": p.paid_on, "amount_cents": p.amount_cents, "method": p.method,
                    "reference": p.reference, "paid_by": p.paid_by
                })).collect::<Vec<_>>()
            }))
        }
        (Method::Post, ["supplier-invoices", id, "payments"]) => {
            need(conn, ctx, &me, Role::Admin, "supplier_invoices.pay")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad invoice id"))?;
            let body = read_json(req)?;
            let amount = text_field(&body, "amount", 40)?.ok_or_else(|| ApiError::bad("payment amount is required"))?;
            let amount_cents = db::parse_money(&amount)?;
            let method = text_field(&body, "method", 20)?.ok_or_else(|| ApiError::bad("payment method is required"))?;
            let reference = text_field(&body, "reference", 120)?;
            let balance = payables::pay_invoice(conn, Some(&me), id, amount_cents, &method, reference.as_deref(), ctx.today)?;
            audit(conn, ctx, &me, "supplier_invoice.payment", &format!("invoice #{id}; payment {}; remaining {}", db::fmt_money(amount_cents), db::fmt_money(balance)));
            ok(json!({"ok": true, "balance_cents": balance}))
        }
        (Method::Post, ["supplier-invoices", id, "void"]) => {
            need(conn, ctx, &me, Role::Admin, "supplier_invoices.void")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad invoice id"))?;
            payables::void_invoice(conn, id)?;
            audit(conn, ctx, &me, "supplier_invoice.void", &format!("invoice #{id}"));
            ok(json!({"ok": true, "status": "void"}))
        }

        (Method::Post, ["medicines"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "medicines.add")?;
            let body = read_json(req)?;
            let name = text_field(&body, "name", 160)?.ok_or_else(|| ApiError::bad("medicine name is required"))?;
            let generic = text_field(&body, "generic", 160)?;
            let category = text_field(&body, "category", 100)?;
            let price = text_field(&body, "price", 40)?.ok_or_else(|| ApiError::bad("selling price is required"))?;
            let price_cents = db::parse_money(&price)?;
            let reorder = body.get("reorder_level").and_then(Value::as_i64)
                .filter(|n| (0..=1_000_000).contains(n))
                .ok_or_else(|| ApiError::bad("reorder_level must be between 0 and 1000000"))?;
            let rx = match body.get("rx") { None => false, Some(Value::Bool(v)) => *v, _ => return Err(ApiError::bad("rx must be true or false")) };
            let controlled = match body.get("controlled") { None => false, Some(Value::Bool(v)) => *v, _ => return Err(ApiError::bad("controlled must be true or false")) };
            let barcode = text_field(&body, "barcode", 64)?.filter(|v| !v.trim().is_empty());
            if let Some(code) = barcode.as_deref() {
                if code.len() < 4 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                    return Err(ApiError::bad("barcode must be 4-64 letters, digits, hyphens or underscores"));
                }
                let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM medicines WHERE barcode = ?1)", [code], |r| r.get(0)).map_err(anyhow::Error::from)?;
                if exists { return Err(ApiError::bad("barcode is already assigned to another medicine")); }
            }
            let id = db::add_medicine(conn, &name, generic.as_deref(), category.as_deref(), price_cents, reorder, rx, controlled)?;
            if let Some(code) = barcode.as_deref() { db::set_medicine_barcode(conn, id, Some(code))?; }
            audit(conn, ctx, &me, "medicine.add", &format!("medicine #{id}: {name}"));
            created(json!({ "id": id, "name": name, "generic": generic, "category": category, "barcode": barcode,
                "price_cents": price_cents, "reorder_level": reorder, "rx": rx || controlled, "controlled": controlled }))
        }
        (Method::Get, ["medicines"]) => {
            need(conn, ctx, &me, Role::Assistant, "medicines")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let rows = db::list_medicines(conn, Some(br), q.get("q").map(String::as_str).filter(|s| !s.is_empty()), ctx.today)?;
            ok(Value::Array(
                rows.into_iter()
                    .map(|m| {
                        json!({
                            "id": m.id, "name": m.name, "generic": m.generic_name, "category": m.category, "barcode": m.barcode,
                            "price_cents": m.price_cents, "stock": m.in_stock, "reorder_level": m.reorder_level,
                            "type": if m.controlled { "controlled" } else if m.rx { "rx" } else { "otc" },
                        })
                    })
                    .collect(),
            ))
        }
        (Method::Post, ["stock", "write-off-expired"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "stock.write_off")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let removed = db::write_off_expired(conn, br, Some(&me), ctx.today)?;
            let total_units: i64 = removed.iter().map(|e| e.quantity).sum();
            let items: Vec<Value> = removed.iter().map(|e| json!({
                "medicine": e.medicine, "batch": e.batch_no, "expiry": e.expiry, "quantity": e.quantity
            })).collect();
            audit(conn, ctx, &me, "stock.write_off_expired", &format!(
                "{} expired batches, {} units", removed.len(), total_units
            ));
            ok(json!({ "items": items, "batches": removed.len(), "total_units": total_units }))
        }
        (Method::Post, ["stock", "adjust"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "stock.adjust")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let body = read_json(req)?;
            let medicine = text_field(&body, "medicine", 160)?.ok_or_else(|| ApiError::bad("medicine is required"))?;
            let batch = text_field(&body, "batch", 100)?.ok_or_else(|| ApiError::bad("batch number is required"))?;
            let delta = body.get("delta").and_then(Value::as_i64)
                .filter(|n| (-1_000_000..=1_000_000).contains(n) && *n != 0)
                .ok_or_else(|| ApiError::bad("adjustment must be a non-zero quantity between -1000000 and 1000000"))?;
            let reason = text_field(&body, "reason", 300)?.ok_or_else(|| ApiError::bad("a reason is required for stock adjustments"))?;
            let quantity = db::adjust_stock(conn, br, Some(&me), &medicine, &batch, delta, &reason, ctx.today)?;
            audit(conn, ctx, &me, "stock.adjust", &format!("{medicine} batch {batch}: {delta:+} ({reason}); {quantity} remaining"));
            ok(json!({ "medicine": medicine, "batch": batch, "delta": delta, "quantity": quantity, "reason": reason }))
        }
        (Method::Post, ["stock", "count"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "stock.count")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let body = read_json(req)?;
            let medicine = text_field(&body, "medicine", 160)?.ok_or_else(|| ApiError::bad("medicine is required"))?;
            let batch = text_field(&body, "batch", 100)?.ok_or_else(|| ApiError::bad("batch number is required"))?;
            let counted = body.get("counted").and_then(Value::as_i64)
                .filter(|n| (0..=1_000_000).contains(n))
                .ok_or_else(|| ApiError::bad("counted quantity must be between 0 and 1000000"))?;
            let note = text_field(&body, "note", 300)?.unwrap_or_default();
            let result = db::count_stock(conn, br, Some(&me), &medicine, &batch, counted, &note, ctx.today)?;
            audit(conn, ctx, &me, "stock.count", &format!("{medicine} batch {batch}: {} -> {counted}", result.system_qty));
            ok(json!({ "system_qty": result.system_qty, "counted": result.counted,
                "delta": result.delta, "unexplained": result.unexplained }))
        }
        (Method::Get, ["stock"]) => {
            need(conn, ctx, &me, Role::Assistant, "stock")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let rows = db::list_batches(conn, Some(br), q.get("q").map(String::as_str).filter(|s| !s.is_empty()))?;
            let today = ctx.today.to_string();
            ok(Value::Array(
                rows.into_iter()
                    .map(|b| {
                        json!({ "medicine": b.medicine, "batch": b.batch_no, "expiry": b.expiry, "quantity": b.quantity,
                                "expired": b.expiry < today })
                    })
                    .collect(),
            ))
        }
        (Method::Get, ["alerts"]) => {
            need(conn, ctx, &me, Role::Assistant, "alerts")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let days: i64 = q.get("days").and_then(|d| d.parse().ok()).filter(|d| (0..=3650).contains(d)).unwrap_or(90);
            let low = db::low_stock(conn, Some(br), ctx.today)?;
            let soon = db::expiring(conn, Some(br), ctx.today, days, false)?;
            let gone = db::expiring(conn, Some(br), ctx.today, 0, true)?;
            let ex = |v: Vec<db::ExpiryRow>| -> Vec<Value> {
                v.into_iter().map(|e| json!({ "medicine": e.medicine, "batch": e.batch_no, "expiry": e.expiry, "quantity": e.quantity })).collect()
            };
            ok(json!({
                "low_stock": low.into_iter().map(|l| json!({ "branch": l.branch, "medicine": l.name, "in_stock": l.in_stock, "reorder_level": l.reorder_level })).collect::<Vec<_>>(),
                "expiring": ex(soon), "expired": ex(gone), "days": days,
            }))
        }

        (Method::Get, ["customers"]) => {
            need(conn, ctx, &me, Role::Assistant, "customers")?;
            let rows = db::list_customers(conn)?;
            ok(Value::Array(rows.into_iter().map(|(id, name, phone)| json!({ "id": id, "name": name, "phone": phone })).collect()))
        }
        (Method::Post, ["customers"]) => {
            need(conn, ctx, &me, Role::Assistant, "customers.add")?;
            let b = read_json(req)?;
            let name = text_field(&b, "name", 200)?.ok_or_else(|| ApiError::bad("a name is required"))?;
            let phone = text_field(&b, "phone", 50)?;
            let id = db::add_customer(conn, &name, phone.as_deref())?;
            audit(conn, ctx, &me, "customer.add", &format!("customer #{id}"));
            created(json!({ "id": id, "name": name, "phone": phone }))
        }
        (Method::Get, ["customers", id, "allergies"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "customer.allergy_list")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad customer id"))?;
            let rows = safety::list_allergies(conn, id)?;
            audit(conn, ctx, &me, "customer.allergy_list", &format!("customer #{id}"));
            ok(Value::Array(rows.into_iter().map(|a| json!({ "substance": a.substance, "note": a.note, "recorded_at": a.recorded_at })).collect()))
        }
        (Method::Post, ["customers", id, "allergies"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "customer.allergy_add")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad customer id"))?;
            let b = read_json(req)?;
            let sub = text_field(&b, "substance", 100)?.ok_or_else(|| ApiError::bad("a substance is required"))?;
            let note = text_field(&b, "note", 300)?;
            safety::add_allergy(conn, Some(&me), id, &sub, note.as_deref(), ctx.today)?;
            audit(conn, ctx, &me, "customer.allergy_add", &format!("customer #{id} allergy '{sub}'"));
            created(json!({ "ok": true }))
        }
        (Method::Delete, ["customers", id, "allergies", sub]) => {
            need(conn, ctx, &me, Role::Pharmacist, "customer.allergy_remove")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad customer id"))?;
            safety::remove_allergy(conn, id, sub)?;
            audit(conn, ctx, &me, "customer.allergy_remove", &format!("customer #{id} removed '{sub}'"));
            ok(json!({ "ok": true }))
        }

        (Method::Post, ["sales", "check"]) => {
            need(conn, ctx, &me, Role::Assistant, "sale.check")?;
            let b = read_json(req)?;
            let items = parse_items(&b)?;
            let customer = opt_i64(&b, "customer_id")?;
            let names: Vec<String> = items.into_iter().map(|(n, _)| n).collect();
            let w = safety::check_basket(conn, customer, &names, ctx.today)?;
            ok(json!({ "warnings": warnings_json(&w) }))
        }
        (Method::Post, ["sales"]) => {
            need(conn, ctx, &me, Role::Assistant, "sale.new")?;
            let b = read_json(req)?;
            let items = parse_items(&b)?;
            let customer = opt_i64(&b, "customer_id")?;
            let rx = text_field(&b, "rx", 100)?;
            let reason = text_field(&b, "override_reason", 500)?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            match db::create_sale_checked(conn, br, Some(&me), customer, &items, rx.as_deref(), reason.as_deref(), ctx.today) {
                Ok(r) => {
                    let mut detail = format!(
                        "web: sale #{} total {} items [{}]",
                        r.sale_id,
                        db::fmt_money(r.total_cents),
                        items.iter().map(|(n, q)| format!("{n} x{q}")).collect::<Vec<_>>().join(", ")
                    );
                    if let Some(o) = &r.safety_override {
                        detail.push_str(&format!(" SAFETY OVERRIDE: {o}"));
                    }
                    audit(conn, ctx, &me, "sale.new", &detail);
                    created(receipt_json(&r))
                }
                Err(e) => {
                    if let Some(block) = e.downcast_ref::<safety::SafetyBlock>() {
                        audit(conn, ctx, &me, "sale.blocked", &format!("web: {}: {}", me.username, safety::summary(&block.0)));
                    } else if e.to_string().contains("may override safety warnings") {
                        audit(conn, ctx, &me, "auth.denied", &format!("web: attempted safety override: {e}"));
                    }
                    Err(e.into())
                }
            }
        }
        (Method::Get, ["sales"]) => {
            need(conn, ctx, &me, Role::Assistant, "sale.list")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let date = match q.get("date").filter(|s| !s.is_empty()) {
                Some(s) => Some(s.parse::<NaiveDate>().map_err(|_| ApiError::bad("'date' must be a date like 2026-12-31"))?),
                None => Some(ctx.today),
            };
            let rows = db::list_sales(conn, Some(br), date)?;
            ok(Value::Array(
                rows.into_iter()
                    .map(|(id, d, c, t, u)| json!({ "id": id, "date": d, "customer": c, "total_cents": t, "staff": u }))
                    .collect(),
            ))
        }
        (Method::Get, ["sales", id]) => {
            need(conn, ctx, &me, Role::Assistant, "sale.show")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad sale id"))?;
            if me.role < Role::Admin {
                let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
                if db::sale_branch(conn, id)? != br {
                    return Err(ApiError::new(403, "sale was made at another branch"));
                }
            }
            ok(receipt_json(&db::get_receipt(conn, id)?))
        }
        (Method::Post, ["sales", id, "returns"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "sale.return")?;
            let id: i64 = id.parse().map_err(|_| ApiError::bad("bad sale id"))?;
            let b = read_json(req)?;
            let items = parse_items(&b)?;
            let reason = text_field(&b, "reason", 300)?.ok_or_else(|| ApiError::bad("a reason is required"))?;
            let restock = b.get("restock").and_then(Value::as_bool).unwrap_or(false);
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let r = db::return_items(conn, br, Some(&me), id, &items, &reason, restock, ctx.today)?;
            audit(
                conn,
                ctx,
                &me,
                "sale.return",
                &format!("web: return #{} on sale #{} refund {} restock={} reason: {reason}", r.return_id, r.sale_id, db::fmt_money(r.refund_cents), r.restocked),
            );
            created(json!({ "return_id": r.return_id, "sale_id": r.sale_id, "refund_cents": r.refund_cents, "restocked": r.restocked }))
        }

        (Method::Get, ["report", "daily"]) => {
            need(conn, ctx, &me, Role::Pharmacist, "report.daily")?;
            let br = branches::op_branch(conn, Some(&me), bh.as_deref())?;
            let date = date_param(&q, "date", ctx.today)?;
            let r = db::daily_report(conn, Some(br), date, ctx.today)?;
            ok(json!({
                "date": r.date, "sales_count": r.sales_count, "revenue_cents": r.revenue_cents,
                "refunds_cents": r.refunds_cents, "net_revenue_cents": r.revenue_cents - r.refunds_cents,
                "cogs_cents": r.cogs_cents - r.restocked_cost_cents,
                "gross_profit_cents": (r.revenue_cents - r.refunds_cents) - (r.cogs_cents - r.restocked_cost_cents),
                "writeoff_cents": r.writeoff_cents, "inventory_value_cents": r.inventory_value_cents,
                "top_items": r.top_items.into_iter().map(|(n, q)| json!({ "medicine": n, "quantity": q })).collect::<Vec<_>>(),
            }))
        }
        _ => Err(ApiError::new(404, "not found")),
    }
}

/// Enforce a minimum role; refusals are written to the audit log.
fn need(conn: &Connection, ctx: &Ctx, me: &Staff, role: Role, what: &str) -> Result<(), ApiError> {
    staff::require(Some(me), role).map_err(|e| {
        let _ = staff::log(conn, &ctx.at, Some(me), None, "auth.denied", &format!("web: attempted {what}: {e}"));
        ApiError::from(e)
    })
}

fn login(conn: &mut Connection, req: &mut Request, ctx: &Ctx) -> Result<Reply, ApiError> {
    let b = read_json(req)?;
    let user = b.get("username").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let pin = b.get("pin").and_then(Value::as_str).unwrap_or("").to_string();
    if user.is_empty() || pin.is_empty() || user.len() > 64 || pin.len() > 256 {
        return Err(ApiError::bad("username and PIN are required"));
    }
    match staff::authenticate(conn, &user, &pin, ctx.ts) {
        Ok(s) => {
            let token = staff::create_session(conn, s.id, ctx.ts)?;
            audit(conn, ctx, &s, "web.login", "");
            ok(json!({ "token": token, "me": me_json(conn, &s, ctx.today)? }))
        }
        Err(e) => {
            let _ = staff::log(conn, &ctx.at, None, Some(&user), "auth.failed", &format!("web: {e}"));
            std::thread::sleep(Duration::from_millis(400)); // slow down guessing
            Err(ApiError::new(401, e.to_string()))
        }
    }
}
