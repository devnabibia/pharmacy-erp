# Retail Pharmacy SaaS roadmap

This repository is the standalone retail-pharmacy product from Nabibia Systems. It is separate from HMIS.

## Product scope

Designed for independent chemists and retail pharmacies, including operators with multiple branches.

- Counter POS with barcode-scanner support and printable receipts
- Medicine catalogue, batch-level stock, expiry tracking and stock ledger
- Supplier records, purchase orders, goods receiving, invoices and payments
- Customer records and prescription references
- Pharmacist safety checks, controlled-medicine register and audited overrides
- Returns, refunds, stock adjustments and write-offs
- Staff roles, branch permissions, audit history and business reports
- Isolated pharmacy accounts with a platform-operator control plane

## Current repository baseline

- Backend: Rust.
- Persistence: SQLite, with a separate database per pharmacy tenant and a central metadata-only registry.
- Browser client: currently plain JavaScript and CSS embedded by the Rust server; it is not yet a TypeScript frontend.
- Tenant provisioning and suspension are operator-controlled. Public self-service signup, payment collection and automated subscription enforcement are not complete.
- The existing feature set includes POS, stock batches, purchase workflows, supplier payables, staff roles, branches, receipts, audit trails, tenant isolation and backup/restore commands.

## Delivery sequence

### 1. Stabilise the current retail workflows
- Run the full Rust test suite and browser/API end-to-end tests.
- Verify login, role permissions, tenant URL routing and branch scoping.
- Exercise sale, refund, stock receipt, expiry write-off, supplier invoice and backup/restore workflows.
- Fix any regressions before changing persistence or the UI.

### 2. TypeScript frontend
- Migrate the browser application to TypeScript incrementally while preserving the existing REST API and Rust business rules.
- Add typed API contracts for staff, medicines, batches, sales, suppliers, purchase orders, branches and reports.
- Keep the POS fast and keyboard-friendly; retain barcode scanner and 80 mm receipt workflows.
- Keep navigation compact and grouped, with navy, teal and light neutral surfaces.

### 3. Commercial SaaS onboarding
- Add a public registration/onboarding flow with pharmacy identity and owner account creation.
- Validate unique pharmacy slugs and provision each tenant atomically.
- Add trial/plan lifecycle, subscription status enforcement and operator audit events.
- Integrate a payment provider only after the plan and reconciliation rules are defined.

### 4. Production data and hosting
- The current SQLite-per-tenant design requires durable persistent storage for the registry and every tenant database.
- A disposable filesystem is not acceptable for live pharmacy records. A persistent Railway volume or another durable storage design must be provisioned and tested before production.
- If moving to PostgreSQL/Neon, implement and test an explicit data-layer migration; changing a connection string is not sufficient.
- Add encrypted off-host backups, scheduled backup verification, restore drills, monitoring and documented recovery procedures.

### 5. Pilot and compliance gate
- Validate workflows with a qualified Kenyan pharmacist and review applicable Pharmacy and Poisons Board, controlled-medicine, tax and data-protection requirements.
- Confirm statutory register formats and retention obligations rather than treating the application's audit ledger as regulatory certification.
- Test actual counter hardware, barcode scanners, printers, permissions and recovery before onboarding live customers.

## Release rule

A successful build or demo deployment is not approval to store real patient or pharmacy records. Do not onboard live pharmacies until durable storage, backup/restore, HTTPS, security review, pharmacist workflow validation and local compliance review are evidenced.
