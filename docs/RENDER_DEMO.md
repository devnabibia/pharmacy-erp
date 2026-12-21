# Render demo deployment

This guide is for the disposable public demo only. **Do not store real pharmacy, customer, prescription, or patient data on the current free Render service.**

## Current demo limitations

The demo service `pharmacy-erp-demo` uses `PHARMACY_DB=/tmp/pharmacy.db`. Render's free service filesystem is ephemeral: the database can be lost when the service restarts, is redeployed, or is moved. This is not a production data store and there is no durable tenant registry or tenant database directory configured on this service.

The current demo is a single-pharmacy deployment. The multi-pharmacy registry, tenant routing, and Super Admin console are implemented in the application, but must not be enabled until the registry and every tenant database have durable storage and verified off-host backups.

## Build and run settings

- Runtime: Rust
- Build command: `cargo build --release`
- Start command (use the Render Dashboard's environment-variable fields for the secrets):

```sh
sh -c 'if [ -n "$ADMIN_PIN" ]; then ./target/release/pharmacy staff add "$ADMIN_USERNAME" --name "$ADMIN_NAME" --role admin || true; fi; exec ./target/release/pharmacy serve --bind 0.0.0.0:$PORT --allow-remote --allowed-host "$RENDER_EXTERNAL_HOSTNAME"'
```

The initial administrator PIN is read from the hidden `ADMIN_PIN` environment variable by the CLI. Do not append it as `--new-pin "$ADMIN_PIN"`: passing secrets as command-line arguments can expose them in process listings. Set `ADMIN_NAME`, `ADMIN_USERNAME`, and `ADMIN_PIN` in Render's Environment page. Never put secret values in this file, Git, build commands, or logs.

The `|| true` is retained because the service command runs on every restart and the administrator already exists after the first successful boot. Check the deploy logs after the first deployment to confirm that the initial administrator was created. A failed first-time seed must be corrected before anyone uses the demo.

## Before a real customer launch

Do not switch the service to tenant mode until all of these are complete:

1. Choose durable storage for the registry and tenant databases. The free Render filesystem is not durable; attached persistent disks require a paid service.
2. Keep the operator database, registry, and tenant directory outside the public web root and restrict access to the operator.
3. Configure the server with both `--registry` and `--tenant-root`; never point either path at `/tmp`.
4. Configure automated encrypted off-host backups, retention, alerts, and scheduled restore drills.
5. Migrate the current demo database into its own tenant only after a verified backup and a tested restore.
6. Add subscription billing and enforce plan entitlements before selling paid plans. The current plan field is metadata only; it does not collect payments or enforce quotas.
7. Configure customer onboarding with abuse controls and verified contact details. Do not expose unrestricted public provisioning.
8. Run security review, tenant-isolation tests, load tests, monitoring, and incident-response checks.
9. Confirm applicable Kenyan pharmacy, privacy, and health-data obligations with qualified professionals before handling real records.

Until these gates are met, use the hosted service only for demonstration with synthetic data.
