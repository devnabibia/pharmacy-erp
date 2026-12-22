const { JSDOM } = require('jsdom');
const BASE = 'http://127.0.0.1:' + (process.env.PORT || 18080);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let pass = 0, fail = 0;
const ok = (c, name) => { if (c) { pass++; console.log('PASS  ' + name); } else { fail++; console.log('FAIL  ' + name); } };

async function waitFor(fn, what, ms = 5000) {
  const t = Date.now();
  while (Date.now() - t < ms) { try { const v = fn(); if (v) return v; } catch (_) {} await sleep(25); }
  throw new Error('timed out waiting for: ' + what);
}
async function open(pre) {
  const dom = await JSDOM.fromURL(BASE + '/', {
    runScripts: 'dangerously', resources: 'usable', pretendToBeVisual: true,
    beforeParse(w) {
      w.fetch = (u, o) => fetch(new URL(u, BASE).href, o);
      w.print = () => { w.__printCalled = true; };
      w.__downloads = [];
      w.HTMLAnchorElement.prototype.click = function () { w.__downloads.push({ filename: this.download, href: this.href }); };
      if (pre) pre(w);
    },
  });
  return dom.window;
}
const $ = (w, sel) => w.document.querySelector(sel);
const $$ = (w, sel) => [...w.document.querySelectorAll(sel)];
const withText = (w, sel, text) => $$(w, sel).find((e) => e.textContent.includes(text));
const type = (w, el, v) => { el.value = v; el.dispatchEvent(new w.Event('input', { bubbles: true })); el.dispatchEvent(new w.Event('change', { bubbles: true })); };
const click = (el) => el.dispatchEvent(new el.ownerDocument.defaultView.MouseEvent('click', { bubbles: true }));

async function login(w, user, pin) {
  const u = await waitFor(() => $(w, 'input[placeholder=Username]'), 'login form');
  type(w, u, user); type(w, $(w, 'input[placeholder=PIN]'), pin);
  click(withText(w, 'button', 'Sign in'));
}

(async () => {
  // ---------------- pharmacist ----------------
  let w = await open();
  await login(w, 'phil', 'phil-pin-1');
  await waitFor(() => $(w, 'header') && $(w, 'header').textContent.includes('phil (pharmacist) at MAIN'), 'header shows who/where');
  ok(true, 'logged in; header shows user, role and branch');
  ok(!!withText(w, 'nav button', 'Report'), 'pharmacist sees the Report tab');

  const search = await waitFor(() => $(w, 'input[placeholder^="Search medicines"]'), 'sell view');
  type(w, search, 'Parac');
  const row = await waitFor(() => withText(w, 'tbody tr.click', 'Paracetamol 500mg'), 'search result');
  ok(!withText(w, 'tbody tr.click', 'Amoxicillin'), 'search filters the list');
  click(row);
  await waitFor(() => $(w, '#total') && $(w, '#total').textContent === '5.00', 'cart total 5.00');
  ok(true, 'clicking a medicine adds it to the cart; total is 5.00');

  const cust = $$(w, 'select').find((s) => s.textContent.includes('Walk-in'));
  type(w, cust, '1');
  type(w, search, 'Amoxi');
  click(await waitFor(() => withText(w, 'tbody tr.click', 'Amoxicillin 500mg'), 'amoxicillin row'));
  const warn = await waitFor(() => withText(w, '.note.bad', 'ALLERGY'), 'live allergy warning');
  ok(warn.textContent.includes('Achieng Otieno'), 'allergy warning appears live as the basket changes');
  ok(!$(w, 'input[placeholder^="Pharmacist: reason"]'), 'no override box before the sale is attempted');

  type(w, $(w, 'input[placeholder^="Prescription ref"]'), 'RX-UI-1');
  click(withText(w, 'button', 'Complete sale'));
  const reason = await waitFor(() => $(w, 'input[placeholder^="Pharmacist: reason"]'), 'override box after 409');
  ok(!!withText(w, '.note.warn', 'override'), 'sale is stopped and the pharmacist is offered an override');
  click(withText(w, 'button', 'Override and sell'));
  await waitFor(() => withText(w, '.note.warn, .note.bad', 'override'), 'blank reason message').catch(() => {});
  ok(!withText(w, '.note.good', 'Sale #'), 'blank override reason does not sell');
  const reason2 = $(w, 'input[placeholder^="Pharmacist: reason"]');
  type(w, reason2, 'Prescriber confirmed; tolerated before');
  click(withText(w, 'button', 'Override and sell'));
  const good = await waitFor(() => withText(w, '.note.good', 'Sale #'), 'sale success');
  ok(good.textContent.includes('Total 20.50'), 'override sale completes (' + good.textContent.trim() + ')');
  ok(!!withText(w, '.note.warn', 'Safety override: Prescriber confirmed'), 'receipt shows the safety override');
  const printReceipt = withText(w, 'button', 'Print receipt');
  ok(!!printReceipt, 'completed sale provides a receipt print action');
  click(printReceipt);
  ok(w.__printCalled === true, 'receipt print action opens the browser print flow');
  ok(!$(w, '#total') || $(w, '#total').textContent === '0.00', 'cart is cleared after the sale');

  click(withText(w, 'nav button', 'Sales'));
  click(await waitFor(() => $(w, 'tbody tr.click'), 'sales list row'));
  await waitFor(() => withText(w, 'h2', 'Return items'), 'return form');
  ok(true, 'sales tab lists sales; opening one shows the receipt and a return form');
  const rq = $$(w, 'input[type=number]')[0]; type(w, rq, '1'); 
  type(w, $(w, 'input[placeholder="Reason for return"]'), 'UI test');
  click(withText(w, 'button', 'Refund'));
  const refund = await waitFor(() => withText(w, '.note.good', 'Refund'), 'refund result');
  ok(refund.textContent.includes('not restocked'), 'return refunds and is NOT restocked by default (' + refund.textContent.trim() + ')');

  click(withText(w, 'nav button', 'Report'));
  await waitFor(() => withText(w, '.kpi', 'Gross profit'), 'report KPIs');
  ok(true, 'report tab shows the daily figures');
  click(withText(w, 'button', 'Export CSV'));
  ok(w.__downloads.some((d) => d.filename.startsWith('daily-report-') && d.href.includes('Gross%20profit')),
    'daily report exports a dated CSV summary');

  click(withText(w, 'nav button', 'Alerts'));
  await waitFor(() => withText(w, 'h2', 'Low stock'), 'alerts'); ok(true, 'alerts tab renders');
  const writeOffButton = withText(w, 'button', 'Write off expired stock');
  ok(!!writeOffButton && writeOffButton.disabled, 'expired stock write-off is disabled when no expired stock exists');
  click(withText(w, 'nav button', 'Stock'));
  await waitFor(() => withText(w, 'th', 'Batch'), 'stock'); ok(true, 'stock tab renders');
  click(withText(w, 'nav button', 'Purchasing'));
  await waitFor(() => withText(w, 'h2', 'Suppliers'), 'purchasing view');
  await waitFor(() => withText(w, 'td', 'Kisumu Wholesale'), 'supplier list');
  ok(true, 'purchasing tab loads supplier and purchase order workflows');

  click(withText(w, 'nav button', 'Medicines'));
  await waitFor(() => withText(w, 'h2', 'Register medicine'), 'medicine registration form');
  type(w, $(w, 'input[placeholder^="Medicine name"]'), 'Cetirizine UI 10mg');
  type(w, $(w, 'input[placeholder^="Generic name"]'), 'Cetirizine');
  type(w, $(w, 'input[placeholder^="Category"]'), 'Antihistamine');
  type(w, $(w, 'input[placeholder^="Selling price"]'), '12.50');
  type(w, $(w, 'input[placeholder="Barcode (optional)"]'), 'CET-UI-001');
  click(withText(w, 'button', 'Add medicine'));
  await waitFor(() => withText(w, 'td', 'Cetirizine UI 10mg'), 'new medicine in catalogue');
  ok(true, 'pharmacist registers a medicine from the browser');

  click(withText(w, 'nav button', 'Stock'));
  await waitFor(() => withText(w, 'h2', 'Physical stock count'), 'physical stock count form');
  const batchSelect = $$(w, 'select').find((el) => el.textContent.includes('Paracetamol 500mg') && el.textContent.includes('P-1'));
  type(w, batchSelect, 'Paracetamol 500mg::P-1');
  type(w, $(w, 'input[placeholder="Counted quantity"]'), '99');
  type(w, $(w, 'input[placeholder^="Stock count note"]'), 'Browser count test');
  click(withText(w, 'button', 'Save stock count'));
  await waitFor(() => withText(w, '.note.good', 'Stock count saved'), 'stock count saved');
  ok(true, 'physical stock count records the batch correction in the browser');

  const adjustmentSelect = $$(w, 'select').filter((el) => el.textContent.includes('Paracetamol 500mg') && el.textContent.includes('P-1'))[1];
  type(w, adjustmentSelect, 'Paracetamol 500mg::P-1');
  type(w, $(w, 'input[placeholder="Change in quantity (e.g. -3)"]'), '-1');
  type(w, $(w, 'input[placeholder="Reason (required)"]'), 'Damaged pack');
  click(withText(w, 'button', 'Save adjustment'));
  await waitFor(() => {
    const row = withText(w, 'tbody tr', 'Paracetamol 500mg');
    return row && row.textContent.includes('98');
  }, 'adjusted stock quantity');
  ok(true, 'manual stock adjustment updates stock and refreshes the browser view');

  click(withText(w, 'nav button', 'Sell'));
  await waitFor(() => $(w, 'input[placeholder="Scan barcode and press Enter"]'), 'POS barcode scanner input');
  type(w, $(w, 'input[placeholder="Scan barcode and press Enter"]'), 'CET-UI-001');
  $(w, 'input[placeholder="Scan barcode and press Enter"]').dispatchEvent(new w.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  await waitFor(() => withText(w, 'td', 'Cetirizine UI 10mg'), 'barcode item added to cart');
  ok(true, 'POS scanner finds the medicine by barcode');

  // XSS: hostile customer data must be shown as text, never executed or parsed as HTML
  const tok = w.sessionStorage.getItem('pharmacy-token:legacy');
  const evil = '<img src=x onerror="window.__xss=1"><script>window.__xss=2</script>';
  const r = await fetch(BASE + '/api/customers', { method: 'POST', headers: { Authorization: 'Bearer ' + tok }, body: JSON.stringify({ name: evil, phone: '"><svg onload=window.__xss=3>' }) });
  ok(r.status === 201, 'hostile customer record accepted as plain data');
  click(withText(w, 'nav button', 'Customers'));
  await waitFor(() => withText(w, 'td', '<img src=x'), 'hostile name rendered');
  await sleep(200);
  ok(w.__xss === undefined, 'no script from customer data executed');
  ok(!$(w, 'img[src="x"]') && !$(w, 'svg[onload]'), 'customer data was not parsed as HTML');
  ok(withText(w, 'td', '<img src=x').textContent === evil, 'it is displayed literally, character for character');

  click(withText(w, 'button', 'Log out'));
  await waitFor(() => $(w, 'input[placeholder=Username]'), 'back at login');
  ok(w.sessionStorage.getItem('token') === null, 'logout clears the token');
  const res = await fetch(BASE + '/api/me', { headers: { Authorization: 'Bearer ' + tok } });
  ok(res.status === 401, 'the old token no longer works on the server');
  w.close();

  // ---------------- assistant ----------------
  w = await open();
  await login(w, 'amy', 'amy-pin-1');
  await waitFor(() => $(w, 'header') && $(w, 'header').textContent.includes('amy (assistant)'), 'assistant header');
  ok(!withText(w, 'nav button', 'Report'), 'assistant does not see the Report tab');
  const s2 = await waitFor(() => $(w, 'input[placeholder^="Search medicines"]'), 'sell view (amy)');
  type(w, $$(w, 'select').find((s) => s.textContent.includes('Walk-in')), '1');
  type(w, s2, 'Amoxi');
  click(await waitFor(() => withText(w, 'tbody tr.click', 'Amoxicillin 500mg'), 'row'));
  await waitFor(() => withText(w, '.note.bad', 'ALLERGY'), 'warning for assistant');
  type(w, $(w, 'input[placeholder^="Prescription ref"]'), 'RX-UI-2');
  click(withText(w, 'button', 'Complete sale'));
  await waitFor(() => withText(w, '.note.warn', 'pharmacist must review'), 'assistant told to ask a pharmacist');
  ok(!$(w, 'input[placeholder^="Pharmacist: reason"]'), 'assistant is offered NO override box');
  w.close();

  // ---------------- administrator branch management ----------------
  w = await open((win) => { win.confirm = () => true; });
  await login(w, 'grace', 'admin-pin-1');
  await waitFor(() => $(w, 'header') && $(w, 'header').textContent.includes('grace (admin)'), 'admin header');
  const branchPicker = Array.from(w.document.querySelectorAll('select')).find((sel) => sel.textContent.includes('Choose branch'));
  type(w, branchPicker, 'MAIN');
  click(await waitFor(() => withText(w, 'nav button', 'Pharmacy profile'), 'admin pharmacy profile tab'));
  await waitFor(() => withText(w, 'h2', 'Pharmacy profile'), 'pharmacy profile form');
  type(w, $(w, 'input[aria-label="Pharmacy / business name"]'), 'Nabibia Community Pharmacy');
  type(w, $(w, 'input[aria-label="Physical address"]'), 'Kisumu');
  type(w, $(w, 'input[aria-label="Receipt footer message"]'), 'Thank you for choosing us');
  click(withText(w, 'button', 'Save pharmacy profile'));
  await waitFor(() => withText(w, '.note.good', 'Pharmacy profile saved'), 'profile saved');
  const profileToken = w.sessionStorage.getItem('pharmacy-token:legacy');
  const profileResponse = await fetch(BASE + '/api/pharmacy/profile', { headers: { Authorization: 'Bearer ' + profileToken } });
  const savedProfile = await profileResponse.json();
  ok(savedProfile.pharmacy_name === 'Nabibia Community Pharmacy' && savedProfile.address === 'Kisumu',
    'admin pharmacy profile is saved for receipt branding');
  click(withText(w, 'nav button', 'Sell'));
  const adminSearch = await waitFor(() => $(w, 'input[placeholder^="Search medicines"]'), 'admin POS');
  type(w, adminSearch, 'Paracetamol');
  click(await waitFor(() => withText(w, 'tbody tr.click', 'Paracetamol 500mg'), 'admin medicine row'));
  click(withText(w, 'button', 'Complete sale'));
  await waitFor(() => withText(w, 'h2', 'Nabibia Community Pharmacy'), 'branded receipt header');
  ok(!!withText(w, '.receipt-print', 'Nabibia Community Pharmacy') &&
    !!withText(w, '.receipt-print', 'Thank you for choosing us'),
    'printed sale receipt includes pharmacy identity and configured footer');


  click(await waitFor(() => withText(w, 'nav button', 'Staff'), 'admin staff tab'));
  await waitFor(() => withText(w, 'h2', 'Branch management'), 'branch management panel');
  type(w, $(w, 'input[placeholder="Branch code (e.g. NAI)"]'), 'NEW');
  type(w, $(w, 'input[placeholder="Branch name"]'), 'New Branch');
  click(withText(w, 'button', 'Add branch'));
  await waitFor(() => withText(w, 'tbody tr', 'NEW'), 'new branch appears');
  ok(true, 'admin creates a branch from the browser');
  let newBranchRow = () => withText(w, 'tbody tr', 'NEW');
  click(newBranchRow().querySelector('button'));
  await waitFor(() => newBranchRow() && newBranchRow().textContent.includes('Closed'), 'branch closed');
  ok(true, 'admin closes an empty branch from the browser');
  click(newBranchRow().querySelector('button'));
  await waitFor(() => newBranchRow() && newBranchRow().textContent.includes('Open'), 'branch reopened');
  ok(true, 'admin reopens a branch from the browser');

  type(w, $(w, 'input[placeholder="Username"]'), 'webuser');
  type(w, $(w, 'input[placeholder="Full name"]'), 'Web User');
  type(w, $(w, 'input[placeholder="Temporary PIN (min 6)"]'), 'web-pin-1');
  const staffBranchPicker = $$(w, 'select').find((sel) => sel.textContent.includes('Any branch'));
  type(w, staffBranchPicker, 'MAIN');
  click(withText(w, 'button', 'Add staff'));
  await waitFor(() => withText(w, 'tbody tr', 'webuser'), 'new staff account appears');
  ok(true, 'admin creates a staff account and assigns a branch in the browser');
  click(await waitFor(() => withText(w, 'nav button', 'Audit log'), 'admin audit log tab'));
  await waitFor(() => withText(w, 'h2', 'Audit log'), 'audit log screen');
  const auditStatus = await waitFor(() => $(w, '.note.good, .note.bad'), 'audit integrity status response');
  console.log('AUDIT STATUS: ' + auditStatus.textContent);
  ok(auditStatus.classList.contains('good') && auditStatus.textContent.includes('Audit chain verified'),
    'admin audit chain verifies successfully');
  ok(!!withText(w, 'tbody tr', 'pharmacy.profile.update'),
    'admin audit screen shows the pharmacy profile update');
  w.close();

  // ---------------- dead token ----------------
  w = await open((win) => win.sessionStorage.setItem('token', 'not-a-real-token'));
  await waitFor(() => $(w, 'input[placeholder=Username]'), 'login shown for a dead token');
  ok(true, 'a stale token in the browser falls back to the login screen');
  w.close();

  console.log(`\nUI checks: passed=${pass} failed=${fail}`);
  process.exit(fail ? 1 : 0);
})().catch((e) => { console.log('ERROR ' + e.message); process.exit(2); });
