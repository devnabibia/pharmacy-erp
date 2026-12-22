#!/bin/bash
# Runs the whole end-to-end suite from scratch: builds a fixture database, starts the server,
# runs the API checks and (if jsdom is installed) the browser-UI checks, then cleans up.
#   cargo build --release && tests/e2e/run.sh
#   (cd tests/e2e && npm install)      # once, to enable the UI checks
cd "$(dirname "$0")" || exit 2
BIN=$(realpath "${BIN:-../../target/release/pharmacy}" 2>/dev/null)
[ -x "$BIN" ] || { echo "build first: cargo build --release"; exit 2; }
WORK=$(mktemp -d); export BIN DB="$WORK/e2e.db" PORT="${PORT:-18080}"
trap 'kill "$(cat "$WORK/pid" 2>/dev/null)" 2>/dev/null; rm -rf "$WORK"' EXIT

bash ./seed.sh || { echo "seeding failed"; exit 2; }
status=0
bash ./clitest.sh || status=1
( PHARMACY_USER=grace PHARMACY_PIN=admin-pin-1 "$BIN" --db "$DB" --today 2026-12-19 serve --bind "127.0.0.1:$PORT" >"$WORK/server.log" 2>&1 & echo $! >"$WORK/pid" )
sleep 1.5
bash ./apitest.sh || status=1
if [ -d node_modules/jsdom ]; then
  # the API run above locks esther and deactivates amy, so give the UI run a fresh fixture
  kill "$(cat "$WORK/pid")"; sleep 0.3; rm -f "$DB"; bash ./seed.sh || exit 2
  ( PHARMACY_USER=grace PHARMACY_PIN=admin-pin-1 "$BIN" --db "$DB" --today 2026-12-19 serve --bind "127.0.0.1:$PORT" >"$WORK/server.log" 2>&1 & echo $! >"$WORK/pid" )
  sleep 1.5
  node ui.js || status=1
else
  echo "(skipping UI checks: run 'npm install' in tests/e2e to enable them)"
fi
exit $status
