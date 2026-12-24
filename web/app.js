'use strict';
// All data is inserted with textContent/DOM APIs (never innerHTML), and the server sends a strict CSP.
const root = document.getElementById('app');
const pathParts = window.location.pathname.split('/').filter(Boolean);
const TENANT_SLUG = pathParts[0] === 'p' ? (pathParts[1] || '') : '';
const BASE_PATH = TENANT_SLUG ? '/p/' + encodeURIComponent(TENANT_SLUG) : '';
const TOKEN_KEY = 'pharmacy-token:' + (TENANT_SLUG || 'legacy');
const BRANCH_KEY = 'pharmacy-branch:' + (TENANT_SLUG || 'legacy');
const S = {
  token: sessionStorage.getItem(TOKEN_KEY),
  branch: sessionStorage.getItem(BRANCH_KEY) || '',
  me: null, profile: null, tab: 'sell', cart: [], customers: [], medicines: [], timer: null,
};
const money = (c) => (c / 100).toFixed(2);
function downloadCsv(filename, headers, rows) {
  const cell = (value) => '"' + String(value == null ? '' : value).replace(/"/g, '""') + '"';
  const csv = [headers, ...rows].map((row) => row.map(cell).join(',')).join('\r\n');
  const link = h('a', { href: 'data:text/csv;charset=utf-8,' + encodeURIComponent('\uFEFF' + csv), download: filename });
  document.body.append(link);
  link.click();
  link.remove();
}
const ROLE = { assistant: 0, pharmacist: 1, admin: 2 };
const atLeast = (r) => S.me && ROLE[S.me.role] >= ROLE[r];

function h(tag, attrs, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (k === 'class') e.className = v;
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (k === 'value') e.value = v;
    else if (v === true) e.setAttribute(k, '');
    else if (v !== false && v != null) e.setAttribute(k, v);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid == null || kid === false) continue;
    e.append(kid.nodeType ? kid : document.createTextNode(String(kid)));
  }
  return e;
}
const note = (kind, text) => h('div', { class: 'note ' + kind }, text);

async function api(method, path, body) {
  const headers = {};
  if (S.token) headers['Authorization'] = 'Bearer ' + S.token;
  if (S.branch) headers['X-Branch'] = S.branch;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const res = await fetch(BASE_PATH + '/api/' + path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  let data = null;
  try { data = await res.json(); } catch (_) { /* no body */ }
  if (res.status === 401 && path !== 'login') { endLocal(); throw new Error('Please log in again.'); }
  if (!res.ok) {
    const err = new Error((data && data.error) || 'Error ' + res.status);
    err.status = res.status; err.warnings = data && data.warnings;
    throw err;
  }
  return data;
}

function endLocal() {
  S.token = null; S.me = null; S.cart = [];
  sessionStorage.removeItem(TOKEN_KEY);
  showLogin();
}

// ---------- login ----------
function showLogin(message) {
  const user = h('input', { placeholder: 'Username', autocomplete: 'username', autofocus: true });
  const pin = h('input', { placeholder: 'PIN', type: 'password', autocomplete: 'current-password' });
  const out = h('div');
  const go = async () => {
    out.replaceChildren();
    try {
      const r = await api('POST', 'login', { username: user.value.trim(), pin: pin.value });
      S.token = r.token; S.me = r.me; S.cart = [];
      sessionStorage.setItem(TOKEN_KEY, r.token);
      showApp();
    } catch (e) { pin.value = ''; out.replaceChildren(note('bad', e.message)); }
  };
  pin.addEventListener('keydown', (e) => { if (e.key === 'Enter') go(); });
  root.replaceChildren(h('div', { class: 'login card' },
    h('h2', {}, 'Pharmacy sign in'), message ? note('warn', message) : null,
    user, pin, h('button', { class: 'primary', onclick: go }, 'Sign in'), out));
}

// ---------- shell ----------
const TABS = [['sell', 'Sell', 'assistant'], ['catalog', 'Medicines', 'pharmacist'], ['stock', 'Stock', 'assistant'], ['alerts', 'Alerts', 'assistant'],
  ['customers', 'Customers', 'assistant'], ['sales', 'Sales', 'assistant'], ['purchasing', 'Purchasing', 'pharmacist'], ['report', 'Report', 'pharmacist'], ['staff', 'Staff', 'admin'], ['profile', 'Pharmacy profile', 'admin'], ['audit', 'Audit log', 'admin']];

function showApp() {
  const nav = h('nav', { 'aria-label': 'Main navigation' }, TABS.filter((t) => atLeast(t[2])).map(([id, label]) =>
    h('button', { class: S.tab === id ? 'on' : '', onclick: () => { S.tab = id; showApp(); } }, label)));
  const main = h('main');
  const sidebar = h('aside', { class: 'sidebar' }, nav);
  const layout = h('div', { class: 'app-layout' }, sidebar, main);
  const toggle = h('button', {
    class: 'menu-toggle', type: 'button', 'aria-expanded': 'true',
    onclick: () => {
      layout.classList.toggle('sidebar-collapsed');
      toggle.setAttribute('aria-expanded', String(!layout.classList.contains('sidebar-collapsed')));
    }
  }, '☰ Menu');
  const header = h('header', {}, h('strong', { class: 'brand' }, 'Pharmacy'), toggle, whoBox());
  root.replaceChildren(header, layout);
  const views = { sell: viewSell, catalog: viewCatalog, stock: viewStock, alerts: viewAlerts, customers: viewCustomers, sales: viewSales, purchasing: viewPurchasing, report: viewReport, staff: viewStaff, profile: viewPharmacyProfile, audit: viewAudit };
  if (S.me.role === 'admin' && !S.me.branch && S.me.branches.length > 1 && !S.branch) {
    main.append(note('warn', 'Choose a branch (top right) to continue.'));
    return;
  }
  views[S.tab](main).catch((e) => main.prepend(note('bad', e.message)));
}

function whoBox() {
  const kids = [];
  if (S.me.role === 'admin' && !S.me.branch && S.me.branches.length > 1) {
    const sel = h('select', { onchange: () => { S.branch = sel.value; sessionStorage.setItem(BRANCH_KEY, S.branch); S.cart = []; showApp(); } },
      h('option', { value: '' }, 'Choose branch...'),
      S.me.branches.map((b) => h('option', { value: b.code, selected: b.code === S.branch }, b.code + ' ' + b.name)));
    kids.push(sel);
  }
  const where = S.me.branch || S.branch || '';
  kids.push(h('span', {}, S.me.username + ' (' + S.me.role + ')' + (where ? ' at ' + where : '')));
  kids.push(h('button', { onclick: async () => { try { await api('POST', 'logout'); } catch (_) { /* ignore */ } sessionStorage.removeItem(BRANCH_KEY); endLocal(); } }, 'Log out'));
  return h('div', { class: 'who row' }, kids);
}

function table(headers, rows, opts = {}) {
  return h('table', {},
    h('thead', {}, h('tr', {}, headers.map((x, i) => h('th', { class: (opts.num || []).includes(i) ? 'num' : '' }, x)))),
    h('tbody', {}, rows.length ? rows : h('tr', {}, h('td', { colspan: headers.length, class: 'muted' }, 'Nothing to show'))));
}
const tr = (cells, onclick, nums = []) => h('tr', onclick ? { class: 'click', onclick } : {}, cells.map((c, i) => h('td', { class: nums.includes(i) ? 'num' : '' }, c)));

// ---------- sell ----------
async function viewSell(main) {
  const [meds, customers] = await Promise.all([api('GET', 'medicines'), api('GET', 'customers')]);
  S.medicines = meds; S.customers = customers;
  const search = h('input', { placeholder: 'Search medicines...', oninput: () => drawList() });
  const scan = h('input', { placeholder: 'Scan barcode and press Enter', onkeydown: async (e) => {
    if (e.key !== 'Enter') return;
    const code = scan.value.trim();
    if (!code) return;
    try {
      const found = await api('GET', 'medicines?q=' + encodeURIComponent(code));
      const exact = found.find((m) => m.barcode === code);
      if (!exact) { msg.replaceChildren(note('warn', 'No medicine matches barcode ' + code + '.')); return; }
      addToCart(exact); scan.value = ''; msg.replaceChildren(note('good', exact.name + ' added to the sale.'));
    } catch (err) { msg.replaceChildren(note('bad', err.message)); }
  } });
  const list = h('div', { class: 'scroll' });
  const cartBox = h('div');
  const warnBox = h('div');
  const msg = h('div');
  const cust = h('select', { onchange: () => { scheduleCheck(); } },
    h('option', { value: '' }, 'Walk-in (no customer)'),
    customers.map((c) => h('option', { value: c.id }, '#' + c.id + ' ' + c.name)));
  const rx = h('input', { placeholder: 'Prescription ref (if required)' });
  let overrideBox = null;

  function drawList() {
    const q = search.value.trim().toLowerCase();
    const shown = meds.filter((m) => !q || (m.name + ' ' + (m.generic || '') + ' ' + (m.category || '') + ' ' + (m.barcode || '')).toLowerCase().includes(q));
    list.replaceChildren(table(['Medicine', 'Price', 'Stock', ''], shown.slice(0, 200).map((m) =>
      h('tr', { class: 'click', onclick: () => addToCart(m) },
        h('td', {}, m.name, ' ', m.type !== 'otc' ? h('span', { class: 'tag ' + m.type }, m.type === 'rx' ? 'Rx' : 'Controlled') : null,
          m.generic ? h('div', { class: 'muted' }, m.generic) : null),
        h('td', { class: 'num' }, money(m.price_cents)), h('td', { class: 'num' }, m.stock), h('td', {}, '+'))), { num: [1, 2] }));
  }
  function addToCart(m) {
    const line = S.cart.find((l) => l.name === m.name);
    if (line) line.qty += 1; else S.cart.push({ name: m.name, qty: 1, price: m.price_cents, type: m.type });
    drawCart(); scheduleCheck();
  }
  function items() { return S.cart.map((l) => ({ medicine: l.name, qty: l.qty })); }
  function drawCart() {
    const total = S.cart.reduce((a, l) => a + l.qty * l.price, 0);
    const rows = S.cart.map((l, i) => h('tr', {},
      h('td', {}, l.name),
      h('td', {}, h('input', { type: 'number', min: '1', value: l.qty, oninput: (e) => { l.qty = Math.max(1, parseInt(e.target.value, 10) || 1); drawTotal(); scheduleCheck(); } })),
      h('td', { class: 'num' }, money(l.price)),
      h('td', {}, h('button', { class: 'danger', onclick: () => { S.cart.splice(i, 1); drawCart(); scheduleCheck(); } }, 'x'))));
    cartBox.replaceChildren(table(['Item', 'Qty', 'Price', ''], rows, { num: [2] }), h('p', { class: 'row' }, h('strong', {}, 'Total ', h('span', { id: 'total' }, money(total)))));
  }
  function drawTotal() { const t = document.getElementById('total'); if (t) t.textContent = money(S.cart.reduce((a, l) => a + l.qty * l.price, 0)); }
  function showWarnings(ws, canOverride) {
    const typed = overrideBox ? overrideBox.value : '';
    warnBox.replaceChildren();
    overrideBox = null;
    if (!ws || !ws.length) return;
    warnBox.append(h('div', { class: 'note bad' }, h('strong', {}, 'Safety warnings'),
      h('ul', { class: 'warnlist' }, ws.map((w) => h('li', {}, w.message)))));
    if (canOverride) {
      overrideBox = h('input', { placeholder: 'Pharmacist: reason for overriding', size: 40, value: typed });
      warnBox.append(h('div', { class: 'row' }, overrideBox, h('button', { class: 'danger', onclick: () => sell(true) }, 'Override and sell')));
    }
  }
  function scheduleCheck() {
    clearTimeout(S.timer);
    if (!S.cart.length) { warnBox.replaceChildren(); return; }
    S.timer = setTimeout(async () => {
      try {
        const r = await api('POST', 'sales/check', { items: items(), customer_id: cust.value ? Number(cust.value) : null });
        if (!warnBox.isConnected) return;
        showWarnings(r.warnings, false);
      } catch (e) {
        if (!warnBox.isConnected) return;
        warnBox.replaceChildren(note('bad', e.message));
      }
    }, 250);
  }
  async function sell(override) {
    msg.replaceChildren();
    if (!S.cart.length) { msg.append(note('warn', 'The cart is empty.')); return; }
    const body = { items: items(), customer_id: cust.value ? Number(cust.value) : null, rx: rx.value.trim() || null };
    if (override) body.override_reason = overrideBox ? overrideBox.value.trim() : '';
    try {
      const r = await api('POST', 'sales', body);
      S.cart = []; rx.value = ''; warnBox.replaceChildren();
      drawCart();
      msg.replaceChildren(note('good', 'Sale #' + r.sale_id + ' recorded. Total ' + money(r.total_cents) + '.'), receiptView(r));
      api('GET', 'medicines').then((m) => { meds.length = 0; meds.push(...m); drawList(); }).catch(() => {});
    } catch (e) {
      if (e.status === 409) { showWarnings(e.warnings, atLeast('pharmacist')); msg.replaceChildren(note('warn', atLeast('pharmacist') ? 'Review the warnings. You can override with a reason.' : 'A pharmacist must review these warnings.')); }
      else msg.replaceChildren(note('bad', e.message));
    }
  }
  main.append(h('div', { class: 'grid' },
    h('div', { class: 'card' }, h('h2', {}, 'Medicines'), scan, search, list),
    h('div', { class: 'card' }, h('h2', {}, 'Sale'), h('div', { class: 'row' }, cust, rx), cartBox, warnBox,
      h('div', { class: 'row' }, h('button', { class: 'primary', onclick: () => sell(false) }, 'Complete sale')), msg)));
  drawList(); drawCart();
}

function receiptView(r) {
  const p = S.profile || {};
  return h('div', { class: 'card receipt-print' },
    p.pharmacy_name ? h('h2', {}, p.pharmacy_name) : h('h2', {}, 'Receipt #' + r.sale_id),
    p.pharmacy_name ? h('div', { class: 'muted' }, 'Receipt #' + r.sale_id) : null,
    p.address ? h('div', {}, p.address) : null,
    p.phone ? h('div', {}, 'Tel: ' + p.phone) : null,
    p.email ? h('div', {}, p.email) : null,
    p.kra_pin ? h('div', {}, 'KRA PIN: ' + p.kra_pin) : null,
    p.license_no ? h('div', {}, 'Pharmacy licence: ' + p.license_no) : null,
    h('div', { class: 'muted' }, r.date + ' - ' + r.branch + (r.served_by ? ' - served by ' + r.served_by : '')),
    r.customer ? h('div', {}, 'Customer: ' + r.customer) : null,
    r.prescription_ref ? h('div', {}, 'Prescription: ' + r.prescription_ref) : null,
    r.safety_override ? note('warn', 'Safety override: ' + r.safety_override) : null,
    table(['Item', 'Qty', 'Price', 'Total'], r.lines.map((l) => tr([l.medicine, l.quantity, money(l.unit_price_cents), money(l.quantity * l.unit_price_cents)], null, [1, 2, 3])), { num: [1, 2, 3] }),
    h('p', {}, h('strong', {}, 'TOTAL ' + money(r.total_cents))),
    p.receipt_footer ? h('p', {}, p.receipt_footer) : null,
    h('button', { class: 'secondary print-receipt', onclick: () => window.print() }, 'Print receipt'));
}

// ---------- medicine catalogue ----------
async function viewCatalog(main) {
  const out = h('div');
  const name = h('input', { placeholder: 'Medicine name (e.g. Cetirizine 10mg)' });
  const generic = h('input', { placeholder: 'Generic name (optional)' });
  const category = h('input', { placeholder: 'Category (optional)' });
  const barcode = h('input', { placeholder: 'Barcode (optional)' });
  const price = h('input', { placeholder: 'Selling price (e.g. 25.00)' });
  const reorder = h('input', { type: 'number', min: '0', value: '10', placeholder: 'Reorder level' });
  const rx = h('input', { type: 'checkbox' });
  const controlled = h('input', { type: 'checkbox' });
  const list = h('div');
  let medicinesData = [];
  async function refresh() {
    medicinesData = await api('GET', 'medicines');
    list.replaceChildren(table(['Medicine', 'Generic', 'Category', 'Barcode', 'Price', 'Stock', 'Type'],
      medicinesData.map((m) => tr([m.name, m.generic || '—', m.category || '—', m.barcode || '—', money(m.price_cents), m.stock, m.type]))));
  }
  const save = async () => {
    out.replaceChildren();
    try {
      await api('POST', 'medicines', { name: name.value, generic: generic.value, category: category.value, barcode: barcode.value,
        price: price.value, reorder_level: Number(reorder.value), rx: rx.checked, controlled: controlled.checked });
      name.value = ''; generic.value = ''; category.value = ''; barcode.value = ''; price.value = '';
      out.replaceChildren(note('good', 'Medicine added to the catalogue.'));
      await refresh();
    } catch (e) { out.replaceChildren(note('bad', e.message)); }
  };
  main.append(
    h('div', { class: 'card' }, h('h2', {}, 'Register medicine'),
      h('div', { class: 'row' }, name, generic, category, barcode),
      h('div', { class: 'row' }, price, reorder,
        h('label', {}, rx, ' Prescription required'),
        h('label', {}, controlled, ' Controlled medicine'),
        h('button', { class: 'primary', onclick: save }, 'Add medicine')),
      out),
    h('div', { class: 'card' }, h('div', { class: 'row' }, h('h2', {}, 'Medicine catalogue'),
      h('button', { class: 'secondary', onclick: () => downloadCsv('medicine-catalogue.csv',
        ['Medicine', 'Generic name', 'Category', 'Barcode', 'Selling price', 'Stock', 'Type'],
        medicinesData.map((m) => [m.name, m.generic, m.category, m.barcode, money(m.price_cents), m.stock, m.type])) }, 'Export CSV')), list));
  await refresh();
}

// ---------- stock / alerts ----------
async function viewStock(main) {
  const rows = await api('GET', 'stock');
  const options = () => rows.map((b) => h('option', { value: b.medicine + '::' + b.batch }, b.medicine + ' — ' + b.batch + ' (system: ' + b.quantity + ')'));
  const batch = h('select', {}, options());
  const counted = h('input', { type: 'number', min: '0', placeholder: 'Counted quantity' });
  const reason = h('input', { placeholder: 'Stock count note (optional)' });
  const msg = h('div');
  const count = async () => {
    if (!counted.value.trim()) { msg.replaceChildren(note('bad', 'Enter the quantity physically counted.')); return; }
    if (!batch.value) { msg.replaceChildren(note('bad', 'There are no stock batches to count.')); return; }
    const [medicine, batchNo] = batch.value.split('::');
    try {
      const r = await api('POST', 'stock/count', { medicine, batch: batchNo, counted: Number(counted.value), note: reason.value });
      msg.replaceChildren(note('good', 'Stock count saved. System ' + r.system_qty + ', counted ' + r.counted + ', adjustment ' + (r.delta > 0 ? '+' : '') + r.delta + '.'));
      const fresh = await api('GET', 'stock');
      batch.replaceChildren(...fresh.map((b) => h('option', { value: b.medicine + '::' + b.batch }, b.medicine + ' — ' + b.batch + ' (system: ' + b.quantity + ')')));
    } catch (e) { msg.replaceChildren(note('bad', e.message)); }
  };
  const adjustBatch = h('select', {}, options());
  const delta = h('input', { type: 'number', placeholder: 'Change in quantity (e.g. -3)' });
  const adjustmentReason = h('input', { placeholder: 'Reason (required)' });
  const adjustmentMsg = h('div');
  const adjust = async () => {
    const change = Number(delta.value);
    if (!adjustBatch.value) { adjustmentMsg.replaceChildren(note('bad', 'Choose a stock batch.')); return; }
    if (!Number.isInteger(change) || change === 0) { adjustmentMsg.replaceChildren(note('bad', 'Enter a non-zero whole-number adjustment.')); return; }
    if (!adjustmentReason.value.trim()) { adjustmentMsg.replaceChildren(note('bad', 'A reason is required.')); return; }
    const [medicine, batchNo] = adjustBatch.value.split('::');
    try {
      const result = await api('POST', 'stock/adjust', { medicine, batch: batchNo, delta: change, reason: adjustmentReason.value });
      adjustmentMsg.replaceChildren(note('good', 'Stock adjusted by ' + (result.delta > 0 ? '+' : '') + result.delta + '. Remaining quantity: ' + result.quantity + '.'));
      delta.value = ''; adjustmentReason.value = '';
      showApp();
    } catch (e) { adjustmentMsg.replaceChildren(note('bad', e.message)); }
  };
  const panels = [h('div', { class: 'card' },
    h('div', { class: 'row' }, h('h2', {}, 'Stock by batch'),
      h('button', { class: 'secondary', onclick: () => downloadCsv('stock-by-batch.csv',
        ['Medicine', 'Batch', 'Expiry', 'Quantity', 'Expired'],
        rows.map((b) => [b.medicine, b.batch, b.expiry, b.quantity, b.expired ? 'yes' : 'no'])) }, 'Export CSV')),
    table(['Medicine', 'Batch', 'Expiry', 'Qty'], rows.map((b) => tr([b.medicine, b.batch, b.expiry + (b.expired ? '  EXPIRED' : ''), b.quantity], null, [3])), { num: [3] }))];
  if (atLeast('pharmacist')) {
    panels.push(
      h('div', { class: 'card' }, h('h2', {}, 'Physical stock count'),
        h('p', { class: 'muted' }, 'Choose a batch and enter the quantity physically counted. Differences are recorded in the stock ledger.'),
        h('div', { class: 'row' }, batch, counted, reason, h('button', { class: 'primary', disabled: rows.length === 0, onclick: count }, 'Save stock count')), msg),
      h('div', { class: 'card' }, h('h2', {}, 'Manual stock adjustment'),
        h('p', { class: 'muted' }, 'Record damaged, missing or corrected stock. Every change needs a reason and is added to the stock ledger. Use a negative number to remove stock.'),
        h('div', { class: 'row' }, adjustBatch, delta, adjustmentReason, h('button', { class: 'danger', disabled: rows.length === 0, onclick: adjust }, 'Save adjustment')), adjustmentMsg));
  }
  main.append(...panels);
}
async function viewAlerts(main) {
  const a = await api('GET', 'alerts');
  const ex = (v) => table(['Medicine', 'Batch', 'Expiry', 'Qty'], v.map((e) => tr([e.medicine, e.batch, e.expiry, e.quantity], null, [3])), { num: [3] });
  const msg = h('div');
  const writeOff = async () => {
    if (!a.expired.length) return;
    if (!window.confirm('Write off all expired stock in this branch? This permanently reduces on-hand quantities and records the action in the stock ledger.')) return;
    try {
      const result = await api('POST', 'stock/write-off-expired', {});
      msg.replaceChildren(note('good', 'Written off ' + result.total_units + ' units across ' + result.batches + ' expired batches.'));
      main.replaceChildren();
      await viewAlerts(main);
    } catch (e) { msg.replaceChildren(note('bad', e.message)); }
  };
  main.append(
    h('div', { class: 'card' }, h('h2', {}, 'Low stock'), table(['Medicine', 'In stock', 'Reorder at'], a.low_stock.map((l) => tr([l.medicine, l.in_stock, l.reorder_level], null, [1, 2])), { num: [1, 2] })),
    h('div', { class: 'card' }, h('h2', {}, 'Expiring within ' + a.days + ' days'), ex(a.expiring)),
    h('div', { class: 'card' }, h('h2', {}, 'Already expired: remove from shelves'), ex(a.expired),
      atLeast('pharmacist') ? h('div', { class: 'row' },
        h('button', { class: 'danger', disabled: a.expired.length === 0, onclick: writeOff }, 'Write off expired stock')) : null, msg));
}

// ---------- customers ----------
async function viewCustomers(main) {
  const custs = await api('GET', 'customers');
  const detail = h('div');
  const name = h('input', { placeholder: 'Name' }), phone = h('input', { placeholder: 'Phone' });
  const msg = h('div');
  const add = async () => {
    msg.replaceChildren();
    try { await api('POST', 'customers', { name: name.value, phone: phone.value }); showApp(); }
    catch (e) { msg.replaceChildren(note('bad', e.message)); }
  };
  main.append(h('div', { class: 'grid' },
    h('div', {}, h('div', { class: 'card' }, h('h2', {}, 'Add customer'), h('div', { class: 'row' }, name, phone, h('button', { class: 'primary', onclick: add }, 'Add')), msg),
      h('div', { class: 'card' }, h('h2', {}, 'Customers'), h('div', { class: 'scroll' },
        table(['#', 'Name', 'Phone'], custs.map((c) => tr([c.id, c.name, c.phone || ''], () => showAllergies(c, detail)))))),
    ), detail));
}
async function showAllergies(c, box) {
  if (!atLeast('pharmacist')) { box.replaceChildren(note('warn', 'Allergy records are visible to pharmacists.')); return; }
  const render = async () => {
    const list = await api('GET', 'customers/' + c.id + '/allergies');
    const sub = h('input', { placeholder: 'Substance (e.g. penicillin)' }), nt = h('input', { placeholder: 'Note' });
    const msg = h('div');
    box.replaceChildren(h('div', { class: 'card' }, h('h2', {}, 'Allergies: ' + c.name),
      table(['Substance', 'Note', ''], list.map((a) => h('tr', {}, h('td', {}, a.substance), h('td', {}, a.note || ''),
        h('td', {}, h('button', { class: 'danger', onclick: async () => { try { await api('DELETE', 'customers/' + c.id + '/allergies/' + encodeURIComponent(a.substance)); render(); } catch (e) { msg.replaceChildren(note('bad', e.message)); } } }, 'Remove'))))),
      h('div', { class: 'row' }, sub, nt, h('button', { class: 'primary', onclick: async () => { try { await api('POST', 'customers/' + c.id + '/allergies', { substance: sub.value, note: nt.value }); render(); } catch (e) { msg.replaceChildren(note('bad', e.message)); } } }, 'Record')), msg));
  };
  try { await render(); } catch (e) { box.replaceChildren(note('bad', e.message)); }
}

// ---------- sales & returns ----------
async function viewSales(main) {
  const date = h('input', { type: 'date', value: S.me.today, onchange: () => load() });
  const list = h('div'), detail = h('div');
  async function load() {
    detail.replaceChildren();
    const rows = await api('GET', 'sales?date=' + encodeURIComponent(date.value));
    list.replaceChildren(table(['#', 'Date', 'Customer', 'Total', 'Staff'], rows.map((s) => tr([s.id, s.date, s.customer || 'walk-in', money(s.total_cents), s.staff || ''], () => open(s.id), [3])), { num: [3] }));
  }
  async function open(id) {
    const r = await api('GET', 'sales/' + id);
    const kids = [receiptView(r)];
    if (atLeast('pharmacist')) {
      const qtys = r.lines.map((l) => h('input', { type: 'number', min: '0', max: l.quantity, value: 0 }));
      const reason = h('input', { placeholder: 'Reason for return', size: 30 });
      const restock = h('input', { type: 'checkbox' });
      const msg = h('div');
      kids.push(h('div', { class: 'card' }, h('h2', {}, 'Return items'),
        table(['Item', 'Return qty'], r.lines.map((l, i) => h('tr', {}, h('td', {}, l.medicine + ' (sold ' + l.quantity + ')'), h('td', {}, qtys[i])))),
        h('div', { class: 'row' }, reason, h('label', {}, restock, ' Put back on shelf (sealed, unexpired only)')),
        h('button', { class: 'primary', onclick: async () => {
          const items = r.lines.map((l, i) => ({ medicine: l.medicine, qty: parseInt(qtys[i].value, 10) || 0 })).filter((x) => x.qty > 0);
          try {
            const out = await api('POST', 'sales/' + id + '/returns', { items, reason: reason.value, restock: restock.checked });
            msg.replaceChildren(note('good', 'Refund ' + money(out.refund_cents) + (out.restocked ? ' (restocked)' : ' (not restocked)')));
          } catch (e) { msg.replaceChildren(note('bad', e.message)); }
        } }, 'Refund'), msg));
    }
    detail.replaceChildren(...kids);
  }
  main.append(h('div', { class: 'card' }, h('h2', {}, 'Sales on'), date, list), detail);
  await load();
}

// ---------- staff administration ----------
async function viewStaff(main) {
  const msg = h('div'), list = h('div');
  const staffUsername = h('input', { placeholder: 'Username' });
  const staffFullName = h('input', { placeholder: 'Full name' });
  const staffRole = h('select', {}, h('option', { value: 'assistant' }, 'Assistant'), h('option', { value: 'pharmacist' }, 'Pharmacist'), h('option', { value: 'admin' }, 'Admin'));
  const staffPin = h('input', { type: 'password', placeholder: 'Temporary PIN (min 6)', autocomplete: 'new-password' });
  const staffBranch = h('select', {}, h('option', { value: '' }, 'Any branch'));
  const branchMsg = h('div'), branchList = h('div');
  const branchCode = h('input', { placeholder: 'Branch code (e.g. NAI)' });
  const branchName = h('input', { placeholder: 'Branch name' });
  async function load() {
    const people = await api('GET', 'staff');
    list.replaceChildren(table(['Username', 'Name', 'Role', 'Branch', 'Status', 'PIN recovery'], people.map((person) => {
      const pin = h('input', { type: 'password', placeholder: 'New temporary PIN', autocomplete: 'new-password', minlength: '6', maxlength: '256' });
      const button = h('button', { class: 'secondary', onclick: async () => {
        if (pin.value.length < 6) { msg.replaceChildren(note('bad', 'PIN must be at least 6 characters.')); return; }
        if (!window.confirm('Reset the PIN for ' + person.username + '? Their existing sessions will be ended.')) return;
        button.disabled = true;
        try {
          await api('POST', 'staff/' + encodeURIComponent(person.username) + '/pin', { new_pin: pin.value });
          pin.value = '';
          msg.replaceChildren(note('good', 'PIN reset for ' + person.username + '. Deliver the new PIN securely.'));
          if (person.username.toLowerCase() === S.me.username.toLowerCase()) setTimeout(() => endLocal(), 0);
        } catch (error) { msg.replaceChildren(note('bad', error.message)); }
        finally { button.disabled = false; }
      } }, 'Reset PIN');
      return tr([person.username, person.full_name, person.role, person.branch || 'Any', person.active ? (person.locked_until > Math.floor(Date.now() / 1000) ? 'Locked' : 'Active') : 'Disabled', h('div', { class: 'row' }, pin, button)]);
    })));
  }
  async function loadBranches() {
    const rows = await api('GET', 'branches');
    staffBranch.replaceChildren(h('option', { value: '' }, 'Any branch'), ...rows.filter((b) => b.active).map((b) => h('option', { value: b.code }, b.code + ' — ' + b.name)));
    branchList.replaceChildren(table(['Code', 'Branch', 'Status', 'Action'], rows.map((b) => {
      const action = h('button', { class: 'secondary', onclick: async () => {
        if (b.active && !window.confirm('Close ' + b.code + ' (' + b.name + ')? It must have no stock and no active staff assigned.')) return;
        try {
          await api('POST', 'branches/' + encodeURIComponent(b.code) + '/' + (b.active ? 'close' : 'open'), {});
          branchMsg.replaceChildren(note('good', b.code + (b.active ? ' closed.' : ' reopened.')));
          await loadBranches();
        } catch (e) { branchMsg.replaceChildren(note('bad', e.message)); }
      } }, b.active ? 'Close' : 'Reopen');
      return tr([b.code, b.name, b.active ? 'Open' : 'Closed', action]);
    })));
  }
  async function addStaff() {
    msg.replaceChildren();
    if (staffPin.value.length < 6) { msg.replaceChildren(note('bad', 'Temporary PIN must be at least 6 characters.')); return; }
    try {
      await api('POST', 'staff', {
        username: staffUsername.value.trim(), full_name: staffFullName.value.trim(),
        role: staffRole.value, pin: staffPin.value, branch: staffBranch.value || null
      });
      staffUsername.value = ''; staffFullName.value = ''; staffPin.value = '';
      msg.replaceChildren(note('good', 'Staff account created. Deliver the temporary PIN securely.'));
      await load();
    } catch (e) { msg.replaceChildren(note('bad', e.message)); }
  }
  async function addBranch() {
    branchMsg.replaceChildren();
    try {
      await api('POST', 'branches', { code: branchCode.value.trim(), name: branchName.value.trim() });
      branchCode.value = ''; branchName.value = '';
      branchMsg.replaceChildren(note('good', 'Branch created.'));
      await loadBranches();
    } catch (e) { branchMsg.replaceChildren(note('bad', e.message)); }
  }
  main.append(
    h('div', { class: 'card' }, h('h2', {}, 'Staff accounts'),
      h('p', { class: 'muted' }, 'Create staff accounts with a temporary PIN. Only pharmacy admins can reset PINs; deliver credentials securely and ask staff to keep them private.'),
      h('div', { class: 'row' }, staffUsername, staffFullName, staffRole, staffBranch, staffPin, h('button', { class: 'primary', onclick: addStaff }, 'Add staff')),
      list, msg),
    h('div', { class: 'card' }, h('h2', {}, 'Branch management'),
      h('p', { class: 'muted' }, 'Create branches and manage their availability. A branch can only be closed after its stock is cleared and active staff are reassigned.'),
      h('div', { class: 'row' }, branchCode, branchName, h('button', { class: 'primary', onclick: addBranch }, 'Add branch')),
      branchList, branchMsg));
  await Promise.all([load(), loadBranches()]);
}


// ---------- purchasing, receiving and supplier accounts ----------
async function viewPurchasing(main) {
  const [suppliers, medicines, pos, invoices] = await Promise.all([
    api('GET', 'suppliers'), api('GET', 'medicines'), api('GET', 'purchase-orders'), api('GET', 'supplier-invoices')
  ]);
  const msg = h('div'), supplierList = h('div'), poList = h('div'), poDetail = h('div'), invoiceList = h('div');
  const supplierName = h('input', { placeholder: 'Supplier name' });
  const supplierPhone = h('input', { placeholder: 'Phone (optional)' });
  const supplierSelect = h('select', {}, h('option', { value: '' }, 'Select supplier'),
    suppliers.map((s) => h('option', { value: s.name }, s.name)));
  const poNote = h('input', { placeholder: 'Order note (optional)' });
  const medSelect = h('select', {}, medicines.map((m) => h('option', { value: m.name }, m.name)));
  const lineQty = h('input', { type: 'number', min: '1', value: '1', placeholder: 'Quantity' });
  const lineCost = h('input', { placeholder: 'Unit cost (e.g. 125.00)' });
  const invoiceSupplier = h('select', {}, suppliers.map((s) => h('option', { value: s.name }, s.name)));
  const invoiceNo = h('input', { placeholder: 'Supplier invoice number' });
  const invoiceAmount = h('input', { placeholder: 'Invoice total (e.g. 12500.00)' });
  const invoiceIssued = h('input', { type: 'date', value: S.me.today });
  const invoiceDue = h('input', { type: 'date', value: S.me.today });
  const invoicePo = h('input', { type: 'number', min: '1', placeholder: 'Linked PO ID (optional)' });

  async function refresh() {
    supplierList.replaceChildren(table(['Supplier', 'Phone'], suppliers.map((s) => tr([s.name, s.phone || '']))));
    const [p, i] = await Promise.all([api('GET', 'purchase-orders'), api('GET', 'supplier-invoices')]);
    pos.splice(0, pos.length, ...p); invoices.splice(0, invoices.length, ...i);
    poList.replaceChildren(table(['PO', 'Supplier', 'Created', 'Lines', 'Total', 'Status'], pos.map((x) =>
      tr([x.id, x.supplier, x.created_at, x.lines, money(x.total_cents), x.status], () => openPO(x.id), [0, 3, 4]))));
    invoiceList.replaceChildren(table(['Invoice', 'Supplier', 'Due', 'Amount', 'Balance', 'Status'], invoices.map((x) =>
      tr([x.invoice_no, x.supplier, x.due_on, money(x.amount_cents), money(x.balance_cents), x.status], () => openInvoice(x.id), [3, 4]))));
  }
  async function addSupplier() {
    msg.replaceChildren();
    try {
      const s = await api('POST', 'suppliers', { name: supplierName.value, phone: supplierPhone.value || null });
      suppliers.push(s);
      supplierList.replaceChildren(table(['Supplier', 'Phone'], suppliers.map((x) => tr([x.name, x.phone || '']))));
      supplierSelect.append(h('option', { value: s.name }, s.name));
      invoiceSupplier.append(h('option', { value: s.name }, s.name));
      supplierSelect.value = s.name; invoiceSupplier.value = s.name;
      supplierName.value = ''; supplierPhone.value = '';
      msg.replaceChildren(note('good', 'Supplier added.'));
    } catch (e) { msg.replaceChildren(note('bad', e.message)); }
  }
  async function createPO() {
    msg.replaceChildren();
    try {
      const p = await api('POST', 'purchase-orders', { supplier: supplierSelect.value, note: poNote.value || null });
      poNote.value = ''; await refresh(); await openPO(p.id);
      msg.replaceChildren(note('good', 'Draft purchase order #' + p.id + ' created.'));
    } catch (e) { msg.replaceChildren(note('bad', e.message)); }
  }
  async function openPO(id) {
    poDetail.replaceChildren();
    try {
      const p = await api('GET', 'purchase-orders/' + id);
      const linesBox = h('div');
      const title = h('h2', {}, 'Purchase order #' + p.id + ' · ' + p.supplier);
      const status = h('p', { class: 'muted' }, p.status.toUpperCase() + ' · ' + p.branch + ' · ' + p.created_at);
      const content = [title, status, table(['Medicine', 'Ordered', 'Received', 'Unit cost', 'Outstanding'], p.lines.map((l) =>
        tr([l.medicine, l.qty_ordered, l.qty_received, money(l.unit_cost_cents), l.qty_ordered - l.qty_received], null, [1, 2, 3, 4])))];
      if (p.status === 'draft') {
        const addQty = h('input', { type: 'number', min: '1', value: '1' });
        const addCost = h('input', { placeholder: 'Unit cost (e.g. 80.00)' });
        content.push(h('div', { class: 'row' }, medSelect, addQty, addCost,
          h('button', { class: 'secondary', onclick: async () => {
            try { await api('POST', 'purchase-orders/' + id + '/lines', { medicine: medSelect.value, qty: Number(addQty.value), unit_cost: addCost.value || null }); await openPO(id); await refresh(); }
            catch (e) { msg.replaceChildren(note('bad', e.message)); }
          } }, 'Add / update line')));
        content.push(h('button', { class: 'primary', onclick: async () => {
          try { await api('POST', 'purchase-orders/' + id + '/send', {}); await openPO(id); await refresh(); }
          catch (e) { msg.replaceChildren(note('bad', e.message)); }
        } }, 'Send order to supplier'));
      } else if (p.status === 'ordered') {
        const receiveRows = p.lines.filter((l) => l.qty_ordered > l.qty_received).map((l) => {
          const qty = h('input', { type: 'number', min: '0', max: String(l.qty_ordered - l.qty_received), value: String(l.qty_ordered - l.qty_received) });
          const batch = h('input', { placeholder: 'Batch / lot number' });
          const expiry = h('input', { type: 'date' });
          return { medicine: l.medicine, qty, batch, expiry };
        });
        content.push(h('h3', {}, 'Receive delivery'), h('p', { class: 'muted' }, 'Enter the actual quantity delivered, the supplier batch number and the printed expiry date for every line. Stock is added only after you confirm receipt.'));
        content.push(table(['Medicine', 'Qty received', 'Batch / lot', 'Expiry'], receiveRows.map((r) =>
          h('tr', {}, h('td', {}, r.medicine), h('td', {}, r.qty), h('td', {}, r.batch), h('td', {}, r.expiry)))));
        content.push(h('button', { class: 'primary', onclick: async () => {
          const lines = receiveRows.filter((r) => Number(r.qty.value) > 0).map((r) => ({
            medicine: r.medicine, qty: Number(r.qty.value), batch: r.batch.value, expiry: r.expiry.value
          }));
          try { const result = await api('POST', 'purchase-orders/' + id + '/receive', { lines }); await openPO(id); await refresh(); msg.replaceChildren(note('good', 'Delivery recorded. Purchase order status: ' + result.status + '.')); }
          catch (e) { msg.replaceChildren(note('bad', e.message)); }
        } }, 'Confirm goods received'));
      }
      content.push(h('p', {}, h('strong', {}, 'Order total: ' + money(p.total_cents))));
      poDetail.replaceChildren(h('div', { class: 'card' }, ...content));
    } catch (e) { poDetail.replaceChildren(note('bad', e.message)); }
  }
  async function createInvoice() {
    msg.replaceChildren();
    try {
      const result = await api('POST', 'supplier-invoices', {
        supplier: invoiceSupplier.value, invoice_no: invoiceNo.value, amount: invoiceAmount.value,
        issued_on: invoiceIssued.value, due_on: invoiceDue.value,
        po_id: invoicePo.value ? Number(invoicePo.value) : null
      });
      invoiceNo.value = ''; invoiceAmount.value = ''; invoicePo.value = '';
      await refresh(); msg.replaceChildren(note(result.warning ? 'warn' : 'good', result.warning || ('Invoice #' + result.id + ' recorded.')));
    } catch (e) { msg.replaceChildren(note('bad', e.message)); }
  }
  async function openInvoice(id) {
    try {
      const inv = await api('GET', 'supplier-invoices/' + id);
      const amount = h('input', { placeholder: 'Payment amount (e.g. 500.00)' });
      const method = h('select', {}, ['cash', 'bank', 'mobile', 'cheque', 'other'].map((m) => h('option', { value: m }, m)));
      const reference = h('input', { placeholder: 'Payment reference (optional)' });
      const paymentMsg = h('div');
      const rows = inv.payments.map((p) => tr([p.paid_on, money(p.amount_cents), p.method, p.reference || '', p.paid_by || '']));
      const children = [h('h2', {}, 'Invoice ' + inv.invoice_no + ' · ' + inv.supplier),
        h('p', { class: 'muted' }, 'Status: ' + inv.status + ' · Due: ' + inv.due_on),
        h('div', { class: 'kpis' },
          h('div', { class: 'kpi' }, h('span', { class: 'muted' }, 'Invoice total'), h('b', {}, money(inv.amount_cents))),
          h('div', { class: 'kpi' }, h('span', { class: 'muted' }, 'Paid'), h('b', {}, money(inv.paid_cents))),
          h('div', { class: 'kpi' }, h('span', { class: 'muted' }, 'Balance'), h('b', {}, money(inv.balance_cents)))),
        h('h3', {}, 'Payment history'),
        table(['Date', 'Amount', 'Method', 'Reference', 'Recorded by'], rows)];
      if (inv.balance_cents > 0 && inv.status !== 'void' && atLeast('admin')) children.push(
        h('h3', {}, 'Record payment'),
        h('div', { class: 'row' }, amount, method, reference,
          h('button', { class: 'primary', onclick: async () => {
            try { await api('POST', 'supplier-invoices/' + id + '/payments', { amount: amount.value, method: method.value, reference: reference.value || null }); await openInvoice(id); await refresh(); }
            catch (e) { paymentMsg.replaceChildren(note('bad', e.message)); }
          } }, 'Record payment')), paymentMsg);
      poDetail.replaceChildren(h('div', { class: 'card' }, ...children));
    } catch (e) { poDetail.replaceChildren(note('bad', e.message)); }
  }

  main.append(
    h('div', { class: 'grid' },
      h('div', { class: 'card' }, h('h2', {}, 'Suppliers'), h('div', { class: 'row' }, supplierName, supplierPhone, h('button', { class: 'primary', onclick: addSupplier }, 'Add supplier')),
        supplierList, h('h3', {}, 'New purchase order'), h('div', { class: 'row' }, supplierSelect, poNote, h('button', { class: 'primary', onclick: createPO }, 'Create draft')),
        h('h3', {}, 'Purchase orders'), poList),
      h('div', { class: 'card' }, h('h2', {}, 'Supplier invoices'), h('div', { class: 'row' }, invoiceSupplier, invoiceNo, invoiceAmount),
        h('div', { class: 'row' }, invoiceIssued, invoiceDue, invoicePo, h('button', { class: 'primary', onclick: createInvoice }, 'Record invoice')),
        invoiceList)),
    poDetail, msg);
  await refresh();
}

// ---------- audit log ----------
async function viewAudit(main) {
  const user = h('input', { placeholder: 'Filter by username' });
  const from = h('input', { type: 'date' });
  const to = h('input', { type: 'date' });
  const limit = h('select', {}, h('option', { value: '100' }, 'Latest 100'), h('option', { value: '250' }, 'Latest 250'), h('option', { value: '500' }, 'Latest 500'));
  const status = h('div');
  const rows = h('div');
  async function load() {
    status.replaceChildren(note('muted', 'Loading audit history…'));
    const params = new URLSearchParams({ limit: limit.value });
    if (user.value.trim()) params.set('user', user.value.trim());
    if (from.value) params.set('from', from.value);
    if (to.value) params.set('to', to.value);
    try {
      const result = await api('GET', 'audit?' + params.toString());
      const integrity = result.integrity;
      status.replaceChildren(integrity.verified
        ? note('good', 'Audit chain verified: ' + integrity.checked + ' entries checked.')
        : note('bad', 'Audit chain integrity failed at entry #' + integrity.broken_at + '. Stop and investigate before relying on this history.'));
      rows.replaceChildren(table(['ID', 'Date / time', 'Staff', 'Action', 'Details'],
        result.entries.map((entry) => tr([entry.id, entry.at, entry.username, entry.action, entry.detail]))));
    } catch (e) {
      status.replaceChildren(note('bad', e.message));
      rows.replaceChildren();
    }
  }
  main.append(
    h('div', { class: 'card' }, h('h2', {}, 'Audit log'),
      h('p', { class: 'muted' }, 'Review staff actions and check whether the recorded audit chain has been altered. This check cannot detect removal of the newest entries; keep independent backups.'),
      h('div', { class: 'row' }, user, from, to, limit, h('button', { class: 'primary', onclick: load }, 'Apply filters')),
      status, rows));
  await load();
}

// ---------- pharmacy profile ----------
async function viewPharmacyProfile(main) {
  const profile = await api('GET', 'pharmacy/profile');
  S.profile = profile;
  const fields = [
    ['pharmacy_name', 'Pharmacy / business name', 120],
    ['address', 'Physical address', 240],
    ['phone', 'Phone number', 40],
    ['email', 'Email address', 120],
    ['kra_pin', 'KRA PIN', 40],
    ['license_no', 'Pharmacy licence number', 80],
    ['receipt_footer', 'Receipt footer message', 240],
  ];
  const controls = {};
  const msg = h('div');
  const form = h('div', { class: 'card' }, h('h2', {}, 'Pharmacy profile'),
    h('p', { class: 'muted' }, 'These details appear on printed sales receipts. Enter the official business details verified by your pharmacy.'),
    ...fields.map(([key, label, max]) => {
      const control = h('input', { value: profile[key] || '', maxlength: max, placeholder: label, 'aria-label': label });
      controls[key] = control;
      return h('label', { class: 'field' }, h('span', {}, label), control);
    }),
    h('button', { class: 'primary', onclick: async () => {
      const button = form.querySelector('button');
      button.disabled = true;
      try {
        S.profile = await api('PUT', 'pharmacy/profile', Object.fromEntries(fields.map(([key]) => [key, controls[key].value.trim()])));
        msg.replaceChildren(note('good', 'Pharmacy profile saved. New receipts will use these details.'));
      } catch (e) { msg.replaceChildren(note('bad', e.message)); }
      finally { button.disabled = false; }
    } }, 'Save pharmacy profile'), msg);
  main.append(form);
}

// ---------- report ----------
async function viewReport(main) {
  const date = h('input', { type: 'date', value: S.me.today, onchange: () => load() });
  const out = h('div');
  let reportData = null;
  const kpi = (label, v) => h('div', { class: 'kpi' }, h('span', { class: 'muted' }, label), h('b', {}, v));
  async function load() {
    const r = await api('GET', 'report/daily?date=' + encodeURIComponent(date.value));
    reportData = r;
    out.replaceChildren(h('div', { class: 'kpis' },
      kpi('Sales', r.sales_count), kpi('Revenue', money(r.revenue_cents)), kpi('Refunds', money(r.refunds_cents)),
      kpi('Net revenue', money(r.net_revenue_cents)), kpi('Cost of goods', money(r.cogs_cents)), kpi('Gross profit', money(r.gross_profit_cents)),
      kpi('Write-offs', money(r.writeoff_cents)), kpi('Inventory value', money(r.inventory_value_cents))),
      h('h2', {}, 'Top sellers'), table(['Medicine', 'Qty'], r.top_items.map((t) => tr([t.medicine, t.quantity], null, [1])), { num: [1] }));
  }
  main.append(h('div', { class: 'card' },
    h('div', { class: 'row' }, h('h2', {}, 'Daily report'), date,
      h('button', { class: 'secondary', onclick: () => {
        if (!reportData) return;
        const summary = [
          ['Date', date.value], ['Sales', reportData.sales_count],
          ['Revenue', money(reportData.revenue_cents)], ['Refunds', money(reportData.refunds_cents)],
          ['Net revenue', money(reportData.net_revenue_cents)], ['Cost of goods', money(reportData.cogs_cents)],
          ['Gross profit', money(reportData.gross_profit_cents)], ['Write-offs', money(reportData.writeoff_cents)],
          ['Inventory value', money(reportData.inventory_value_cents)]
        ];
        downloadCsv('daily-report-' + date.value + '.csv', ['Metric', 'Value'], summary);
      } }, 'Export CSV')), out));
  await load();
}

// ---------- start ----------
(async () => {
  if (!S.token) return showLogin();
  try {
    S.me = await api('GET', 'me');
    S.profile = await api('GET', 'pharmacy/profile');
    showApp();
  } catch (_) { showLogin(); }
})();
