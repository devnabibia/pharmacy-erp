# Multi-pharmacy architecture

## Isolation model

Each registered pharmacy gets its own SQLite database file. The central registry stores only:
- tenant slug and display name
- database filename
- account status (active, suspended, cancelled)
- subscription plan and timestamps

Medicines, batches, stock movements, sales, customer details, allergies, staff, sessions and audit entries remain inside that pharmacy's database. Tenant slugs are validated before being used to construct filenames; paths are resolved beneath the configured tenant directory.

## Current implementation status

The current feature branch includes:
- registry schema and lookup/list/status helpers
- safe slug and filename validation
- a provisioning helper that creates each tenant's SQLite database and initial administrator
- active-tenant database path resolution that rejects suspended accounts and paths outside the tenant directory
- tenant provisioning helper that creates a fresh pharmacy database and its first admin
- CLI control-plane commands to initialise the registry, provision pharmacies, list accounts, suspend/reactivate/cancel accounts, update plan metadata, and back up the registry plus every tenant
- active-tenant path resolution and suspension checks
- unit tests for slug validation, duplicate registration, independent database files, provisioning, suspended accounts, inventory isolation, and tenant-bound session lookup
- CI workflow for Rust tests
- optional tenant-aware web routing: `--registry` and `--tenant-root` resolve `/p/{slug}/` requests to that pharmacy's isolated database for every request
- tenant-specific browser token and branch storage, with API calls scoped to the pharmacy URL
- a protected `/control/` Super Admin console using the separate operator database, with audited tenant listing, status changes and plan metadata updates
- relative static asset paths so the web app loads below `/p/{slug}/`

The CLI control-plane is an operator tool, not a public signup endpoint. Example commands (PowerShell):

```sh
pharmacy --db ./registry.sqlite3 tenant init
$env:PHARMACY_ADMIN_PIN = "choose-a-unique-six-character-or-longer-pin"
pharmacy --db ./registry.sqlite3 tenant provision green-pharmacy --name "Green Pharmacy" --root ./tenants --admin-username owner --admin-name "Pharmacy Owner"
Remove-Item Env:PHARMACY_ADMIN_PIN
pharmacy --db ./registry.sqlite3 tenant list
pharmacy --db ./registry.sqlite3 tenant status green-pharmacy suspended
pharmacy --db ./registry.sqlite3 tenant status green-pharmacy active
pharmacy --db ./registry.sqlite3 tenant plan green-pharmacy starter
```

Keep the registry database and tenant directory private to the operator. Never expose these commands or their registry path to an untrusted user. To serve tenant URLs, create a separate operator database and admin, then start the server with both tenant options:

```powershell
pharmacy --db .\operator.sqlite3 staff add operator --name "Nabibia Operator" --role admin --new-pin "use-a-unique-long-pin"
pharmacy --db .\operator.sqlite3 serve --bind 0.0.0.0:8080 --allow-remote --registry .\registry.sqlite3 --tenant-root .\tenants
```

A pharmacy provisioned as `green-pharmacy` opens at `http://localhost:8080/p/green-pharmacy/` (keep the trailing slash so relative assets resolve correctly). Every request resolves the active registry record and opens that tenant's database; login and session lookup therefore occur only inside that pharmacy database. The legacy single-database route remains available when tenant options are omitted.

This is not yet a complete commercial SaaS release. Public self-service signup, payment collection and automatic subscription enforcement, tenant-level rate limits, production hosting with durable storage, and migration of the current demo remain outstanding. Admin-assisted PIN reset is available; self-service email/phone recovery is not. Tenant backup and non-overwriting restore commands are implemented and covered by a round-trip test. The tenant server currently opens the tenant database for each request; production load testing and connection-pool tuning are required.

## Production requirements

Do not deploy customer data to Render's ephemeral filesystem. The current demo uses `/tmp/pharmacy.db`, which can be lost when the service restarts or redeploys. A production tenant directory must be on durable storage with tested backups, restore procedures, encryption, access controls and monitoring. The existing app uses SQLite; moving to a managed PostgreSQL service would require a deliberate data-layer migration rather than simply changing an environment variable.

## Safe rollout plan

1. Finish request routing so every tenant request resolves an active registry entry before opening that tenant database.
2. Bind login sessions to the tenant database and reject tokens on every other tenant.
3. Add onboarding that validates the pharmacy and creates its first administrator atomically.
4. Harden and test the Super Admin-only tenant status and plan management API and console, with audit logging.
5. Add automated cross-tenant isolation tests for medicines, sales, customers, allergies, staff and sessions.
6. Back up the existing demo database and migrate it into a named tenant only after verification.
7. Deploy to durable storage, run restore tests, and only then onboard paying pharmacies.

Never use the current single-pharmacy demo database as the shared registry or expose the tenant provisioning helper as an unauthenticated public endpoint.


## Super Admin web console

When the server is started with both `--registry` and `--tenant-root`, the platform operator console is available at `/control/`. It authenticates against the separate operator database (not any pharmacy database). Sign in with an operator staff account whose role is `admin`.

The console can:
- provision a pharmacy with a unique URL slug, separate database and first administrator
- list pharmacy names, slugs, account statuses and plan metadata
- activate, suspend or cancel an account
- change plan metadata between trial, starter, business and enterprise

All tenant-management API calls require an authenticated operator admin session and write an audit event to the operator database. The browser stores only the short-lived bearer token in session storage; sign out ends the server-side session. Do not create ordinary pharmacy staff accounts in the operator database.

The console changes status and plan metadata and can provision pharmacies. **It does not collect payments, enforce feature quotas, or create public signups.** Plan names are not a billing integration. Provision pharmacies only after verifying the customer and setting up a unique first-admin PIN. The pharmacy web app also provides an admin-only Staff screen for resetting a staff member's PIN after identity verification; a reset revokes all of that staff member's sessions. There is no email/phone-based self-service recovery flow.

Example operator startup:

```powershell
pharmacy --db .\\operator.sqlite3 serve --bind 0.0.0.0:8080 --allow-remote --registry .\\registry.sqlite3 --tenant-root .\\tenants
```

Open `https://your-domain.example/control/` behind a TLS reverse proxy. Never expose the HTTP listener directly to the public internet. Use a strong, unique operator PIN and restrict access to the console at the proxy or VPN layer as an additional safeguard.


## Tenant backups

Back up the registry and every pharmacy database (including suspended/cancelled accounts) as one verified set. The output directory must be new and must be outside the tenant directory:

```powershell
pharmacy --db .\\registry.sqlite3 tenant backup --root .\\tenants --out D:\\pharmacy-backups\\backup-2026-12-21
```

The command:
- refuses to overwrite an existing backup directory
- copies the registry and each tenant database using SQLite's consistent online snapshot operation
- runs SQLite integrity checks on the registry and tenant copies
- verifies each tenant's tamper-evident audit chain and reports the result
- creates private files on Unix systems

A backup is not complete disaster recovery until it is copied off the application host, encrypted at rest and in transit, retained according to policy, and periodically restored into a separate test environment. Treat the files as highly sensitive: they contain patient/customer information and password/PIN hashes. Do not put backups in a public web directory or commit them to Git.

Restore a backup set into **new** locations only (both target paths must not already exist; their parent directories must exist):

```powershell
pharmacy --db .\\registry.sqlite3 tenant restore --from D:\\pharmacy-backups\\backup-2026-12-21 --registry-out .\\restore-test\\registry.sqlite3 --root-out .\\restore-test\\tenants
```

The restore command verifies the source registry and every tenant database before copying, refuses to overwrite either destination, then verifies the restored SQLite files and audit chains. After restoring, test the tenant login and business workflows in an isolated environment before changing DNS or production traffic.

## Staff PIN reset

A pharmacy administrator can open the **Staff** tab, enter a new temporary PIN for a staff account, and reset it. Verify the staff member's identity using your business's approved process before doing so. The reset ends all active sessions for that account. Deliver the new PIN through a separate secure channel; do not send it in ordinary email or public chat. A user who has forgotten the PIN cannot reset it themselves without an administrator. The CLI alternative is `pharmacy staff set-pin USERNAME` after signing in as an admin.
