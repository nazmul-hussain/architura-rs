import { signIn, signOut } from "./login.js";

const $ = (id) => document.getElementById(id);
// what the server calls a place -> what people call it, and an example
const KINDS = [
  ["", "File", "/var/log/app.log"],
  ["docker:", "Docker container", "my-api"],
  ["compose:", "Docker Compose project", "my-shop"],
  ["k8s:", "Kubernetes", "deploy/shop or namespace:deploy/shop"],
  ["journal:", "systemd journal", "nginx"],
  ["ssh:", "File on another server", "user@server:/var/log/app.log"],
  ["loki:", "Grafana Loki", "http://localhost:3100"],
  ["elastic:", "Elasticsearch, OpenSearch", "http://localhost:9200"],
];
const NAMED = ["", "k8s:", "journal:", "ssh:"]; // the others name their services themselves

const post = (path, data) => fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(data) });
async function ask(res) { const v = await res.json(); if (!res.ok) throw new Error(v.error); return v; }

function row(into, removable = true) {
  const r = $("row").content.firstElementChild.cloneNode(true), [kind, place, as, remove] = r.children;
  kind.replaceChildren(...KINDS.map(([k, label]) => new Option(label, k)));
  kind.onchange = () => { place.placeholder = KINDS.find(([k]) => k === kind.value)[2]; as.hidden = !NAMED.includes(kind.value); };
  kind.onchange();
  remove.hidden = !removable;
  remove.onclick = () => r.remove();
  into.append(r);
}
const logsOf = (el) => [...el.querySelectorAll(".log")].map((r) => { const [kind, place, as] = r.children; return { from: place.value.trim() && kind.value + place.value.trim(), as: as.hidden ? "" : as.value.trim() }; }).filter((l) => l.from);

const day = (t) => { const d = new Date(t); return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`; };
const midnight = (text, plus = 0) => { const [y, m, d] = text.split("-").map(Number); return new Date(y, m - 1, d + plus).getTime(); };
const ago = (t) => { const s = Math.max(0, (Date.now() - t) / 1000); return s < 90 ? "just now" : s < 5400 ? `${Math.round(s / 60)} minutes ago` : s < 129_600 ? `${Math.round(s / 3600)} hours ago` : `${Math.round(s / 86_400)} days ago`; };

const cards = new Map();
function card(s, saved) {
  const li = $("card").content.firstElementChild.cloneNode(true), q = (x) => li.querySelector(x), url = `s/${encodeURIComponent(s.id)}/`;
  q("h3 a").href = q(".row a").href = url;
  const range = q(".range"), f = range.elements;
  f.from.value = f.to.value = day(Date.now() - 86_400_000);
  f.from.max = f.to.max = day(Date.now());
  range.hidden = !s.saves;
  range.oninput = () => f.to.setCustomValidity("");
  range.onsubmit = (e) => {
    e.preventDefault();
    f.to.setCustomValidity(f.to.value < f.from.value ? "This is before the start" : "");
    if (range.reportValidity()) location.href = `${url}?from=${midnight(f.from.value)}&to=${midnight(f.to.value, 1)}`;
  };
  q("details").hidden = !saved;
  row(q(".rows"), false);
  q(".hint").textContent = `Programs and log tools can send to ${new URL(url, location.href).href.replace(/\/$/, "")}`;
  q(".add").onsubmit = async (e) => {
    e.preventDefault();
    const out = q(".add output"), logs = logsOf(q(".rows"));
    if (!logs.length) return void (out.textContent = "Say where the log is.");
    try { await ask(await post("api/systems/logs", { id: s.id, logs })); out.textContent = "Added"; q(".rows").replaceChildren(); row(q(".rows"), false); refresh(); } catch (err) { out.textContent = err.message; }
  };
  q(".remove").onclick = async () => {
    if (!confirm(`Remove "${q("h3").textContent}"? Architura stops reading its logs. Its folder is kept in "removed".`)) return;
    try { await ask(await post("api/systems/remove", { id: s.id })); refresh(); } catch (err) { alert(err.message); }
  };
  return li;
}
function fill(li, s) {
  const q = (x) => li.querySelector(x);
  q("h3 a").textContent = s.name;
  const state = q(".state"), bad = s.error || (s.problems?.length && !s.sources.length);
  state.textContent = s.error ? "Not running" : !s.ready ? "Reading the logs…" : bad ? "Logs not found" : s.sources.length ? "Reading live" : Date.now() - s.last < 600_000 ? "Receiving" : "Waiting for data";
  state.className = `state ${bad ? "bad" : ["Reading live", "Receiving"].includes(state.textContent) ? "good" : ""}`;
  q(".facts").textContent = s.error ? "" : [`${s.requests} requests in memory`, s.failed ? `${s.failed} failed` : "", s.last ? `last one ${ago(s.last)}` : "", s.sources.length > 6 ? `${s.sources.length} logs` : s.sources.join(", ")].filter(Boolean).join(" · ");
  q(".note").textContent = s.error ?? s.problems.join("; ");
  q(".row").hidden = !!s.error;
}

async function refresh() {
  const res = await fetch("api/systems").catch(() => null);
  if (!res) return void ($("status").textContent = "Architura is not running");
  if (res.status === 401) return signIn(start);
  const { systems, home } = await ask(res);
  $("status").textContent = "";
  $("create").hidden = !home;
  for (const [id, li] of cards) if (!systems.some((s) => s.id === id)) { li.remove(); cards.delete(id); }
  for (const s of systems) {
    if (!cards.has(s.id)) cards.set(s.id, card(s, home));
    fill(cards.get(s.id), s);
  }
  const list = systems.map((s) => cards.get(s.id));
  if (list.some((li, i) => $("systems").children[i] !== li) || !list.length) $("systems").replaceChildren(...(list.length ? list : [Object.assign(document.createElement("li"), { className: "empty", textContent: "None yet. Create the first one here." })]));
}
async function start() {
  const { user } = await (await fetch("api/session")).json();
  $("who").textContent = user ?? "";
  $("out").hidden = !user;
  refresh();
}

$("out").onclick = signOut;
$("more").onclick = () => row($("rows"));
row($("rows"));
$("form").onsubmit = async (e) => {
  e.preventDefault();
  const button = e.submitter, name = e.target.elements.name.value.trim(), logs = logsOf($("rows"));
  button.disabled = true;
  $("said").textContent = logs.length ? "Reading a sample of the logs…" : "";
  try {
    const { id, report } = await ask(await post("api/systems", { name, logs }));
    $("said").textContent = "";
    e.target.reset(); $("rows").replaceChildren(); row($("rows"));
    const box = $("report"), url = `s/${encodeURIComponent(id)}/`;
    box.querySelector("h2").textContent = `${name} is ready`;
    box.querySelector("p").textContent = report ? "What Architura understands of its logs:" : logs.length ? "These logs are not there yet, or are empty. They are read as soon as there is something." : `Send to ${new URL(url, location.href).href.replace(/\/$/, "")}`;
    box.querySelector("pre").textContent = report; box.querySelector("pre").hidden = !report;
    box.querySelector("a").href = url;
    box.querySelector("button").onclick = () => box.close();
    box.showModal();
    refresh();
  } catch (err) { $("said").textContent = err.message; }
  button.disabled = false;
};
start();
setInterval(() => { if (!document.hidden && !$("login")) refresh(); }, 4000);
