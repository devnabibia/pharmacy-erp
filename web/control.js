(() => {
  "use strict";
  const base = "/control/api";
  const tokenKey = "nabibia.pharmacy.superadmin.token";
  let token = sessionStorage.getItem(tokenKey) || "";
  const byId = (id) => document.getElementById(id);
  const loginForm = byId("login-form");
  const loginMessage = byId("login-message");
  const tenantsPanel = byId("tenants-panel");
  const signedIn = byId("signed-in");
  const rows = byId("tenant-rows");
  const actionMessage = byId("action-message");
  const escapeText = (value) => String(value == null ? "" : value);
  async function request(path, options = {}) {
    const headers = Object.assign({"Content-Type":"application/json"}, options.headers || {});
    if (token) headers.Authorization = "Bearer " + token;
    const response = await fetch(base + path, Object.assign({}, options, {headers}));
    const data = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(data.error || "Request failed (" + response.status + ")");
    return data;
  }
  function setSignedIn(value) {
    loginForm.classList.toggle("hidden", value);
    signedIn.classList.toggle("hidden", !value);
    tenantsPanel.classList.toggle("hidden", !value);
  }
  function makeSelect(values, current, onChange) {
    const select = document.createElement("select");
    values.forEach((value) => {
      const option = document.createElement("option");
      option.value = value; option.textContent = value; option.selected = value === current;
      select.appendChild(option);
    });
    select.addEventListener("change", () => onChange(select.value));
    return select;
  }
  async function change(slug, kind, value) {
    actionMessage.textContent = "Saving " + slug + "…";
    try {
      await request("/tenants/" + encodeURIComponent(slug) + "/" + kind, {
        method:"POST", body:JSON.stringify({[kind]:value})
      });
      actionMessage.textContent = "Updated " + slug + ".";
      await loadTenants();
    } catch (error) { actionMessage.textContent = error.message; }
  }
  async function loadTenants() {
    const tenants = await request("/tenants");
    rows.replaceChildren();
    tenants.forEach((tenant) => {
      const tr = document.createElement("tr");
      const name = document.createElement("td"); name.textContent = escapeText(tenant.name);
      const slug = document.createElement("td"); slug.className = "slug"; slug.textContent = escapeText(tenant.slug);
      const status = document.createElement("td");
      status.appendChild(makeSelect(["active","suspended","cancelled"], tenant.status, (v) => change(tenant.slug,"status",v)));
      const plan = document.createElement("td");
      plan.appendChild(makeSelect(["trial","starter","business","enterprise"], tenant.plan, (v) => change(tenant.slug,"plan",v)));
      tr.append(name,slug,status,plan); rows.appendChild(tr);
    });
    byId("count").textContent = tenants.length + " registered pharmacy account(s)";
  }
  async function identify() {
    if (!token) { setSignedIn(false); return; }
    try {
      const me = await request("/me");
      if (me.role !== "admin") throw new Error("This operator account is not a Super Admin.");
      byId("operator-label").textContent = "Signed in as " + me.full_name + " (" + me.username + ")";
      setSignedIn(true); await loadTenants();
    } catch (_) {
      token = ""; sessionStorage.removeItem(tokenKey); setSignedIn(false);
    }
  }
  loginForm.addEventListener("submit", async (event) => {
    event.preventDefault(); loginMessage.textContent = "Signing in…";
    try {
      const result = await request("/login", {method:"POST",body:JSON.stringify({username:byId("username").value,pin:byId("pin").value})});
      if (result.me.role !== "admin") throw new Error("Only the platform operator admin can sign in here.");
      token = result.token; sessionStorage.setItem(tokenKey,token); byId("pin").value = "";
      byId("operator-label").textContent = "Signed in as " + result.me.full_name + " (" + result.me.username + ")";
      loginMessage.textContent = ""; setSignedIn(true); await loadTenants();
    } catch (error) { loginMessage.textContent = error.message; }
  });
  byId("provision-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const form = event.currentTarget;
    const button = form.querySelector("button[type=submit]");
    button.disabled = true; actionMessage.textContent = "Creating pharmacy account…";
    const payload = {
      name:byId("new-name").value.trim(),
      slug:byId("new-slug").value.trim(),
      admin_username:byId("new-admin-username").value.trim(),
      admin_name:byId("new-admin-name").value.trim(),
      admin_pin:byId("new-admin-pin").value
    };
    try {
      const result = await request("/tenants/provision",{method:"POST",body:JSON.stringify(payload)});
      byId("new-admin-pin").value = "";
      form.reset();
      actionMessage.textContent = "Created " + result.name + ". Pharmacy URL: /p/" + result.slug + "/";
      await loadTenants();
    } catch (error) { actionMessage.textContent = error.message; }
    finally { button.disabled = false; }
  });
  byId("refresh").addEventListener("click", () => loadTenants().catch((e) => actionMessage.textContent = e.message));
  byId("sign-out").addEventListener("click", async () => {
    try { await request("/logout",{method:"POST"}); } catch (_) {}
    token = ""; sessionStorage.removeItem(tokenKey); setSignedIn(false);
  });
  identify();
})();
