#!/usr/bin/env bash
# Free Render single-pharmacy entrypoint.
# The database is ephemeral on the free instance; this only fixes credential
# consistency at startup and does not make data durable.
set -Eeuo pipefail

BIN="${PHARMACY_BIN:-./target/release/pharmacy}"
: "${ADMIN_USERNAME:?Set ADMIN_USERNAME in Render}"
: "${ADMIN_PIN:?Set ADMIN_PIN in Render}"
: "${ADMIN_NAME:?Set ADMIN_NAME in Render}"

# The CLI authenticates before running 'serve'. Use the same configured admin
# credentials for account bootstrap and the server process.
export PHARMACY_USER="$ADMIN_USERNAME"
export PHARMACY_PIN="$ADMIN_PIN"

if [[ ! -x "$BIN" ]]; then
  echo "Pharmacy executable not found: $BIN" >&2
  exit 1
fi

# On an empty database this creates the initial admin. If the account already
# exists, the command may report that it exists; never hide a failed server start.
"$BIN" staff add "$ADMIN_USERNAME" --name "$ADMIN_NAME" --role admin --new-pin "$ADMIN_PIN" || true

args=(serve --bind "0.0.0.0:${PORT:-10000}" --allow-remote)
if [[ -n "${RENDER_EXTERNAL_HOSTNAME:-}" ]]; then
  args+=(--allowed-host "$RENDER_EXTERNAL_HOSTNAME")
fi

exec "$BIN" "${args[@]}"
