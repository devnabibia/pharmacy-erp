# Nabibia Pharmacy ERP

Standalone retail pharmacy management SaaS by Nabibia Systems. See the [retail SaaS roadmap](docs/RETAIL_SAAS_ROADMAP.md) for the delivery plan.

# Pharmacy Management System (Rust)

A single-binary, SQLite-backed system for running one or several pharmacies, from a command line
**and** from a browser at the counter. It can run locally or be hosted; no external database is required.

See the [production readiness checklist](docs/PRODUCTION_READINESS.md) before using real pharmacy or patient records. The free Render demo is for demonstration only because its filesystem is temporary.

## What it does
- **Stock** by batch with expiry dates; sales draw the earliest-expiring stock first and never sell expired stock
- **Stock ledger**: an append-only record of every unit that comes in or goes out, with running balances, stock-takes, and a check that it explains what is on the shelf
- **Sales** that are all-or-nothing, with printable 80 mm thermal receipts; prescription-only and **controlled substances** (pharmacist-only, registered customer, and a register with running balances)
- **Returns and refunds**, stock write-offs, expiry alerts, low-stock alerts
- **Safety checks** at sale time: patient allergies and drug-interaction rules (you supply the rules, see below)
- **Purchase orders**: reorder suggestions from sales speed, auto-drafted per supplier, partial deliveries
- **Supplier invoices and payments**, with a check against what was actually received and a payables ageing report
- **Multiple branches**: separate stock and sales per branch, stock transfers, per-branch or combined reports
- **Staff accounts** (assistant / pharmacist / admin), lockout after failed logins, and a **tamper-evident audit log**; PINs use salted PBKDF2-HMAC-SHA256 and legacy hashes upgrade on successful login
- **CSV export**, per-customer purchase history, and verified **backups**
- **Web interface and REST API** with the same accounts, roles and rules
- Money is stored as whole cents; existing databases upgrade themselves when opened

## Build and run
    cargo build --release
    ./target/release/pharmacy --help                 # every command has --help
    ./target/release/pharmacy --db shop.db medicine list

The database is `./pharmacy.db` unless you pass `--db` or set `PHARMACY_DB`. Dates default to today; `--today
YYYY-MM-DD` overrides it (for testing or back-dated entry).

## Using it on Windows
Everything works on Windows (built and run there with Rust's MSVC toolchain). In PowerShell, from the project folder:

    cargo build --release
    .\target\release\pharmacy.exe --help          # running it with no command just prints this help (exit code 2 is normal)

    # first run: no accounts yet, so access is open. Create the first admin (you are prompted for a PIN):
    .\target\release\pharmacy.exe staff add grace --name "Grace Admin" --role admin

    # then sign in for the rest of this window (you are prompted for the PIN each time if PHARMACY_PIN is not set):
    $env:PHARMACY_USER = "grace"
    .\target\release\pharmacy.exe medicine add "Paracetamol 500mg" --price 5 --reorder 20
    .\target\release\pharmacy.exe serve           # then open http://127.0.0.1:8080/ in a browser

With `cargo run`, put the program's own arguments after `--`, e.g. `cargo run -- medicine list`. The database is
`pharmacy.db` in whatever folder you run it from (use `--db C:\path\shop.db` to choose). Press Ctrl-C to stop the server.

Windows notes: on Unix, exports and backups are created readable only by their owner; **Windows does not get that
automatic protection**, so keep the database, backups and CSV files in a folder only the pharmacy's accounts can open,
and turn on BitLocker (or similar) disk encryption. The `tests/e2e` scripts need a bash shell (Git Bash or WSL);
`cargo test` runs anywhere.

## Quick tour
    pharmacy supplier add "MediSupply Ltd" --phone 0700111222
    pharmacy medicine add "Paracetamol 500mg" --price 5 --category Analgesic --reorder 20
    pharmacy medicine add "Amoxicillin 500mg" --price 15.50 --rx
    pharmacy stock receive "Paracetamol 500mg" --batch P-101 --expiry 2027-01-15 --qty 30 --cost 2.50 --supplier "MediSupply Ltd"
    pharmacy customer add "Achieng Otieno" --phone 0711000111
    pharmacy sale new --customer 1 --rx RX-0042 --item "Paracetamol 500mg:5" --item "Amoxicillin 500mg:2"
    pharmacy alerts --days 60
    pharmacy report daily

## Staff accounts and roles
Until the first account exists the system is in *setup mode* (open access, so older databases keep working).
Create an admin to switch access control on:

    pharmacy staff add grace --name "Grace Admin" --role admin       # prompts for a PIN
    export PHARMACY_USER=grace                                       # then you are prompted for the PIN
    pharmacy staff add phil --name "Phil Pharmacist" --role pharmacist --works-at MAIN
    pharmacy staff add amy  --name "Amy Assistant"  --role assistant  --works-at MAIN

| Role       | Can do |
|------------|--------|
| assistant  | Look things up, add customers, ring up ordinary sales, view alerts |
| pharmacist | Everything above, plus medicine registration, controlled substances, receiving and physical stock counts, returns and refunds, reports, purchase orders, invoice entry, allergies, interaction rules, exports, customer history |
| admin      | Everything, plus staff, branches, paying/voiding invoices, importing/removing interaction rules, audit log, backups, the web server |

Credentials: `--user`/`--pin` or `PHARMACY_USER`/`PHARMACY_PIN`; if the PIN is omitted at a terminal you are
prompted with hidden input (safest: command-line arguments are visible to other users on the machine).
Five wrong PINs lock an account for 15 minutes (`staff unlock` clears it); the last active admin can never be
demoted or deactivated.

    pharmacy audit --by amy --from 2026-12-01      # who did what, when (admin)
    pharmacy audit --verify                        # detects edited or deleted log entries (admin)
    pharmacy report by-staff                       # sales and refunds per person

**What accounts do and do not protect.** They give *accountability* and stop casual misuse. PINs are stored
salted and hashed with PBKDF2-HMAC-SHA256 (600,000 iterations in production builds), with lockout. Legacy hashes are upgraded after a successful login. Anyone who can read or write the `.db`
file directly bypasses the program: protect the file and the computer (disk encryption, OS permissions). The audit
chain detects edits/deletions *within* the log but not removal of the very latest entries, so keep periodic
off-machine backups.

## Branches
Medicines, suppliers and customers are shared; **stock, sales and purchase orders belong to a branch**. An existing
database becomes a single branch called MAIN. Nothing changes for a one-branch pharmacy.

    pharmacy branch add ELD --name "Eldoret Town"                      # admin
    pharmacy staff set-branch esther ELD                               # or: staff add ... --works-at ELD
    pharmacy stock transfer "Amoxicillin 500mg" --batch A-1 --qty 10 --to ELD   # from your branch
    pharmacy report daily --all-branches                               # admin: combined; default is your branch
    pharmacy --branch ELD stock list                                   # admins may act at any branch

People work only at their assigned branch (admins pick with `--branch`, or `PHARMACY_BRANCH`). A sale's return,
stock adjustments and order receipts must happen at the branch they belong to. A branch can only be closed once it
holds no stock and has no active staff.

Reorder levels: each medicine has a default level; any branch can override it for itself. Alerts, the medicine list and
reorder suggestions use the level that applies at that branch, and the combined (`--all-branches`) low-stock view judges
each branch against its own level.

    pharmacy medicine reorder "Paracetamol 500mg" --level 60               # for your branch (pharmacist)
    pharmacy medicine reorder "Paracetamol 500mg" --level 15 --default     # the default for everyone else (admin)
    pharmacy medicine reorder "Paracetamol 500mg" --clear                  # your branch follows the default again

## Stock ledger and the controlled-substance register
Every change to a quantity on the shelf (receipt, sale, return, adjustment, write-off, transfer, stock-take) writes a row
to an **append-only ledger**: the database refuses to edit or delete it. Each row records who, when, why and which
sale/return/transfer it belongs to. A return that is *not* put back on the shelf is recorded too (as a zero-quantity
"return (not restocked)"), because a register must show it.

    pharmacy report controlled [--from D --to D]    # pharmacist: every movement of controlled medicines, with a running
                                                    # balance per branch and medicine, patient, prescription and staff
    pharmacy stock count "Morphine 10mg" --batch M-1 --counted 15 --note "monthly count"   # a physical stock-take
    pharmacy stock verify                           # does the ledger explain every unit on the shelf? (exit code 1 if not)
    pharmacy export movements                       # the whole ledger as CSV; `export controlled` for the register

- `stock verify` catches stock that changed **outside the program**: a database edited directly, a batch inserted behind its
  back. It shows the batch and the unexplained gap, and writes `stock.verify_failed` to the audit log. After investigating,
  record a `stock count`: it corrects the shelf *and* reconciles the ledger, noting the unexplained difference.
- Databases from before the ledger get one **opening balance** per batch, once, at the first start, so the ledger explains
  the shelf from that day. History before that day was never recorded and cannot be reconstructed.
- Limits: it proves the records are internally consistent and flags changes made outside the program. It cannot tell
  you the shelf is right unless you count it, which is what `stock count` is for. Someone who edits the database *and*
  rewrites the ledger can defeat it (the audit log's hash chain is a second witness; keep off-machine backups). Witnessed
  destruction of expired controlled stock, and any statutory register format, are for you to check against local rules.

## Safety checks: allergies and drug interactions
**This program contains no medical knowledge.** It compares what *your pharmacy has recorded* against what is being
dispensed. If you load no interaction rules, no interaction is ever flagged. Use a source you trust and keep it
current; this is an aid to a pharmacist, never a replacement.

    pharmacy customer allergy add 12 penicillin --note "rash, 2024"     # pharmacist
    pharmacy interaction add warfarin aspirin --severity major --note "..."
    pharmacy interaction import rules.csv       # admin; header: substance_a,substance_b,severity,note; all-or-nothing
    pharmacy sale check --customer 12 --item "Amoxicillin 500mg:1"      # dry run
    pharmacy sale new --customer 12 --item "..." --override-reason "Prescriber confirmed"   # pharmacist only

- Every sale is checked against the customer's allergies, interactions **within the basket**, and interactions with
  medicines dispensed to that customer in the **last 30 days** (a rough stand-in for current medication).
- A warning **stops the sale**. Only a pharmacist or admin can proceed, with a written reason that is stored on the
  receipt and in the audit log. Assistants cannot override. Blocked and refused attempts are logged too.
- Matching is plain text: a substance matches a medicine's generic name, brand name (strengths and forms like "500mg
  tablets" removed), a single word of those, or its **category**. Class-level allergies such as "penicillin" therefore
  only work if the medicine's category or generic name says so; otherwise record the specific substances.
- Walk-in sales (no customer) cannot be checked against allergies or history; the program says so.

## Purchasing and supplier invoices
    pharmacy po suggest                          # what to buy, from stock levels and recent sales
    pharmacy po auto-draft [--default-supplier "Kisumu Wholesale"]   # one draft per supplier; never duplicates
    pharmacy po add 3 "Amoxicillin 500mg" --qty 40 --cost 9.20 ; pharmacy po send 3
    pharmacy po receive 3 --line "Amoxicillin 500mg:25:AMX-900:2028-03-31"   # name:qty:batch:expiry; partial is fine
    pharmacy invoice add "Kisumu Wholesale" KW-2201 --amount 368.00 --due 2027-01-18 --po 3
    pharmacy invoice pay 1 --amount 100 --method mobile --reference QJK81XZ      # admin
    pharmacy invoice list --unpaid ; pharmacy invoice aging                      # aging: admin

Suggestions: an item qualifies when unexpired stock **plus what is on order or in a draft** is at or below its reorder
level; the target is the larger of twice the reorder level and `--cover-days` of demand at the recent rate (net of
returns). Lead times and minimum order sizes are not modelled. Unsent drafts count as "on order", so send or cancel
them. Invoices linked to an order warn when the invoiced total exceeds the value received. Overpaying is refused.

## Exports, history and backups
    pharmacy export sales --from 2026-12-01 --to 2026-12-31 --out december.csv      # also: stock, controlled, audit, invoices
    pharmacy customer history 12
    pharmacy backup /safe/place/pharmacy-2026-12-19.db      # admin; never overwrites; verified on the spot

CSV files are UTF-8 with a BOM (Excel-friendly), private to your user on Unix, never overwritten without `--force`,
and text that starts with `=`, `+`, `-` or `@` is prefixed with `'` so a spreadsheet cannot run it as a formula. A
backup is a consistent copy that is safe to take while the program is in use; **to restore, point `--db` at it or
copy it over `pharmacy.db`**. It contains patient data and PIN hashes: keep it encrypted and off this machine.
On Unix, backup files are owner-only (0600).

For the multi-pharmacy registry deployment, back up the registry and every tenant together:
```sh
pharmacy --db /var/lib/pharmacy/registry.sqlite3 tenant backup \
  --root /var/lib/pharmacy/tenants --out /mnt/secure-backups/pharmacy-2026-12-22
```
The destination directory must be new. On Unix it is restricted to the owner (0700), and its SQLite files
are owner-only (0600). The command verifies SQLite integrity, foreign-key consistency and each tenant's audit
chain. Copy the complete backup directory to encrypted off-host storage; the application does not encrypt or
schedule off-host copies automatically.

Restore only into new, empty paths (their parent directories must already exist):
```sh
pharmacy --db /var/lib/pharmacy/registry.sqlite3 tenant restore \
  --from /mnt/secure-backups/pharmacy-2026-12-22 \
  --registry-out /var/lib/pharmacy-restored/registry.sqlite3 \
  --root-out /var/lib/pharmacy-restored/tenants
```
The restore refuses to overwrite existing destinations and verifies the restored databases and audit chains.
Test the restored system separately before directing live traffic to it.

## Render deployment (disk-backed)

The repository includes a Render Blueprint (`render.yaml`) and startup script (`scripts/render-start.sh`).
They configure a Rust web service in Singapore with a persistent `/var/data` disk for the control database,
tenant registry and tenant databases. The service health check is `/api/health`, and deploys wait for GitHub
checks to pass.

**This is not a free Render deployment.** Render only supports persistent disks on paid web services. The
Blueprint uses the smallest paid web compute plan and a 10 GB persistent disk. A disk-backed service is
single-instance and redeploys briefly interrupt traffic; it cannot autoscale or use zero-downtime deploys.
Do not remove the disk or move any of the database paths outside `/var/data`.

When creating the Blueprint, supply these manual environment values in Render:
- `PHARMACY_USER`: the platform administrator username.
- `PHARMACY_PIN`: the platform administrator PIN. Keep it secret.
- `PHARMACY_ADMIN_NAME`: the administrator's display name (used only when the control database is first created).

On first start, the script creates the initial platform administrator and tenant registry. On later starts it
authenticates that administrator instead of resetting credentials. If you change this account's PIN in the
application, update `PHARMACY_PIN` in Render before the next restart, or startup will stop safely rather than
silently changing the PIN. The registry and tenant files are all stored under the persistent disk.

The Blueprint is configuration only. It has not been connected to a Render workspace, synced, approved or deployed.
Review the service and disk costs before approving a first sync. Keep verified backups encrypted and off-host;
Render disk snapshots are not a substitute for application-consistent SQLite backup and restore.

## Web interface and REST API
    pharmacy serve                       # admin; http://127.0.0.1:8080/
    pharmacy serve --bind 127.0.0.1:9000 --workers 4

A counter screen for selling (with live allergy/interaction warnings, pharmacist override, keyboard-wedge barcode scanning and printable receipts), medicine catalogue,
batch stock, physical stock counts, manual adjustments and alerts with pharmacist-only expired-stock write-offs, customers and allergies, sales with returns, purchasing, supplier invoices
and payments, and the daily report. Staff creation, PIN recovery, branch lifecycle management, an admin-managed pharmacy receipt profile, and an admin audit-log viewer with hash-chain verification are available in the browser. CSV exports and backups remain command-line operations. It uses
the same accounts, roles, branch rules, lockout and audit log as the CLI, and enforces them **on the server**, not in the page.

**Security.** There is no TLS in the program.
- It listens on **localhost only**; any other address is refused unless you pass `--allow-remote`. To reach it from
  other machines, put a TLS-terminating reverse proxy in front (and add the name it forwards with `--allowed-host`),
  or use a trusted VPN. Without TLS, PINs and patient data cross the network in clear text.
- Sessions use a random token sent as a `Bearer` header (never a cookie, so other sites cannot ride a login). Only a
  hash of it is stored; sessions end after 30 minutes idle or 12 hours, on logout, deactivation or PIN change; role
  and branch changes apply on the very next request.
- `Host` headers are checked (blocks DNS-rebinding), no CORS headers are sent, a strict Content-Security-Policy is
  set, the page never uses `innerHTML`, request bodies are capped at 1 MB, and failed logins are slowed and locked.
- It is a small single-purpose server. It does not defend against slow-client attacks on its own; a reverse proxy
  does.

REST endpoints (JSON; send `Authorization: Bearer <token>`; admins without a branch add `X-Branch: CODE`):

| Method and path | Role | Purpose |
|---|---|---|
| `POST /api/login` `{username,pin}` | none | returns `{token, me}` |
| `POST /api/logout`, `GET /api/me` | any | end session / who am I (includes today's date and open branches) |
| `GET/POST /api/branches`, `POST /api/branches/:code/close`, `POST .../open` | admin | list, create, close and reopen branches; closing checks for remaining stock and active staff |
| `GET /api/pharmacy/profile`, `PUT /api/pharmacy/profile` | any / admin | read receipt identity; admins update the pharmacy name, address, contacts, KRA PIN, licence and footer |
| `GET/POST /api/staff`, `POST /api/staff/:username/pin` | admin | list staff, create accounts with a temporary PIN, and reset PINs (revokes sessions) |
| `GET /api/medicines?q=`, `GET /api/stock?q=`, `GET /api/alerts?days=` | assistant | catalogue and stock at your branch |
| `POST /api/medicines` `{name,price,reorder_level,generic?,category?,barcode?,rx?,controlled?}` | pharmacist | register a medicine |
| `POST /api/stock/count` `{medicine,batch,counted,note?}` | pharmacist | record a physical count and reconcile the ledger |
| `POST /api/stock/adjust` `{medicine,batch,delta,reason}` | pharmacist | record a reasoned positive or negative batch adjustment |
| `POST /api/stock/write-off-expired` `{}` | pharmacist | remove all expired batches at the selected branch; records every write-off in the stock ledger |
| `GET/POST /api/customers` | assistant | list / add |
| `GET/POST /api/customers/:id/allergies`, `DELETE .../allergies/:substance` | pharmacist | allergy records |
| `POST /api/sales/check` `{customer_id?,items:[{medicine,qty}]}` | assistant | warnings without selling |
| `POST /api/sales` `{customer_id?,rx?,items,override_reason?}` | assistant | sell; **409 with `warnings`** if stopped |
| `GET /api/sales?date=`, `GET /api/sales/:id` | assistant | history and receipts |
| `POST /api/sales/:id/returns` `{items,reason,restock?}` | pharmacist | refund |
| `GET/POST /api/suppliers`, `GET/POST /api/purchase-orders` | pharmacist | supplier directory and purchase orders |
| `POST /api/purchase-orders/:id/receive`, `GET/POST /api/supplier-invoices` | pharmacist | batch receipt and invoice entry |
| `POST /api/supplier-invoices/:id/payments`, `POST .../void` | admin | supplier payment and invoice void |
| `GET /api/report/daily?date=` | pharmacist | daily figures |

## Tests
    cargo test                                      # unit and integration tests (in-memory SQLite)
    cargo build --release && tests/e2e/run.sh       # CLI and API checks on a freshly seeded database
    (cd tests/e2e && npm install) && tests/e2e/run.sh   # also drives the browser UI in jsdom

The end-to-end suite builds its own fixture (two branches, four staff, stock, an allergic customer) and covers
authentication, lockout, session expiry, role and branch enforcement, safety blocks and overrides, controlled
substances and the stock ledger (including edits behind the program's back), returns, medicine registration, physical stock counts, purchasing and invoices,
exports and backups, audit-log tamper detection, hostile input
(SQL-looking text, script injection, oversized and malformed bodies, a forged `Host`), and that the page shows
hostile data as inert text. Each check that found a real bug during development is kept as a regression test.

## Layout
- `src/db.rs` schema, upgrades, stock, sales, returns, reports
- `src/branches.rs` branches and stock transfers; `src/orders.rs` purchase orders; `src/payables.rs` invoices
- `src/safety.rs` allergies and interaction rules; `src/staff.rs` accounts, sessions, roles, audit log
- `src/export.rs` CSV, history, backups; `src/server.rs` + `web/` the web interface and API; `src/main.rs` the CLI
- `tests/e2e/` end-to-end suite (`seed.sh` fixture, `clitest.sh`, `apitest.sh`, `ui.js`, `run.sh`)

Note: `Cargo.toml` and `Cargo.lock` pin dependency versions so the project builds on older toolchains (tested with
Rust 1.75). On a current toolchain you can relax the pins.
