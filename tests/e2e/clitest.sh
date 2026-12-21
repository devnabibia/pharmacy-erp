#!/bin/bash
# Command-line regression checks on a freshly seeded fixture (see seed.sh). Run via run.sh or directly:
#   BIN=../../target/release/pharmacy ./clitest.sh
cd "$(dirname "$0")" || exit 2
BIN=$(realpath "${BIN:-../../target/release/pharmacy}"); WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
export BIN DB="$WORK/cli.db"
./seed.sh 2>/dev/null || { echo "seeding failed"; exit 2; }

pass=0; fail=0
as()    { local u=$1 p=$2; shift 2; PHARMACY_USER=$u PHARMACY_PIN=$p "$BIN" --db "$DB" --today 2026-12-19 "$@" 2>&1; }
admin() { as grace admin-pin-1 "$@"; }
phil()  { as phil phil-pin-1 "$@"; }
esther(){ as esther esther-pin-1 "$@"; }
amy()   { as amy amy-pin-1 "$@"; }
has()   { if [[ "$3" == *"$2"* ]]; then pass=$((pass+1)); echo "PASS  $1"; else fail=$((fail+1)); echo "FAIL  $1   (wanted: $2)"; echo "      got: $(echo "$3" | head -3)"; fi; }
hasnt() { if [[ "$3" != *"$2"* ]]; then pass=$((pass+1)); echo "PASS  $1"; else fail=$((fail+1)); echo "FAIL  $1   (should not contain: $2)"; fi; }
id_of() { echo "$1" | grep -oE "$2 #[0-9]+" | head -1 | grep -oE '[0-9]+'; }

# ---- logging in
has   "login is required once accounts exist" "login required" "$("$BIN" --db "$DB" whoami 2>&1)"
has   "wrong PIN refused"                     "invalid username or PIN" "$(as phil nope-nope whoami)"
has   "whoami shows role and branch"          "phil (pharmacist) - Phil Pharmacist - MAIN" "$(phil whoami)"

# ---- roles
has   "assistant cannot receive stock"        "permission denied" "$(amy stock receive "Paracetamol 500mg" --batch X --expiry 2028-01-01 --qty 1 --cost 1)"
has   "assistant cannot run reports"          "permission denied" "$(amy report daily)"
has   "assistant cannot create orders"        "permission denied" "$(amy po new "Kisumu Wholesale")"
has   "pharmacist cannot list staff"          "permission denied" "$(phil staff list)"
has   "pharmacist cannot back up"             "permission denied" "$(phil backup "$WORK/x.db")"
has   "pharmacist cannot pay invoices"        "permission denied" "$(phil invoice pay 1 --amount 1 --method cash)"
has   "pharmacist cannot import rules"        "permission denied" "$(phil interaction import /dev/null)"
has   "denials are in the audit log"          "auth.denied" "$(admin audit --limit 50)"

# ---- branches
has   "cannot act at another branch"          "only act at your own branch" "$(phil stock list --branch ELD)"
has   "sale at MAIN shows the branch"         "Main branch" "$(phil sale new --item "Paracetamol 500mg:1")"
has   "ELD cannot sell more than ELD holds"   "insufficient unexpired stock" "$(esther sale new --customer 2 --rx R1 --item "Amoxicillin 500mg:8")"
has   "transfer between branches"             "Transferred 5 x Amoxicillin 500mg" "$(phil stock transfer "Amoxicillin 500mg" --batch A-1 --qty 5 --to ELD)"
has   "ELD now holds 12 (7 + 5)"              "A-1    2028-03-31  12" "$(esther stock list Amoxicillin)"
has   "MAIN now holds 25"                     "A-1    2028-03-31  25" "$(phil stock list Amoxicillin)"
ELD_SALE=$(id_of "$(esther sale new --customer 2 --rx R2 --item "Amoxicillin 500mg:2")" Receipt)
has   "return must happen at the sale's branch" "another branch" "$(phil sale return "$ELD_SALE" --item "Amoxicillin 500mg:1" --reason x)"
has   "other branch cannot read the receipt"  "another branch" "$(phil sale show "$ELD_SALE")"
admin staff add ula --name "Unassigned Ula" --role pharmacist --new-pin ula-pin-1 >/dev/null
has   "REGRESSION: unassigned staff cannot read any branch's receipt" "choose one with --branch" "$(as ula ula-pin-1 sale show "$ELD_SALE")"
has   "admin can read any branch's receipt"   "Eldoret Town" "$(admin sale show "$ELD_SALE")"
has   "admin must pick a branch to act"       "choose one with --branch" "$(admin stock list)"
has   "combined stock view for admin"         "Paracetamol 500mg" "$(admin --all-branches stock list)"
has   "--all-branches is admin only"          "admins" "$(phil --all-branches stock list)"

# ---- safety checks
has   "allergy stops the sale"                "ALLERGY: Achieng Otieno" "$(phil sale new --customer 1 --rx R3 --item "Amoxicillin 500mg:1")"
has   "assistant cannot override"             "only a pharmacist or admin may override" "$(amy sale new --customer 1 --rx R3 --item "Amoxicillin 500mg:1" --override-reason "ok")"
has   "blank override reason does not sell"   "safety warnings" "$(phil sale new --customer 1 --rx R3 --item "Amoxicillin 500mg:1" --override-reason " ")"
has   "pharmacist override is on the receipt" "SAFETY OVERRIDE: Prescriber says fine" "$(phil sale new --customer 1 --rx R3 --item "Amoxicillin 500mg:1" --override-reason "Prescriber says fine")"
has   "blocked attempts are logged"           "sale.blocked" "$(admin audit --limit 80)"
admin interaction add paracetamol morphine --severity moderate --note "TEST RULE" >/dev/null
has   "interaction rule fires in the basket"  "INTERACTION [MODERATE]" "$(phil sale check --customer 2 --item "Paracetamol 500mg:1" --item "Morphine 10mg:1")"

# ---- controlled substances
has   "controlled needs a registered customer" "registered customer" "$(phil sale new --rx R4 --item "Morphine 10mg:1")"
has   "assistant cannot dispense controlled"  "only a pharmacist" "$(amy sale new --customer 2 --rx R4 --item "Morphine 10mg:1")"
has   "pharmacist dispenses controlled"       "TOTAL: 30.00" "$(phil sale new --customer 2 --rx R4 --item "Morphine 10mg:1" --override-reason "test rule reviewed")"
has   "register lists it with patient and Rx" "Brian Kamau" "$(phil report controlled)"

# ---- returns
PS=$(id_of "$(phil sale new --item "Paracetamol 500mg:3")" Receipt)
has   "returns are NOT restocked by default"  "NOT returned to stock" "$(phil sale return "$PS" --item "Paracetamol 500mg:1" --reason "changed mind")"
has   "restock only when asked"               "Goods returned to stock" "$(phil sale return "$PS" --item "Paracetamol 500mg:1" --reason "sealed pack" --restock)"
has   "cannot return more than was sold"      "left to return" "$(phil sale return "$PS" --item "Paracetamol 500mg:5" --reason x)"

# ---- purchasing and invoices
PO=$(id_of "$(phil po new "Kisumu Wholesale")" PO)
phil po add "$PO" "Amoxicillin 500mg" --qty 10 --cost 9 >/dev/null; phil po send "$PO" >/dev/null
has   "sent orders are frozen"                "only draft orders can be edited" "$(phil po add "$PO" "Paracetamol 500mg" --qty 1 --cost 1)"
has   "partial delivery keeps the PO open"    "is now ORDERED" "$(phil po receive "$PO" --line "Amoxicillin 500mg:4:A-2:2028-05-05")"
has   "over-delivery refused"                 "only 6 outstanding" "$(phil po receive "$PO" --line "Amoxicillin 500mg:7:A-3:2028-05-05")"
has   "expired delivery refused"              "already expired" "$(phil po receive "$PO" --line "Amoxicillin 500mg:1:A-9:2020-01-01")"
has   "final delivery closes the PO"          "is now RECEIVED" "$(phil po receive "$PO" --line "Amoxicillin 500mg:6:A-3:2028-05-05")"
INV=$(phil invoice add "Kisumu Wholesale" KW-1 --amount 90.00 --due 2027-01-01 --po "$PO")
hasnt "matching invoice raises no warning"    "WARNING" "$INV"
has   "invoice over-payment refused"          "exceeds the outstanding balance" "$(admin invoice pay 1 --amount 100 --method bank)"
has   "invoice paid in full"                  "balance now 0.00" "$(admin invoice pay 1 --amount 90 --method mobile --reference QX1)"
has   "double invoice number refused"         "already recorded" "$(phil invoice add "Kisumu Wholesale" KW-1 --amount 1 --due 2027-01-01 2>&1 | tr '\n' ' ')"

# ---- stock ledger and controlled-substance register
has   "ledger explains all stock so far"      "Stock ledger OK" "$(admin --all-branches stock verify)"
REG=$(phil report controlled)
has   "register shows the receipt with a balance" "receive" "$REG"
has   "register shows the dispensing with patient" "Brian Kamau" "$REG"
has   "register has a running balance column"  "Balance" "$REG"
phil sale return "$(id_of "$(phil sale new --customer 2 --rx R5 --item "Morphine 10mg:1" --override-reason "test rule reviewed")" Receipt)" --item "Morphine 10mg:1" --reason "dose changed" >/dev/null
has   "unstocked return appears in the register" "return (not restocked)" "$(phil report controlled)"
has   "a matching stock-take changes nothing"  "matches the records" "$(phil stock count "Morphine 10mg" --batch M-1 --counted 16)"
has   "a short count corrects the shelf"       "Corrected by -1" "$(phil stock count "Morphine 10mg" --batch M-1 --counted 15 --note "monthly count")"
has   "the count is in the register"           "stock take: monthly count" "$(phil report controlled)"
has   "transfers appear in the movements export" "transfer_out" "$(phil export movements)"
python3 - "$DB" <<'PY'
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.execute("UPDATE batches SET quantity = quantity + 2 WHERE batch_no = 'M-1' AND branch_id = 1"); c.commit()
PY
has   "ledger rows cannot be edited"          "append-only" "$(python3 - "$DB" <<'PY'
import sqlite3, sys
try:
    sqlite3.connect(sys.argv[1]).execute("DELETE FROM stock_movements")
except sqlite3.DatabaseError as e:
    print(e)
PY
)"
VER=$(phil stock verify)
has   "stock edited behind the program's back is detected" "STOCK LEDGER MISMATCH" "$VER"
has   "the mismatch names the batch and the gap" "+2" "$VER"
has   "register warns about the mismatch"      "ledger says" "$(phil report controlled)"
has   "a count reconciles it and says why"     "changed outside the program" "$(phil stock count "Morphine 10mg" --batch M-1 --counted 15 --note "after investigation")"
has   "verify passes again after the count"    "Stock ledger OK" "$(phil stock verify)"
has   "failed verification was logged"         "stock.verify_failed" "$(admin audit --limit 200)"

# ---- reorder levels per branch
low() { "$@" alerts | sed -n '/LOW STOCK/,/EXPIRING/p'; }
hasnt "default level: nothing low for Paracetamol at ELD yet" "Paracetamol 500mg" "$(low esther)"
has   "a branch can set its own level"        "Reorder level for Paracetamol 500mg at ELD is now 60" "$(esther medicine reorder "Paracetamol 500mg" --level 60)"
has   "...making that branch low"             "Paracetamol 500mg" "$(low esther)"
hasnt "...without affecting other branches"   "Paracetamol 500mg" "$(low phil)"
has   "the medicine list shows the local level" "60" "$(esther medicine list Paracetamol)"
has   "combined alerts are judged per branch" "ELD     Paracetamol 500mg" "$(low admin --all-branches)"
has   "reorder suggestions use the branch level" "Paracetamol 500mg" "$(esther po suggest)"
has   "only admins change the business-wide default" "permission denied" "$(phil medicine reorder "Paracetamol 500mg" --level 5 --default)"
has   "staff cannot set another branch's level" "own branch" "$(phil --branch ELD medicine reorder "Paracetamol 500mg" --level 1)"
has   "negative levels are refused"           "between 0 and 1,000,000" "$(esther medicine reorder "Paracetamol 500mg" --level -3)"
has   "admin changes the default"             "Default reorder level" "$(admin medicine reorder "Paracetamol 500mg" --level 15 --default)"
has   "an override survives a default change" "Paracetamol 500mg" "$(low esther)"
has   "clearing returns a branch to the default" "now follows the default" "$(esther medicine reorder "Paracetamol 500mg" --clear)"
hasnt "...so it is no longer low"             "Paracetamol 500mg" "$(low esther)"
has   "clearing twice is refused"             "no override" "$(esther medicine reorder "Paracetamol 500mg" --clear)"
admin medicine reorder "Paracetamol 500mg" --level 20 --default >/dev/null

# ---- exports and backups
CID=$(id_of "$(phil customer add '=HYPERLINK("http://evil.example")')" "customer")
phil sale new --customer "$CID" --item "Paracetamol 500mg:1" >/dev/null
has   "CSV neutralises formulas"              "'=HYPERLINK" "$(phil export sales)"
has   "backup is written and verified"        "verified" "$(admin backup "$WORK/backup.db")"
has   "backup never overwrites"               "must not already exist" "$(admin backup "$WORK/backup.db")"
has   "the backup is a working database"      "Audit log OK" "$("$BIN" --db "$WORK/backup.db" --user grace --pin admin-pin-1 audit --verify 2>&1)"
has   "audit chain intact so far"             "chain intact" "$(admin audit --verify)"
OUT=$("$BIN" --db "$DB" --user grace --pin admin-pin-1 audit --limit 500 2>&1 | head -1)
hasnt "piping into head does not panic"       "panicked" "$OUT"

# ---- tamper evidence (last, because it damages the log on purpose)
python3 - "$DB" <<'PY'
import sqlite3, sys
c = sqlite3.connect(sys.argv[1]); c.execute("UPDATE audit_log SET detail = 'edited' WHERE id = 3"); c.commit()
PY
has   "editing the log is detected"           "AUDIT LOG TAMPERED" "$(admin audit --verify)"

echo; echo "CLI checks: passed=$pass failed=$fail"
[ "$fail" -eq 0 ]
