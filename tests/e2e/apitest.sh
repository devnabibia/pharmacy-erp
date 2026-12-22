#!/bin/bash
# End-to-end API checks. Needs a running server: use run.sh, which seeds a fixture and starts one.
BODY=$(mktemp)
U=http://127.0.0.1:${PORT:-18080}
pass=0; fail=0
check() { # name expected actual
  if [ "$2" == "$3" ]; then pass=$((pass+1)); echo "PASS  $1"; else fail=$((fail+1)); echo "FAIL  $1   (expected '$2', got '$3')"; fi; }
code() { curl -s -o $BODY -w '%{http_code}' "$@"; }
login() { curl -s -X POST $U/api/login -d "{\"username\":\"$1\",\"pin\":\"$2\"}" | python3 -c 'import sys,json; print(json.load(sys.stdin).get("token",""))'; }
j() { python3 -c "import sys,json; d=json.load(sys.stdin); print($1)"; }

# --- transport / hardening
H=$(curl -s -D- -o /dev/null $U/ | tr -d '\r')
check "index served"                     "200" "$(code $U/)"
check "CSP header present"               "1" "$(echo "$H" | grep -ci '^content-security-policy: default-src .none.')"
check "nosniff + frame deny"             "2" "$(echo "$H" | grep -ciE '^(x-content-type-options: nosniff|x-frame-options: deny)')"
check "no CORS header"                   "0" "$(echo "$H" | grep -ci 'access-control')"
check "app.js served"                    "200" "$(code $U/app.js)"
check "bad Host header refused (rebinding)" "400" "$(code -H 'Host: evil.example' $U/api/health)"
check "unknown path 404"                 "404" "$(code $U/nope)"
check "no token -> 401"                  "401" "$(code $U/api/me)"
check "garbage token -> 401"             "401" "$(code -H 'Authorization: Bearer abc' $U/api/me)"
check "login: invalid JSON -> 400"       "400" "$(code -X POST $U/api/login -d 'not json')"
check "login: huge body -> 413"          "413" "$(head -c 1200000 /dev/zero | tr '\0' 'a' | curl -s -o $BODY -w '%{http_code}' -X POST $U/api/login --data-binary @-)"
check "login: wrong pin -> 401"          "401" "$(code -X POST $U/api/login -d '{"username":"phil","pin":"wrong-pin"}')"
check "login: unknown user same message" "$(j 'd["error"]' < $BODY)" "$(curl -s -X POST $U/api/login -d '{"username":"ghost","pin":"wrong-pin"}' | j 'd["error"]')"

# --- sessions
PHIL=$(login phil phil-pin-1); AMY=$(login amy amy-pin-1); ESTHER=$(login esther esther-pin-1); GRACE=$(login grace admin-pin-1)
check "tokens are 64 hex chars"          "64" "${#PHIL}"
A() { echo "Authorization: Bearer $1"; }
check "me (phil)"                        "pharmacist MAIN" "$(curl -s -H "$(A $PHIL)" $U/api/me | j 'd["role"]+" "+d["branch"]')"
check "pharmacist can read receipt profile" "200" "$(code -H "$(A $PHIL)" $U/api/pharmacy/profile)"
check "pharmacist cannot edit receipt profile" "403" "$(code -X PUT -H "$(A $PHIL)" $U/api/pharmacy/profile -d '{"pharmacy_name":"Blocked Pharmacy"}')"
check "admin can save pharmacy receipt profile" "200" "$(code -X PUT -H "$(A $GRACE)" $U/api/pharmacy/profile -d '{"pharmacy_name":"Nabibia Community Pharmacy","address":"Kisumu","phone":"+254700000000","kra_pin":"P000000000X","license_no":"PPB-TEST","receipt_footer":"Thank you"}')"
check "receipt profile persists" "Nabibia Community Pharmacy" "$(curl -s -H "$(A $PHIL)" $U/api/pharmacy/profile | j 'd["pharmacy_name"]')"


# --- reads, scoped to branch
check "medicines at MAIN"                "200" "$(code -H "$(A $PHIL)" $U/api/medicines)"
MAINSTOCK=$(curl -s -H "$(A $PHIL)" "$U/api/medicines?q=Amoxi" | j 'd[0]["stock"]')
ELDSTOCK=$(curl -s -H "$(A $ESTHER)" "$U/api/medicines?q=Amoxi" | j 'd[0]["stock"]')
check "stock differs per branch (MAIN vs ELD)" "yes" "$([ "$MAINSTOCK" != "$ELDSTOCK" ] && echo yes || echo no)"
check "alerts"                           "200" "$(code -H "$(A $PHIL)" $U/api/alerts)"
check "stock list"                       "200" "$(code -H "$(A $AMY)" $U/api/stock)"

# --- roles
check "assistant cannot view reports"    "403" "$(code -H "$(A $AMY)" $U/api/report/daily)"
check "pharmacist can view reports"      "200" "$(code -H "$(A $PHIL)" $U/api/report/daily)"
check "assistant cannot read allergies"  "403" "$(code -H "$(A $AMY)" $U/api/customers/1/allergies)"
check "pharmacist reads allergies"       "200" "$(code -H "$(A $PHIL)" $U/api/customers/1/allergies)"
check "assistant cannot return"          "403" "$(code -X POST -H "$(A $AMY)" $U/api/sales/1/returns -d '{"items":[{"medicine":"Paracetamol 500mg","qty":1}],"reason":"x"}')"

# --- safety: allergy blocks the sale (customer 1 is allergic to amoxicillin)
SALE='{"customer_id":1,"rx":"RX-W1","items":[{"medicine":"Amoxicillin 500mg","qty":1}]}'
check "check endpoint shows the warning" "1" "$(curl -s -X POST -H "$(A $PHIL)" $U/api/sales/check -d "$SALE" | j 'len(d["warnings"])')"
check "sale blocked -> 409"              "409" "$(code -X POST -H "$(A $PHIL)" $U/api/sales -d "$SALE")"
check "409 carries structured warnings"  "allergy" "$(j 'd["warnings"][0]["kind"]' < $BODY)"
check "assistant override refused"       "403" "$(code -X POST -H "$(A $AMY)" $U/api/sales -d "${SALE%\}},\"override_reason\":\"she says ok\"}")"
check "blank override reason refused"    "409" "$(code -X POST -H "$(A $PHIL)" $U/api/sales -d "${SALE%\}},\"override_reason\":\"  \"}")"
check "pharmacist override succeeds"     "201" "$(code -X POST -H "$(A $PHIL)" $U/api/sales -d "${SALE%\}},\"override_reason\":\"prescriber confirmed\"}")"
SID=$(j 'd["sale_id"]' < $BODY)
check "override recorded on the receipt" "yes" "$(curl -s -H "$(A $PHIL)" $U/api/sales/$SID | j '"yes" if "prescriber confirmed" in d["safety_override"] else "no"')"

# --- validation
check "empty items rejected"             "400" "$(code -X POST -H "$(A $PHIL)" $U/api/sales -d '{"items":[]}')"
check "negative qty rejected"            "400" "$(code -X POST -H "$(A $PHIL)" $U/api/sales -d '{"items":[{"medicine":"Paracetamol 500mg","qty":-3}]}')"
check "unknown medicine rejected"        "400" "$(code -X POST -H "$(A $PHIL)" $U/api/sales -d '{"items":[{"medicine":"Nope","qty":1}]}')"
check "Rx item without ref rejected"     "400" "$(code -X POST -H "$(A $PHIL)" $U/api/sales -d '{"items":[{"medicine":"Morphine 10mg","qty":1}],"customer_id":2}')"
check "SQL-ish input is just text"       "201" "$(code -X POST -H "$(A $PHIL)" $U/api/customers -d '{"name":"Robert\"); DROP TABLE customers;--"}')"
check "customers table still there"      "200" "$(code -H "$(A $PHIL)" $U/api/customers)"

# --- branches
check "ELD staff cannot read a MAIN sale" "403" "$(code -H "$(A $ESTHER)" $U/api/sales/$SID)"
check "admin may read any branch's sale"  "200" "$(code -H "$(A $GRACE)" -H 'X-Branch: MAIN' $U/api/sales/$SID)"
check "phil cannot pick another branch"   "403" "$(code -H "$(A $PHIL)" -H 'X-Branch: ELD' $U/api/medicines)"
check "admin must choose (2 branches)"    "400" "$(code -H "$(A $GRACE)" $U/api/medicines)"
check "admin with X-Branch works"         "200" "$(code -H "$(A $GRACE)" -H 'X-Branch: ELD' $U/api/medicines)"
check "pharmacist cannot manage branches" "403" "$(code -H "$(A $PHIL)" $U/api/branches)"
check "admin lists branches" "200" "$(code -H "$(A $GRACE)" $U/api/branches)"
check "assistant cannot create branches" "403" "$(code -X POST -H "$(A $AMY)" $U/api/branches -d '{"code":"NEW","name":"New Branch"}')"
check "admin creates a branch" "201" "$(code -X POST -H "$(A $GRACE)" $U/api/branches -d '{"code":"NEW","name":"New Branch"}')"
check "new branch appears in branch list" "NEW" "$(curl -s -H "$(A $GRACE)" $U/api/branches | j '[x["code"] for x in d if x["code"] == "NEW"][0]')"
check "admin closes an empty branch" "200" "$(code -X POST -H "$(A $GRACE)" $U/api/branches/NEW/close -d '{}')"
check "admin reopens a branch" "200" "$(code -X POST -H "$(A $GRACE)" $U/api/branches/NEW/open -d '{}')"
check "pharmacist cannot create staff" "403" "$(code -X POST -H "$(A $PHIL)" $U/api/staff -d '{"username":"blocked","full_name":"Blocked User","role":"assistant","pin":"blocked-pin"}')"
check "admin creates a staff account" "201" "$(code -X POST -H "$(A $GRACE)" $U/api/staff -d '{"username":"webuser","full_name":"Web User","role":"assistant","pin":"web-pin-1","branch":"MAIN"}')"
WEB_TOKEN=$(login webuser web-pin-1)
check "new staff account can sign in" "64" "${#WEB_TOKEN}"

# --- per-branch reorder levels reach the API
"$BIN" --db "$DB" --user grace --pin admin-pin-1 --branch ELD medicine reorder "Paracetamol 500mg" --level 77 >/dev/null 2>&1
check "ELD sees its own reorder level"   "77" "$(curl -s --max-time 8 -H "$(A $ESTHER)" "$U/api/medicines?q=Parac" | j 'd[0]["reorder_level"]')"
check "MAIN still sees the default"      "20" "$(curl -s --max-time 8 -H "$(A $PHIL)" "$U/api/medicines?q=Parac" | j 'd[0]["reorder_level"]')"
check "alerts carry the branch"          "ELD" "$(curl -s --max-time 8 -H "$(A $ESTHER)" $U/api/alerts | j 'd["low_stock"][0]["branch"]')"

# --- medicine catalogue and branch-scoped stock counts
NEW_MED=$(curl -s -X POST -H "$(A $PHIL)" $U/api/medicines -d '{"name":"Cetirizine 10mg","generic":"Cetirizine","category":"Antihistamine","barcode":"CET-0010","price":"12.50","reorder_level":8,"controlled":true}' | j 'd["id"]')
check "pharmacist can register a medicine" "true" "$([ -n "$NEW_MED" ] && echo true || echo false)"
check "controlled medicine is prescription-only" "controlled" "$(curl -s -H "$(A $PHIL)" "$U/api/medicines?q=Cetirizine" | j 'd[0]["type"]')"
check "medicine barcode is returned" "CET-0010" "$(curl -s -H "$(A $PHIL)" "$U/api/medicines?q=CET-0010" | j 'd[0]["barcode"]')"
check "duplicate barcode is rejected" "400" "$(code -X POST -H "$(A $PHIL)" $U/api/medicines -d '{"name":"Duplicate Barcode Medicine","price":"1.00","reorder_level":1,"barcode":"CET-0010"}')"
check "assistant cannot register a medicine" "403" "$(code -X POST -H "$(A $AMY)" $U/api/medicines -d '{"name":"Blocked Medicine","price":"1.00","reorder_level":1}')"
check "physical stock count records a correction" "200" "$(code -X POST -H "$(A $PHIL)" $U/api/stock/count -d '{"medicine":"Paracetamol 500mg","batch":"P-1","counted":98,"note":"E2E shelf count"}')"
check "stock count returns signed adjustment" "-2" "$(j 'd["delta"]' < $BODY)"
check "assistant cannot adjust stock" "403" "$(code -X POST -H "$(A $AMY)" $U/api/stock/adjust -d '{"medicine":"Paracetamol 500mg","batch":"P-1","delta":-1,"reason":"test"}')"
check "stock adjustment requires a reason" "400" "$(code -X POST -H "$(A $PHIL)" $U/api/stock/adjust -d '{"medicine":"Paracetamol 500mg","batch":"P-1","delta":-1}')"
check "zero stock adjustment is rejected" "400" "$(code -X POST -H "$(A $PHIL)" $U/api/stock/adjust -d '{"medicine":"Paracetamol 500mg","batch":"P-1","delta":0,"reason":"test"}')"
check "pharmacist can record a manual adjustment" "200" "$(code -X POST -H "$(A $PHIL)" $U/api/stock/adjust -d '{"medicine":"Paracetamol 500mg","batch":"P-1","delta":-1,"reason":"damaged pack"}')"
check "manual adjustment returns the new quantity" "97" "$(j 'd["quantity"]' < $BODY)"
check "assistant cannot adjust stock" "403" "$(code -X POST -H "$(A $AMY)" $U/api/stock/count -d '{"medicine":"Paracetamol 500mg","batch":"P-1","counted":99}')"
check "stock count cannot cross branches" "400" "$(code -X POST -H "$(A $ESTHER)" $U/api/stock/count -d '{"medicine":"Morphine 10mg","batch":"M-1","counted":99}')"

check "assistant cannot write off expired stock" "403" "$(code -X POST -H "$(A $AMY)" $U/api/stock/write-off-expired -d '{}')"
check "pharmacist expired stock write-off endpoint" "200" "$(code -X POST -H "$(A $PHIL)" $U/api/stock/write-off-expired -d '{}')"
check "empty expired write-off is safe" "0" "$(j 'd["total_units"]' < $BODY)"

# --- browser purchasing and supplier finance API
check "pharmacist can list suppliers"     "200" "$(code -H "$(A $PHIL)" $U/api/suppliers)"
check "assistant cannot list suppliers"   "403" "$(code -H "$(A $AMY)" $U/api/suppliers)"
PO=$(curl -s -X POST -H "$(A $PHIL)" $U/api/purchase-orders -d '{"supplier":"Kisumu Wholesale","note":"E2E purchase"}' | j 'd["id"]')
check "purchase order created"            "true" "$([ -n "$PO" ] && echo true || echo false)"
check "add purchase order line"           "200" "$(code -X POST -H "$(A $PHIL)" $U/api/purchase-orders/$PO/lines -d '{"medicine":"Paracetamol 500mg","qty":2,"unit_cost":"2.60"}')"
check "send purchase order"               "200" "$(code -X POST -H "$(A $PHIL)" $U/api/purchase-orders/$PO/send -d '{}')"
check "receive goods into batch"          "200" "$(code -X POST -H "$(A $PHIL)" $U/api/purchase-orders/$PO/receive -d '{"lines":[{"medicine":"Paracetamol 500mg","qty":2,"batch":"PO-E2E-1","expiry":"2028-06-30"}]}')"
check "purchase order fully received"     "received" "$(curl -s -H "$(A $PHIL)" $U/api/purchase-orders/$PO | j 'd["status"]')"
INV=$(curl -s -X POST -H "$(A $PHIL)" $U/api/supplier-invoices -d "{\"supplier\":\"Kisumu Wholesale\",\"invoice_no\":\"E2E-INV-1\",\"amount\":\"5.20\",\"issued_on\":\"2026-12-19\",\"due_on\":\"2027-01-18\",\"po_id\":$PO}" | j 'd["id"]')
check "supplier invoice recorded"         "true" "$([ -n "$INV" ] && echo true || echo false)"
check "pharmacist cannot pay supplier invoice" "403" "$(code -X POST -H "$(A $PHIL)" $U/api/supplier-invoices/$INV/payments -d '{"amount":"2.00","method":"mobile"}')"
check "admin records partial supplier payment" "200" "$(code -X POST -H "$(A $GRACE)" $U/api/supplier-invoices/$INV/payments -d '{"amount":"2.00","method":"mobile","reference":"E2E-MPESA"}')"
check "invoice balance updated"           "320" "$(curl -s -H "$(A $PHIL)" $U/api/supplier-invoices/$INV | j 'd["balance_cents"]')"
check "overpayment rejected"              "400" "$(code -X POST -H "$(A $GRACE)" $U/api/supplier-invoices/$INV/payments -d '{"amount":"4.00","method":"cash"}')"

# --- returns
check "pharmacist return"                "201" "$(code -X POST -H "$(A $PHIL)" $U/api/sales/$SID/returns -d '{"items":[{"medicine":"Amoxicillin 500mg","qty":1}],"reason":"test"}')"
check "cannot over-return"               "400" "$(code -X POST -H "$(A $PHIL)" $U/api/sales/$SID/returns -d '{"items":[{"medicine":"Amoxicillin 500mg","qty":1}],"reason":"again"}')"

# --- session lifecycle
check "logout"                           "200" "$(code -X POST -H "$(A $AMY)" $U/api/logout)"
check "token dead after logout"          "401" "$(code -H "$(A $AMY)" $U/api/me)"
AMY2=$(login amy amy-pin-1)
check "deactivated account's session dies" "401" "$( (PHARMACY_USER=grace PHARMACY_PIN=admin-pin-1 "$BIN" --db "$DB" staff deactivate amy >/dev/null); code -H "$(A $AMY2)" $U/api/me)"
check "deactivated account cannot log in" "401" "$(code -X POST $U/api/login -d '{"username":"amy","pin":"amy-pin-1"}')"

# --- lockout through the web too
for i in 1 2 3 4 5; do curl -s -o /dev/null -X POST $U/api/login -d '{"username":"esther","pin":"bad-pin-x"}'; done
check "web logins lock the account"      "401" "$(code -X POST $U/api/login -d '{"username":"esther","pin":"esther-pin-1"}')"
check "...with a lockout message"        "yes" "$(j '"yes" if "locked" in d["error"] else "no"' < $BODY)"

echo; echo "API checks: passed=$pass failed=$fail"
[ "$fail" -eq 0 ]
