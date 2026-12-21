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
- CLI control-plane commands to initialise the registry, provision pharmacies, list accounts, suspend/reactivate/cancel accounts, and update plan metadata
- active-tenant path resolution and suspension checks
- unit tests for slug validation, duplicate registration, independent database files, provisioning, suspended accounts, inventory isolation, and tenant-bound session lookup
- CI workflow for Rust tests

The CLI control-plane is an operator tool, not a public signup endpoint. Example commands (use a dedicated registry path with `--db`):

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

Keep the registry database and tenant directory private to the operator. Never expose these commands or their registry path to an untrusted user. This is a foundation, not a completed multi-tenant web product. The existing web server still opens one configured database and has not yet been changed to resolve tenant slugs per request. Public pharmacy signup, tenant-specific login routing, Super Admin screens, billing/subscription enforcement, password/PIN recovery and migration of the existing demo are still outstanding.

## Production requirements

Do not deploy customer data to Render's ephemeral filesystem. The current demo uses `/tmp/pharmacy.db`, which can be lost when the service restarts or redeploys. A production tenant directory must be on durable storage with tested backups, restore procedures, encryption, access controls and monitoring. The existing app uses SQLite; moving to a managed PostgreSQL service would require a deliberate data-layer migration rather than simply changing an environment variable.

## Safe rollout plan

1. Finish request routing so every tenant request resolves an active registry entry before opening that tenant database.
2. Bind login sessions to the tenant database and reject tokens on every other tenant.
3. Add onboarding that validates the pharmacy and creates its first administrator atomically.
4. Add Super Admin-only tenant status and plan management, with audit logging.
5. Add automated cross-tenant isolation tests for medicines, sales, customers, allergies, staff and sessions.
6. Back up the existing demo database and migrate it into a named tenant only after verification.
7. Deploy to durable storage, run restore tests, and only then onboard paying pharmacies.

Never use the current single-pharmacy demo database as the shared registry or expose the tenant provisioning helper as an unauthenticated public endpoint.
