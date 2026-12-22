# Production readiness checklist

This checklist separates a verified application build from a safe live pharmacy deployment. A passing CI run does not, by itself, make the system ready for real patient or pharmacy records.

## Current engineering verification

The development branch is tested by GitHub Actions. The suite covers Rust tests, a release build, CLI/API/browser end-to-end workflows, and JavaScript syntax checks. The latest verified run is linked from the pull request.

## Hosting and durable data

- [ ] Do not use the free Render demo for real records. Its filesystem is temporary and can be replaced when the service restarts or redeploys.
- [ ] Select a host and storage plan with durable persistent storage for the SQLite database, tenant registry, and tenant database directory. The included Render Blueprint requires a paid web service and persistent disk; free Render web services cannot attach one. Mount storage at a stable path and configure the service to use it.
- [ ] Confirm the database, registry, and tenant files all live on durable storage, not the service's ephemeral working directory.
- [ ] Confirm the service starts successfully after a full restart and can read every existing tenant.
- [ ] Configure HTTPS at the public edge. Never expose the application directly over plain HTTP on an untrusted network.
- [ ] Configure a health check at `/api/health` and verify it after deploys.
- [ ] Keep the admin PIN and all other secrets in the host's secret environment-variable store. Never commit secrets or paste them into logs. If using the included Render startup script, keep `PHARMACY_PIN` synchronized when the platform admin PIN changes.
- [ ] Restrict administrative access and use separate named accounts for each staff member.

## Backup and recovery

- [ ] Schedule verified backups of the tenant registry and every pharmacy database.
- [ ] Copy backups off the hosting instance to a separate, access-controlled location.
- [ ] Encrypt backups and restrict who can restore or download them.
- [ ] Perform a restore drill into a separate test environment before onboarding a real pharmacy. The multi-tenant restore command verifies SQLite integrity, foreign keys and tenant audit chains.
- [ ] Document recovery steps, backup frequency, and the acceptable data-loss window.

## Pharmacy operations and data protection

- [ ] Review Kenyan pharmacy, controlled-medicine, record-retention, and professional requirements with a qualified local pharmacy/regulatory professional before live use.
- [ ] Review Kenya data-protection and patient-confidentiality obligations, including lawful purpose, notices, retention, access controls, and handling of data-subject requests.
- [ ] Confirm the required controlled-medicine register format, witness requirements for destruction, and any mandatory reports. The application ledger is an audit aid, not proof of statutory compliance.
- [ ] Load interaction rules only from a trusted, maintained source and assign a qualified pharmacist to review them. The application does not contain a built-in clinical knowledge base.
- [ ] Train staff on prescription checks, allergy warnings, overrides, returns, expiry handling, stock counts, and incident escalation.
- [ ] Reconcile opening stock physically and review the stock ledger before trading.
- [ ] Verify receipts, tax/accounting treatment, pricing, supplier balances, and reports against the pharmacy's real workflows.

## Security and operational checks

- [ ] Review staff roles and branch assignments; do not share accounts or PINs.
- [ ] Confirm lockout, session expiry, logout, and PIN-reset behavior with real user accounts. Staff PINs are stored using salted PBKDF2-HMAC-SHA256; existing legacy hashes upgrade after a successful login.
- [ ] Confirm that branch-level stock, sales, purchasing, and staff access are isolated as intended.
- [ ] Review audit logs and test that audit and stock-ledger verification detect tampering.
- [ ] Confirm request limits, host restrictions, and TLS proxy configuration.
- [ ] Establish monitoring, error-log review, incident response, and a process for applying security updates.
- [ ] Test on the actual counter devices, barcode scanners, printers, and network used by the pharmacy.

## Release gate

A release is ready for a controlled pilot only after all applicable checks above have an owner and evidence. Production use requires durable storage, tested recovery, HTTPS, access controls, and local operational/regulatory review. The current free Render demo is for demonstration only. The included disk-backed Render Blueprint is paid, single-instance, and has brief downtime during redeploys.
