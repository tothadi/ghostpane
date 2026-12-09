// The same app in two builds: `window.BUILD` (set by the server) is "before" or "after" an upgrade. The "after"
// build has the regressions this example is about; each is marked below.
const after = window.BUILD === "after";

// After: a taller header (a new default in the component library).
if (after) document.documentElement.style.setProperty("--header", "64px");

// After: the export button lost its full label.
document.getElementById("export").textContent = after ? "Export" : "Export CSV";

// After: dates in the US format instead of ISO.
const date = (iso) => after ? new Date(iso + "T00:00:00").toLocaleDateString("en-US") : iso;

async function load() {
  const q = document.getElementById("search").value;
  const status = document.getElementById("status").value;
  // After: the search parameter was renamed (`query`), which the API doesn't know, so nothing is filtered.
  const param = after ? "query" : "q";
  const res = await fetch(`/api/orders.json?${param}=${encodeURIComponent(q)}&status=${status}`);
  const orders = await res.json();
  document.getElementById("rows").replaceChildren(...orders.map((o) => {
    const tr = document.createElement("tr");
    tr.className = "row";
    tr.innerHTML = `<td>#${o.id}</td><td></td><td>${date(o.date)}</td>` +
      `<td><span class="status ${o.status}">${o.status}</span></td><td class="num">${o.total.toFixed(2)}</td>`;
    tr.children[1].textContent = o.customer;
    tr.onclick = () => detail(o.id);
    return tr;
  }));
}

async function detail(id) {
  // After: the detail endpoint moved (`/api/order/`), the old path is gone: 404 and an error in the console.
  const res = await fetch(after ? `/api/order/${id}.json` : `/api/orders/${id}.json`);
  const box = document.getElementById("detail");
  if (!res.ok) {
    console.error(`Failed to load order ${id}: HTTP ${res.status}`);
    box.innerHTML = '<h2>Order details</h2><p class="muted">Select an order</p>';
    return;
  }
  const o = await res.json();
  box.innerHTML = `<h2>Order #${o.id}</h2><p></p><p class="muted"></p>`;
  box.children[1].textContent = `${o.customer} · ${o.items.length} items`;
  box.children[2].textContent = o.items.map((i) => `${i.qty} × ${i.name}`).join(", ");
}

document.getElementById("apply").onclick = load;
document.getElementById("export").onclick = () => {
  document.getElementById("toast").textContent = "Exported orders.csv";
};
load();
