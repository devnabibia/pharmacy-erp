#!/usr/bin/env bash
set -Eeuo pipefail
ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT
mkdir -p "$ROOT/bin" "$ROOT/data"

cat >"$ROOT/bin/pharmacy" <<'FAKE'
#!/usr/bin/env bash
set -Eeuo pipefail
case "$*" in
  *" whoami")
    if [[ "${TEST_BAD_AUTH:-0}" == "1" ]]; then
      echo "invalid username or PIN" >&2
      exit 1
    fi
    if [[ -f "$TEST_STATE_DIR/admin-created" ]]; then
      echo "${PHARMACY_USER} (admin) - Test Admin - any branch"
    else
      echo "setup mode: no staff accounts exist yet"
    fi
    ;;
  *" staff add "*)
    [[ "${ADMIN_PIN:-}" == "$PHARMACY_PIN" ]]
    echo staff-add >>"$TEST_STATE_DIR/calls"
    touch "$TEST_STATE_DIR/admin-created"
    ;;
  *" tenant init")
    echo tenant-init >>"$TEST_STATE_DIR/calls"
    ;;
  *" serve "*)
    printf '%s\n' "$*" >"$RUN_LOG"
    ;;
  *)
    echo "unexpected command: $*" >&2
    exit 9
    ;;
esac
FAKE
chmod +x "$ROOT/bin/pharmacy"

export PHARMACY_BIN="$ROOT/bin/pharmacy"
export PHARMACY_DB="$ROOT/data/control.sqlite3"
export PHARMACY_REGISTRY="$ROOT/data/registry.sqlite3"
export PHARMACY_TENANT_ROOT="$ROOT/data/tenants"
export PHARMACY_USER="platform-admin"
export PHARMACY_PIN="long-test-pin-1"
export PHARMACY_ADMIN_NAME="Test Admin"
export PHARMACY_ALLOWED_HOSTS="pharmacy.example.com, shop.example.com"
export RENDER_EXTERNAL_HOSTNAME="pharmacy-erp.onrender.com"
export PORT="10000"
export TEST_STATE_DIR="$ROOT/state"
export RUN_LOG="$ROOT/run.log"
mkdir -p "$TEST_STATE_DIR"

bash scripts/render-start.sh
grep -q '^staff-add$' "$TEST_STATE_DIR/calls"
grep -q '^tenant-init$' "$TEST_STATE_DIR/calls"
grep -q -- '--allowed-host pharmacy-erp.onrender.com' "$RUN_LOG"
grep -q -- '--allowed-host pharmacy.example.com' "$RUN_LOG"
grep -q -- '--allowed-host shop.example.com' "$RUN_LOG"

# A restart must authenticate the existing admin, not create or reset it again.
bash scripts/render-start.sh
[[ $(grep -c '^staff-add$' "$TEST_STATE_DIR/calls") -eq 1 ]]
[[ $(grep -c '^tenant-init$' "$TEST_STATE_DIR/calls") -eq 2 ]]

# Wrong credentials must stop startup instead of resetting the admin PIN.
if TEST_BAD_AUTH=1 bash scripts/render-start.sh; then
  echo "startup unexpectedly continued with invalid administrator credentials" >&2
  exit 1
fi

echo "Render startup checks: passed"
