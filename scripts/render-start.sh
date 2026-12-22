#!/usr/bin/env bash
# Render entrypoint for the disk-backed multi-pharmacy deployment.
set -Eeuo pipefail

BIN="\${PHARMACY_BIN:-./target/release/pharmacy}"
: "\${PHARMACY_DB:=/var/data/control.sqlite3}"
: "\${PHARMACY_REGISTRY:=/var/data/registry.sqlite3}"
: "\${PHARMACY_TENANT_ROOT:=/var/data/tenants}"
: "\${PHARMACY_USER:?Set PHARMACY_USER to the initial platform administrator username}"
: "\${PHARMACY_PIN:?Set PHARMACY_PIN to the platform administrator PIN}"
export PHARMACY_DB PHARMACY_REGISTRY PHARMACY_TENANT_ROOT

if [[ ! -x "$BIN" ]]; then
  echo "Pharmacy executable not found or not executable: $BIN" >&2
  exit 1
fi

mkdir -p "$(dirname "$PHARMACY_DB")" "$(dirname "$PHARMACY_REGISTRY")" "$PHARMACY_TENANT_ROOT"

# Create the first platform administrator only when the control database has no accounts.
# On later boots, authenticate the configured service administrator; never reset a PIN silently.
if output=$("$BIN" --db "$PHARMACY_DB" whoami 2>&1); then
  if grep -Fq "$PHARMACY_USER (" <<<"$output"; then
    :
  elif grep -Fq "setup mode: no staff accounts exist yet" <<<"$output"; then
    : "\${PHARMACY_ADMIN_NAME:?Set PHARMACY_ADMIN_NAME for the first administrator}"
    ADMIN_PIN="$PHARMACY_PIN" "$BIN" --db "$PHARMACY_DB" staff add "$PHARMACY_USER" \
      --name "$PHARMACY_ADMIN_NAME" --role admin
  else
    echo "Unexpected account state in the control database:" >&2
    echo "$output" >&2
    exit 1
  fi
else
  echo "Could not authenticate PHARMACY_USER against the existing control database." >&2
  echo "If the administrator PIN was changed, update PHARMACY_PIN in Render's environment settings." >&2
  echo "$output" >&2
  exit 1
fi

# This operation is idempotent and creates the central tenant registry if needed.
"$BIN" --db "$PHARMACY_REGISTRY" tenant init

args=(serve --bind "0.0.0.0:\${PORT:-10000}" --allow-remote
  --registry "$PHARMACY_REGISTRY" --tenant-root "$PHARMACY_TENANT_ROOT")

if [[ -n "\${RENDER_EXTERNAL_HOSTNAME:-}" ]]; then
  args+=(--allowed-host "$RENDER_EXTERNAL_HOSTNAME")
fi
if [[ -n "\${PHARMACY_ALLOWED_HOSTS:-}" ]]; then
  IFS=',' read -r -a extra_hosts <<<"$PHARMACY_ALLOWED_HOSTS"
  for host in "\${extra_hosts[@]}"; do
    host="\${host//[[:space:]]/}"
    [[ -n "$host" ]] && args+=(--allowed-host "$host")
  done
fi

exec "$BIN" --db "$PHARMACY_DB" "\${args[@]}"
