# Pharmacy ERP release acceptance plan

This is the hands-on acceptance gate for a pharmacy pilot. Automated tests are necessary but do not replace these checks on the actual deployment, counter hardware, and pharmacy workflows.

## 1. Deployment and recovery

- [ ] Confirm the service uses durable storage for the control database, tenant registry, and every tenant database.
- [ ] Confirm TLS is active end-to-end at the public hostname and HTTP is redirected or otherwise unavailable.
- [ ] Confirm the service runs with least-privilege filesystem and environment-variable access.
- [ ] Create a fresh encrypted off-host backup of the registry and all tenant databases.
- [ ] Restore that backup into new paths on a separate test instance.
- [ ] Verify restored tenant access, staff login, branch records, stock quantities, sales, invoices, and audit-chain integrity.
- [ ] Record the measured recovery time and acceptable data-loss window.
- [ ] Confirm alerts exist for failed backups, low disk space, service downtime, and repeated authentication failures.

## 2. Pharmacy identity and staff access

- [ ] Configure and verify each pharmacy's legal/business identity and branch details outside demo fixtures.
- [ ] Create named staff accounts; do not share administrator or pharmacist credentials.
- [ ] Verify assistant, pharmacist, and admin permissions using separate accounts.
- [ ] Verify a staff PIN reset revokes existing sessions and the new PIN works.
- [ ] Verify inactive/closed branches cannot accept sales, stock movements, or purchasing.
- [ ] Verify each staff member can access only the assigned branch unless explicitly authorized.

## 3. Stock and purchasing

- [ ] Register a medicine with the correct generic name, category, selling price, barcode, reorder level, and prescription/controlled flags.
- [ ] Verify duplicate barcodes are rejected and barcode lookup finds exactly one medicine.
- [ ] Receive a supplier delivery with the supplier's batch/lot number and printed expiry date.
- [ ] Verify partial delivery, remaining quantity, and subsequent receipt behave correctly.
- [ ] Compare physical stock counts against system balances and verify every difference has an attributable ledger entry.
- [ ] Verify expired stock cannot be sold and write-offs are pharmacist-authorized and audited.
- [ ] Verify returns, refunds, damaged stock, and transfers reconcile with the ledger.

## 4. Sales counter and hardware

- [ ] Test the exact USB/Bluetooth barcode scanner model used at the counter, including rapid consecutive scans and unknown barcodes.
- [ ] Test the exact 80 mm thermal printer, paper width, cut behavior, character rendering, and repeat printing.
- [ ] Confirm printed receipts contain the pharmacy's required identity, sale date/reference, line items, quantities, prices, and total.
- [ ] Test sale completion, duplicate-click behavior, network interruption, and recovery after a browser refresh.
- [ ] Test a busy counter workflow with the expected number of concurrent staff and terminals.
- [ ] Confirm no patient-sensitive information is exposed on shared screens or printed unnecessarily.

## 5. Safety and clinical governance

- [ ] Have a qualified pharmacist review medicine catalogue flags and any configured allergy/interaction rules.
- [ ] Verify prescription-required and controlled-medicine workflows against the pharmacy's approved procedures.
- [ ] Verify warnings stop sales as expected and pharmacist overrides require a documented reason.
- [ ] Confirm the application is not treated as a substitute for a validated clinical interaction database or pharmacist judgment.
- [ ] Have Kenyan pharmacy, data-protection, records-retention, and tax/invoicing requirements reviewed by qualified local professionals before live use.

## 6. Pilot sign-off

Record the deployment URL, release commit, test date, pharmacy/branch, tester, open defects, backup restore result, and printer/scanner models. A pilot is accepted only when every applicable item above is passed or has a documented owner and approved mitigation.

**Release rule:** passing CI or deploying successfully does not by itself authorize real pharmacy or patient records. Do not mark this product production-ready until the operational, hardware, clinical, privacy, and regulatory gates have been signed off.
