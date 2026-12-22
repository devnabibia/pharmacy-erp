#!/bin/bash
# Builds the fixture database used by the end-to-end tests, using only the CLI.
set -euo pipefail
: "${BIN:?}" "${DB:?}"
P="$BIN --db $DB --today 2026-12-19"
q() { if ! "$@" >/dev/null; then printf "seed command failed:" >&2; printf " %q" "$@" >&2; printf "\\n" >&2; return 1; fi; }

# Two branches, a small catalogue, two customers (set-up mode: no accounts yet, so access is open)
q $P branch add ELD --name "Eldoret Town"
q $P supplier add "Kisumu Wholesale"
q $P medicine add "Paracetamol 500mg" --price 5 --generic Paracetamol --category Analgesic --reorder 20
q $P medicine add "Amoxicillin 500mg" --price 15.50 --category Antibiotic --reorder 10 --rx
q $P medicine add "Morphine 10mg" --price 30 --category Opioid --reorder 2 --controlled
q $P customer add "Achieng Otieno" --phone 0711000111
q $P customer add "Brian Kamau"
q $P customer allergy add 1 amoxicillin --note "rash, 2024"
q $P stock receive "Paracetamol 500mg" --branch MAIN --batch P-1 --expiry 2028-06-30 --qty 100 --cost 2.60
q $P stock receive "Amoxicillin 500mg"  --branch MAIN --batch A-1 --expiry 2028-03-31 --qty 30  --cost 9.20
q $P stock receive "Morphine 10mg"      --branch MAIN --batch M-1 --expiry 2028-01-01 --qty 18  --cost 10
q $P stock receive "Amoxicillin 500mg"  --branch ELD  --batch A-1 --expiry 2028-03-31 --qty 7   --cost 9.20
q $P stock receive "Paracetamol 500mg"  --branch ELD  --batch P-1 --expiry 2028-06-30 --qty 40  --cost 2.60

# Staff: the first account must be an admin; after that every command needs a login
q $P staff add grace --name "Grace Admin" --role admin --new-pin admin-pin-1
export PHARMACY_USER=grace PHARMACY_PIN=admin-pin-1
q $P staff add phil   --name "Phil Pharmacist" --role pharmacist --new-pin phil-pin-1   --works-at MAIN
q $P staff add esther --name "Esther E"        --role pharmacist --new-pin esther-pin-1 --works-at ELD
q $P staff add amy    --name "Amy Assistant"   --role assistant  --new-pin amy-pin-1    --works-at MAIN
