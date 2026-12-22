import { arrange, bounds, gather, route } from "./layout.js";
import { signIn } from "./login.js";
import { toReal, toShown, warp } from "./player.js";

const $ = (id) => document.getElementById(id);
const NS = "http://www.w3.org/2000/svg";
const ms = (v) => (v == null ? "" : v >= 10_000 ? `${(v / 1000).toFixed(1)} s` : v >= 1000 ? `${(v / 1000).toFixed(2)} s` : `${v < 10 ? Math.round(v * 10) / 10 : Math.round(v)} ms`);
const tone = (s) => (s == null ? "idle" : s >= 70 ? "good" : s >= 40 ? "warn" : "bad");
const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
const svg = (tag, attrs, parent, text) => { const e = document.createElementNS(NS, tag); for (const k in attrs) e.setAttribute(k, attrs[k]); if (text != null) e.textContent = text; parent?.append(e); return e; };
const calm = matchMedia("(prefers-reduced-motion: reduce)");

// -- the map --------------------------------------------------------------------------------------------

const map = $("map");
let NODES = {}; // id -> [x, y, width, height, name, role]
let nodes = {}, wires = {}, parts = {}, PART_OF = {}, plan = { nodes: [], wires: [], hidden: [] }, drawn = "", packetLayer;
const nameOf = (id) => NODES[id]?.[4] ?? id ?? "";
const fit = (text, n) => (text.length > n ? `${text.slice(0, n - 1)}…` : text);

/** Draws the map again when the system turned out to have other blocks or connections. */
function drawMap() {
  plan = gather(info, [...traces.values()]);
  const at = arrange(plan.nodes, plan.wires);
  const now = JSON.stringify([plan.nodes.map((n) => [n.id, n.name, n.role, at[n.id]]), plan.wires.map((w) => [w.from, w.to])]);
  if (now === drawn) return;
  drawn = now;
  NODES = Object.fromEntries(plan.nodes.map((n) => [n.id, [...at[n.id], n.name, n.role]]));
  nodes = {}; wires = {}; parts = {};
  PART_OF = info.map?.parts?.of ?? {};
  map.replaceChildren();
  map.setAttribute("viewBox", bounds(at).join(" "));
  const defs = svg("defs", {}, map);
  for (const t of ["good", "warn", "bad", "busy"]) {
    const g = svg("radialGradient", { id: `aura-${t}` }, defs);
    const color = `var(--${t === "busy" ? "sel" : t})`;
    svg("stop", { offset: "35%", "stop-color": color, "stop-opacity": 0.75 }, g);
    svg("stop", { offset: "100%", "stop-color": color, "stop-opacity": 0 }, g);
  }
  const wireLayer = svg("g", {}, map), auraLayer = svg("g", {}, map), nodeLayer = svg("g", {}, map);
  const moved = new Set(plan.nodes.filter((n) => n.moved).map((n) => n.id));
  for (const w of plan.wires) {
    const own = w.path && !moved.has(w.from) && !moved.has(w.to);
    const line = wires[`${w.from}>${w.to}`] = svg("path", { class: "wire", d: own ? w.path : route(NODES[w.from], NODES[w.to]) }, wireLayer);
    if (w.count) svg("title", {}, line, `${nameOf(w.from)} to ${nameOf(w.to)}: seen ${w.count} times${w.line ? `\n${w.line}` : ""}`);
  }
  for (const [id, [x, y, w, h, name, role]] of Object.entries(NODES)) {
    const aura = svg("ellipse", { cx: x + w / 2, cy: y + h / 2, rx: w * 0.78, ry: h * (h > 200 ? 0.66 : 1.05), opacity: 0 }, auraLayer);
    const g = svg("g", { class: "node tone-idle", tabindex: 0, role: "button", "aria-label": name }, nodeLayer);
    const tall = h > 200;
    if (tall) g.classList.add("heart");
    svg("rect", { class: "box", x, y, width: w, height: h, rx: 12 }, g);
    svg("text", { class: "name", x: x + w / 2, y: y + 30 }, g, fit(name, Math.floor(w / 10)));
    svg("title", {}, g, name);
    const roleText = svg("text", { class: "role", x: x + w / 2, y: y + 51 }, g, fit(role, Math.floor(w / 7.4)));
    const value = svg("text", { class: "ms", x: x + w / 2, y: y + (tall ? 78 : 76) }, g, "");
    const stop = svg("g", { visibility: "hidden" }, g);
    svg("rect", { class: "stop", x: x + w / 2 - 58, y: y - 15, width: 116, height: 26, rx: 13 }, stop);
    svg("text", { class: "stoptext", x: x + w / 2, y: y + 3 }, stop, "Stopped here");
    if (info.map?.parts?.in === id) info.map.parts.list.forEach(([key, label], i) => {
      const p = parts[key] = svg("g", {}, g);
      svg("rect", { class: "partbox", x: x + 16, y: y + 96 + i * 60, width: w - 32, height: 48, rx: 7 }, p);
      svg("text", { class: "part", x: x + w / 2, y: y + 126 + i * 60 }, p, label);
    });
    const jump = () => {
      if (view.editing) return editBlock(id);
      const hop = view.trace?.hops.find((h) => h.block === id && (h.t1 == null || h.t1 > h.t0)) ?? view.trace?.hops.find((h) => h.block === id);
      if (hop && !view.overall) seek(hop.t0 + 0.01);
    };
    g.addEventListener("click", jump);
    g.addEventListener("keydown", (e) => { if (e.key === "Enter") jump(); });
    g.addEventListener("pointerdown", (e) => { if (view.editing) dragBlock(e, id, g); });
    nodes[id] = { aura, g, value, stop, role: roleText };
  }
  packetLayer = svg("g", {}, map);
}

const wireOf = (from, to) => wires[`${from}>${to}`] ? [wires[`${from}>${to}`], false] : wires[`${to}>${from}`] ? [wires[`${to}>${from}`], true] : null;

// -- state -----------------------------------------------------------------------------------------

const traces = new Map();
const view = { trace: null, at: 0, table: [], playing: false, follow: true, overall: false, speed: 1, filter: "all", queue: [], paused: new Set(), dwell: 0 };
let info = { hold: {}, sources: [] }, insight = { stats: {}, advice: [] };

const when = (t) => (past && past[1] - past[0] > DAY + 60_000 ? new Date(t).toLocaleDateString([], { day: "numeric", month: "short" }) + " " : "") + new Date(t).toLocaleTimeString([], { hour12: false });
const failedStep = (t) => t.hops.some((h) => h.status === "error");
const FILTERS = { all: () => true, slow: (t) => t.status !== "running" && (t.score ?? 100) < 70, failed: (t) => t.status === "failed" || failedStep(t) };
const visible = (t) => (FILTERS[view.filter] ?? ((x) => info.groups?.find((g) => g.name === view.filter)?.kinds.includes(x.kind)))(t);

function select(trace, { play = false, at = 0 } = {}) {
  view.overall = false;
  $("health").setAttribute("aria-pressed", false);
  view.trace = trace;
  view.table = warp(trace, Date.now());
  view.at = at === "end" ? view.table.at(-1)[1] + TRAVEL : at;
  view.playing = play;
  view.paused = new Set();
  view.dwell = 0;
  panels();
  renderList();
}
function seek(real) { view.playing = false; view.at = toShown(view.table, real); setFollow(false); }
function setFollow(on) { view.follow = on; if (!on) view.queue = []; $("follow").setAttribute("aria-pressed", on); }

// -- the side panels ------------------------------------------------------------------------------

function renderList() {
  const items = [...traces.values()].sort((a, b) => b.t0 - a.t0).filter(visible).slice(0, 150);
  $("list").replaceChildren(...items.map((t) => {
    const b = el("button");
    b.setAttribute("aria-current", t === view.trace && !view.overall);
    const partly = t.status === "ok" && failedStep(t);
    b.append(el("i", `dot ${t.status === "running" ? "running" : t.status === "failed" ? "bad" : partly ? "warn" : tone(t.score)}`), el("span", "", t.title));
    const took = t.status === "running" ? "running" : ms((t.responseMs ?? t.t1 - t.t0));
    const who = t.channel ?? info.labels?.[t.app] ?? (t.kind === "request" ? nameOf(t.hops[0]?.block) : t.kind);
    b.append(el("small", "", `${who}, ${took}${t.status === "failed" ? `, stopped at ${nameOf(t.stoppedAt)}` : partly ? ", a step failed" : t.status === "cancelled" ? ", cancelled" : ""}`), el("time", "", when(t.t0)));
    b.onclick = () => { setFollow(false); select(t, { play: true }); };
    const li = el("li"); li.append(b); return li;
  }));
  if (!items.length) $("list").replaceChildren(el("li", "empty", view.filter === "failed" ? "Nothing failed." : past ? "Nothing in this time." : "Nothing yet. Use your system and it shows up here."));
}

const ordered = (t) => t.hops.filter((h) => !h.parent).sort((a, b) => a.t0 - b.t0).flatMap((h) => under(t, h, 0));
const under = (t, h, depth) => [[h, depth], ...(depth > 8 ? [] : t.hops.filter((c) => c.parent === h.id).sort((a, b) => a.t0 - b.t0).flatMap((c) => under(t, c, depth + 1)))];

function panels() {
  const t = view.trace;
  if (!t) return;
  const end = Math.max(t.t1 ?? Date.now(), t.t0 + 1), span = end - t.t0;
  const list = el("ol");
  for (const [h, depth] of ordered(t)) {
    const li = el("li", `tone-${h.t1 == null ? "busy" : h.status === "error" ? "bad" : tone(h.score)}`);
    li.dataset.id = h.id;
    li.style.setProperty("--depth", Math.min(depth, 5));
    const row = el("div", "row"), took = h.t1 == null ? "running" : h.t1 === h.t0 ? "" : (h.estimated ? "about " : "") + ms(h.t1 - h.t0);
    row.append(el("b", "", h.label), el("span", "", took));
    const facts = [nameOf(h.block), h.detail, h.firstMs ? `first token after ${ms(h.firstMs)}` : "", h.ai?.cached != null ? `${h.ai.cached} cached tokens` : "", h.score != null && h.t1 > h.t0 ? `score ${h.score}` : ""].filter(Boolean);
    const bar = el("div", "bar"), fill = el("i");
    fill.style.left = `${((h.t0 - t.t0) / span) * 100}%`;
    fill.style.width = `${(((h.t1 ?? end) - h.t0) / span) * 100}%`;
    bar.append(fill);
    li.append(row, el("small", "", facts.join(", ")), bar);
    li.onclick = () => seek(h.t0 + 0.01);
    list.append(li);
  }
  $("steps").replaceChildren(...t.notes.map((n) => el("p", "note", n)), ...(t.kind === "request" && !t.exact ? [el("p", "note soft", "Worked out from log lines. Steps marked “about” have no time of their own in the logs.")] : []), ...(t.shared ? [el("p", "note", "Another request ran at the same time, and the log lines carry no id. Some steps may belong to it.")] : []), list);
  $("logs").replaceChildren(...t.logs.map((l) => { const p = el("p"); p.append(el("b", "", `+${ms(Math.max(0, l.ts - t.t0))} ${l.src} `), l.text); return p; }));
  const total = view.table.at(-1)?.[1] || 1;
  $("segs").replaceChildren(...view.table.slice(1).map(([real, shown], i) => {
    const [r0, s0] = view.table[i], mid = (real + r0) / 2;
    const h = t.hops.filter((x) => x.t0 <= mid && (x.t1 ?? Infinity) >= mid).sort((a, b) => b.t0 - a.t0)[0];
    const seg = el("i", `tone-${!h ? "idle" : h.status === "error" ? "bad" : h.t1 == null ? "busy" : tone(h.score)}`);
    seg.style.left = `${(s0 / total) * 100}%`; seg.style.width = `${((shown - s0) / total) * 100}%`;
    seg.title = h ? `${h.label}, ${ms(real - r0)}` : ms(real - r0);
    return seg;
  }));
}

function renderInsight() {
  $("prod").replaceChildren(...(insight.advice.length ? insight.advice.map((a) => {
    const art = el("article"), h = el("h3");
    h.append(el("i", `dot ${{ high: "bad", medium: "warn", low: "good" }[a.level]}`), a.title);
    art.append(h, el("p", "why", `${nameOf(a.block)}. ${a.why}`), el("p", "", a.fix));
    return art;
  }) : [el("p", "empty", "No suggestion yet. They appear after a few answers, each with the numbers behind it.")]));
}

function renderInfo() {
  $("status").textContent = info.offline ? info.why ?? "Architura's server is not running" : past ? `${info.range?.total ?? 0} requests in this time${info.range?.total > info.range?.shown ? `, the last ${info.range.shown} are shown` : ""}` : !info.ready ? "Reading the logs…" : !info.sources.length && !traces.size ? "Waiting for the first request" : info.exact ? "Live, exact timing" : "Live, timing from plain logs";
  const names = [...new Set(info.sources.map((s) => s.src))];
  $("sources").replaceChildren(...(names.length > 10 ? [`${names.length} log sources`] : names).map((src) => { const li = el("li", "", src); li.title = (names.length > 10 ? names : info.sources.filter((s) => s.src === src).map((s) => s.name)).join(", "); return li; }));
  $("brakeoff").textContent = info.brakes ? "" : past ? "The brake works on the live view only." : info.map?.brakeHint ?? "Needs a program that uses the Node or Python client. A brake cannot work on logs alone.";
  for (const i of document.querySelectorAll("#brakeform input")) {
    i.disabled = !info.brakes;
    if (document.activeElement !== i) i.value = info.hold[i.name] ?? 0;
    i.nextElementSibling.textContent = i.value > 0 ? ms(Number(i.value)) : "off";
  }
}

// -- drawing one moment ------------------------------------------------------------------------------

const TRAVEL = 420; // how long a packet is on a wire, on screen
let lastNow = "";

function render() {
  const t = view.trace, busy = {}, done = {}, state = {}, on = new Set(), moving = [];
  if (view.overall) {
    for (const [id, s] of Object.entries(insight.stats)) state[id] = { tone: tone(s.score), text: `${ms(s.p50)} typical` };
  } else if (t) {
    const now = toReal(view.table, view.at), over = view.at >= view.table.at(-1)[1] && t.t1 != null;
    for (const h of t.hops) {
      const start = toShown(view.table, h.t0), gone = view.at - start;
      if (gone < 0) continue;
      const running = h.t1 == null || now < h.t1;
      if (gone < TRAVEL && h.from !== h.block) moving.push([h.from, h.block, gone / TRAVEL, "busy"]);
      const back = h.t1 != null && h.t1 > h.t0 ? view.at - toShown(view.table, h.t1) : -1;
      if (back >= 0 && back < TRAVEL) moving.push([h.block, h.from, back / TRAVEL, h.status === "error" ? "bad" : tone(h.score)]);
      if (running) { busy[h.block] = Math.max(busy[h.block] ?? 0, now - h.t0); if (PART_OF[h.stage]) on.add(PART_OF[h.stage]); }
      const d = (done[h.block] ??= { ms: 0, worst: null, bad: false });
      if (!running && h.status !== "held") {
        d.ms += h.selfMs ?? h.t1 - h.t0;
        if (h.score != null && (h.t1 > h.t0 || h.status === "error")) d.worst = Math.min(d.worst ?? 100, h.score);
        else if (h.status === "ok") d.passed = true;
        if (h.status === "error") d.bad = true;
      }
    }
    for (const id of Object.keys(NODES)) {
      if (busy[id] != null) state[id] = { tone: "busy", text: ms(busy[id]), pulse: true };
      else if (done[id]) state[id] = { tone: done[id].bad ? "bad" : done[id].worst != null ? tone(done[id].worst) : done[id].passed ? "good" : "idle", text: done[id].ms >= 0.5 ? ms(done[id].ms) : done[id].bad ? "failed" : "passed" };
    }
    const heart = info.map?.center;
    if (heart && !over && t.kind === "turn" && !state[heart]?.pulse && done[heart]) state[heart] = { ...state[heart], tone: "busy" };
    if (over && t.status === "failed") state[t.stoppedAt] = { ...(state[t.stoppedAt] ?? { text: "" }), tone: "bad", stop: true };
    const halt = halted();
    if (halt) state[halt.block] = { ...state[halt.block], stop: true };
    const ai = t.hops.findLast((h) => h.ai)?.ai, on_ = nodes[info.map?.modelNode];
    const model = ai ? fit(ai.model.split("/").at(-1), 19) : NODES[info.map?.modelNode]?.[5];
    if (on_ && on_.role.textContent !== model) on_.role.textContent = model;
    const wait = (over ? t.t1 : now) - t.t0;
    $("clock").textContent = ms(Math.max(0, wait));
    const pct = Math.min(100, (view.at / (view.table.at(-1)[1] || 1)) * 100);
    $("head").style.left = `calc(${pct}% - 1px)`;
    $("track").setAttribute("aria-valuenow", Math.round(pct));
    const current = t.hops.filter((h) => h.t0 <= now && (h.t1 == null || h.t1 >= now) && !(h.t1 === h.t0 && over)).sort((a, b) => b.t0 - a.t0)[0];
    headline(t, over, current);
    const key = `${t.id}|${current?.id}|${t.hops.length}|${Math.floor(view.at / 200)}`;
    if (key !== lastNow) {
      lastNow = key;
      for (const li of document.querySelectorAll("#steps li")) {
        const h = t.hops.find((x) => x.id === li.dataset.id);
        const isNow = h === current && !over;
        if (isNow && !li.classList.contains("now")) li.scrollIntoView({ block: "nearest" });
        li.classList.toggle("now", isNow);
        li.classList.toggle("later", !!h && h.t0 > now);
      }
    }
  }
  const beat = calm.matches ? 0.8 : 0.65 + 0.3 * Math.sin(performance.now() / 220);
  for (const [id, n] of Object.entries(nodes)) {
    const s = state[id];
    const cls = s?.tone ?? "idle";
    for (const c of ["good", "warn", "bad", "busy", "idle"]) n.g.classList.toggle(`tone-${c}`, c === cls);
    n.aura.setAttribute("fill", `url(#aura-${cls === "idle" ? "good" : cls})`);
    n.aura.setAttribute("opacity", cls === "idle" ? 0 : s.pulse ? beat : cls === "bad" ? 0.95 : 0.6);
    if (n.value.textContent !== (s?.text ?? "")) n.value.textContent = s?.text ?? "";
    n.stop.setAttribute("visibility", s?.stop ? "visible" : "hidden");
  }
  for (const key in parts) parts[key].classList.toggle("on", on.has(key));
  packets(moving);
}

/** The failed step the replay is standing on, if it paused there. */
const halted = () => (!view.playing && view.halt && view.halt.at === view.at && view.trace.hops.includes(view.halt.hop) ? view.halt.hop : null);

function headline(t, over, current) {
  const slow = t.hops.filter((h) => h.score != null && h.t1 > h.t0).sort((a, b) => b.selfMs - a.selfMs)[0];
  const title = `${t.title}${t.status === "running" ? "" : t.score != null && ["turn", "request"].includes(t.kind) ? `, score ${t.score}` : ""}`;
  let sub = "";
  const halt = halted();
  if (halt) sub = `Paused on an error at ${nameOf(halt.block)}: ${halt.label}${halt.detail ? `, ${halt.detail}` : ""}. Press Play to go on.`;
  else if (!over) sub = current ? `${nameOf(current.block)}: ${current.label}${current.detail ? ` (${current.detail})` : ""}` : `Working inside ${nameOf(info.map?.center ?? t.hops[0]?.block)}`;
  else if (t.status === "failed") sub = `Stopped at ${nameOf(t.stoppedAt)}. ${t.reason ?? ""}`;
  else sub = `${t.responseMs ? `First answer after ${ms(t.responseMs)}${t.heldMs ? `, ${ms(t.heldMs)} of it held by the brake` : ""}. ` : ""}${slow ? `Most time: ${nameOf(slow.block)}, ${ms(slow.selfMs)} (${slow.label}).` : ""}`;
  if ($("title").textContent !== title) $("title").textContent = title;
  if ($("sub").textContent !== sub) $("sub").textContent = sub;
  $("sub").classList.toggle("bad", !!halt || (over && t.status === "failed"));
}

function packets(moving) {
  const layer = packetLayer;
  if (!layer) return;
  while (layer.children.length < moving.length) svg("circle", { r: 9 }, layer);
  [...layer.children].forEach((c, i) => {
    const m = moving[i], w = m && wireOf(m[0], m[1]);
    if (!w) return c.setAttribute("visibility", "hidden");
    const [path, flip] = w, k = m[2] < 0.5 ? 2 * m[2] ** 2 : 1 - (-2 * m[2] + 2) ** 2 / 2;
    const p = path.getPointAtLength(path.getTotalLength() * (flip ? 1 - k : k));
    c.setAttribute("cx", p.x); c.setAttribute("cy", p.y);
    c.setAttribute("fill", `var(--${{ busy: "sel", idle: "good" }[m[3]] ?? m[3]})`);
    c.setAttribute("visibility", "visible");
  });
}

// -- the loop ----------------------------------------------------------------------------------------

let last = performance.now();
function frame(now) {
  const dt = Math.min(100, now - last);
  last = now;
  const t = view.trace;
  if (t && !view.overall) {
    if (t.t1 == null) view.table = warp(t, Date.now());
    const end = view.table.at(-1)[1];
    if (view.playing) {
      const lag = end - view.at;
      // following live at real time: catch up after a burst of very short steps
      const rate = view.speed === 1 && view.follow && lag > 500 ? Math.min(4, 1 + lag / 1500) : view.speed;
      const before = toReal(view.table, view.at);
      view.at = Math.min(end + (t.t1 != null ? TRAVEL : 0), view.at + dt * rate);
      if ($("stopon").checked) {
        const at = toReal(view.table, view.at);
        const bad = t.hops.find((h) => h.status === "error" && h.t1 != null && h.t1 > before - 0.001 && h.t1 <= at && !view.paused.has(h.id));
        if (bad) { for (const h of t.hops) if (h.status === "error" && h.t1 <= at) view.paused.add(h.id); if (!view.follow) { view.playing = false; view.halt = { hop: bad, at: view.at }; } }
      }
      if (t.t1 != null && view.at >= end + TRAVEL) {
        if (!view.follow) view.playing = false;
        else if ((view.dwell += dt) > 1200 && view.queue.length) select(traces.get(view.queue.shift()) ?? t, { play: true });
      }
    }
  }
  $("play").textContent = view.playing && (t?.t1 == null || view.at < view.table.at(-1)[1] + TRAVEL) ? "Pause" : "Play";
  render();
  requestAnimationFrame(frame);
}

function step(dir) {
  if (!view.trace) return;
  setFollow(false); view.playing = false; view.overall = false; $("health").setAttribute("aria-pressed", false);
  const stops = view.table.map(([, s]) => s);
  const to = dir > 0 ? stops.find((s) => s > view.at + 1) : stops.findLast((s) => s < view.at - 1);
  view.at = to ?? (dir > 0 ? stops.at(-1) + TRAVEL : 0);
}
function toggle() {
  if (!view.trace) return;
  const end = view.table.at(-1)[1];
  if (view.playing && (view.trace.t1 == null || view.at < end)) { view.playing = false; return setFollow(false); }
  if (view.at >= end) { view.at = 0; view.paused = new Set(); }
  view.playing = true;
}

// -- controls ----------------------------------------------------------------------------------------

$("play").onclick = toggle;
$("next").onclick = () => step(1);
$("prev").onclick = () => step(-1);
$("restart").onclick = () => { view.at = 0; view.paused = new Set(); };
$("speed").onchange = (e) => { view.speed = Number(e.target.value); };
$("follow").onclick = () => { setFollow(!view.follow); if (view.follow) { $("health").setAttribute("aria-pressed", false); const t = [...traces.values()].sort((a, b) => b.t0 - a.t0)[0]; if (t) select(t, { play: true, at: t.t1 == null ? 0 : "end" }); } };
$("health").onclick = () => {
  view.overall = !view.overall; $("health").setAttribute("aria-pressed", view.overall);
  if (view.overall) { setFollow(false); $("title").textContent = "Overall health"; $("sub").textContent = `Typical time and score of each block over ${traces.size} requests`; $("sub").classList.remove("bad"); }
  renderList();
};
function renderFilters() {
  const names = [["all", "All"], ...(info.groups ?? []).map((g) => [g.name, g.name]), ["slow", "Slow"], ["failed", "Failed"]];
  $("filters").replaceChildren(...names.map(([key, label]) => {
    const b = el("button", "", label);
    b.setAttribute("aria-pressed", key === view.filter);
    b.onclick = () => { view.filter = key; renderFilters(); renderList(); };
    return b;
  }));
}
for (const b of document.querySelectorAll("[role=tab]")) b.onclick = () => { for (const o of document.querySelectorAll("[role=tab]")) { o.setAttribute("aria-selected", o === b); $(o.getAttribute("aria-controls")).hidden = o !== b; } view.editing = b.id === "t-look"; document.body.classList.toggle("editing", view.editing); };
const drag = (e) => { const r = $("track").getBoundingClientRect(); setFollow(false); view.playing = false; view.at = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)) * (view.table.at(-1)?.[1] ?? 0); };
$("track").onpointerdown = (e) => { $("track").setPointerCapture(e.pointerId); drag(e); };
$("track").onpointermove = (e) => { if (e.buttons) drag(e); };
addEventListener("keydown", (e) => {
  if (/INPUT|SELECT|BUTTON/.test(e.target.tagName) && e.key === " ") return;
  if (/INPUT|SELECT/.test(e.target.tagName)) return;
  const act = { " ": toggle, ArrowRight: () => step(1), ArrowLeft: () => step(-1), Home: $("restart").onclick }[e.key];
  if (act) { e.preventDefault(); act(); }
});
let brakeDrawn = "";
function renderBrake() {
  const list = info.stages ?? [];
  if (JSON.stringify(list) === brakeDrawn) return;
  brakeDrawn = JSON.stringify(list);
  $("brakeform").replaceChildren(...list.map(([key, label]) => {
    const l = el("label"), i = el("input");
    Object.assign(i, { type: "range", min: 0, max: 5000, step: 250, value: info.hold?.[key] ?? 0, name: key });
    i.oninput = () => { i.nextElementSibling.textContent = i.value > 0 ? ms(Number(i.value)) : "off"; };
    i.onchange = () => post("api/brake", { holdMs: Object.fromEntries([...document.querySelectorAll("#brakeform input")].map((x) => [x.name, Number(x.value)])) });
    l.append(label, i, el("output", "", "off"));
    return l;
  }));
}
const post = (path, data) => fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(data) });

// -- customize: names, places, targets -----------------------------------------------------------------

const lookNow = () => ({ nodes: { ...info.custom?.nodes }, targets: { ...info.custom?.targets } });
async function saveLook(look) {
  const res = await post("api/look", look);
  $("saved").textContent = res.ok ? "Saved" : "Not saved";
}
function editBlock(id) {
  view.block = id;
  const [, , , , name, role] = NODES[id] ?? [];
  const goal = info.custom?.targets?.[id] ?? info.limits?.[id] ?? info.targets?.[id] ?? info.targets?.default ?? { good: 200, bad: 1500 };
  const f = $("lookform");
  f.hidden = false;
  Object.assign(f.elements.name, { value: name ?? id }); f.elements.role.value = role ?? "";
  f.elements.good.value = goal.good; f.elements.bad.value = goal.bad;
  $("lookid").textContent = id;
  $("saved").textContent = "";
}
$("lookform").onsubmit = (e) => {
  e.preventDefault();
  const f = e.target.elements, id = view.block, look = lookNow(), good = Number(f.good.value), bad = Number(f.bad.value);
  if (!(good > 0 && bad > good)) { $("saved").textContent = "Red must be longer than green"; return; }
  look.nodes[id] = { ...look.nodes[id], name: f.name.value.trim() || undefined, role: f.role.value.trim() };
  look.targets[id] = { good, bad };
  saveLook(look);
};
$("hide").onclick = () => { const look = lookNow(); look.nodes[view.block] = { ...look.nodes[view.block], hidden: true }; $("lookform").hidden = true; saveLook(look); };
$("resetlook").onclick = () => { $("lookform").hidden = true; saveLook({}); };
function dragBlock(e, id, g) {
  const at = (ev) => new DOMPoint(ev.clientX, ev.clientY).matrixTransform(map.getScreenCTM().inverse());
  const from = at(e), [x, y] = NODES[id];
  let to = null;
  g.setPointerCapture(e.pointerId);
  g.onpointermove = (ev) => { const p = at(ev); if (to || Math.hypot(p.x - from.x, p.y - from.y) > 6) { to = [Math.round((x + p.x - from.x) / 10) * 10, Math.round((y + p.y - from.y) / 10) * 10]; g.setAttribute("transform", `translate(${to[0] - x} ${to[1] - y})`); } };
  g.onpointerup = g.onpointercancel = () => {
    g.onpointermove = g.onpointerup = g.onpointercancel = null;
    if (!to) return;
    const look = lookNow();
    // the others stay where they are now, also when the map grows
    for (const [k, n] of Object.entries(NODES)) look.nodes[k] = { ...look.nodes[k], at: k === id ? to : [n[0], n[1]] };
    saveLook(look);
  };
}
function renderHidden() {
  $("hiddenlist").replaceChildren(...plan.hidden.map((n) => { const b = el("button", "", `Show ${n.name}`); b.onclick = () => { const look = lookNow(); look.nodes[n.id] = { ...look.nodes[n.id], hidden: undefined }; saveLook(look); }; return b; }));
}

// -- data ------------------------------------------------------------------------------------------------

async function load() {
  const res = await fetch(`api/state${past ? `?from=${past[0]}&to=${past[1]}` : ""}`);
  if (res.status === 401) return signIn(load);
  const s = await res.json();
  if (!res.ok) { info = { ...info, offline: true, why: s.error }; return renderInfo(); }
  if (past) { s.ready = true; s.brakes = false; }
  info = s; insight = { stats: s.stats, advice: s.advice };
  traces.clear();
  for (const t of s.traces) traces.set(t.id, t);
  drawMap(); renderFilters(); renderBrake(); renderHidden(); renderInfo(); renderInsight(); renderRange(); renderSystems();
  const kept = view.trace && traces.get(view.trace.id);
  const start = kept ?? [...traces.values()].sort((a, b) => a.t0 - b.t0).filter((t) => t.kind === "turn" || t.hops.length > 2).at(-1) ?? [...traces.values()].at(-1);
  if (start) select(start, { at: "end", play: view.follow });
  else renderList();
  $("hello").hidden = traces.size > 0;
  $("nothing").textContent = past ? "Nothing is saved for this time." : info.problems?.length ? `These logs cannot be read: ${info.problems.join("; ")}` : "Use your system and its requests show up here.";
  if (!start) { $("title").textContent = "Nothing selected"; $("sub").textContent = ""; for (const id of ["steps", "logs", "segs"]) $(id).replaceChildren(); }
}
function arrive(list) {
  $("hello").hidden = true;
  for (const t of list) {
    const fresh = !traces.has(t.id);
    traces.set(t.id, t);
    if (view.trace?.id === t.id) { view.trace = t; view.table = warp(t, Date.now()); if (!view.overall) panels(); }
    else if (fresh && view.follow && t.title !== "Staff is typing") view.queue.push(t.id);
  }
  if (view.queue.length) {
    // what moved through many blocks matters most: single calls such as polling do not hold it up
    const weight = (id) => { const t = traces.get(id); return t?.kind === "turn" ? 99 : t?.hops.length ?? 0; };
    view.queue.sort((a, b) => weight(b) - weight(a));
    view.queue.length = Math.min(view.queue.length, 6);
    const idle = !view.trace || (view.trace.t1 != null && view.at >= view.table.at(-1)[1]);
    if (idle && view.follow) select(traces.get(view.queue.shift()), { play: true });
  }
  drawMap();
  renderList();
}

// -- live, or a range of time --------------------------------------------------------------------------

const DAY = 86_400_000;
const field = (t) => { const d = new Date(t); return new Date(t - d.getTimezoneOffset() * 60_000).toISOString().slice(0, 16); };
let past = null; // [from, to]
let events;
function choose(range) {
  past = range;
  view.trace = null; view.queue = []; view.overall = false;
  $("health").setAttribute("aria-pressed", false);
  setFollow(!range);
  $("live").setAttribute("aria-pressed", !range);
  $("show").setAttribute("aria-pressed", !!range);
  $("follow").hidden = !!range;
  document.body.classList.toggle("past", !!range);
  history.replaceState(null, "", range ? `?from=${range[0]}&to=${range[1]}` : location.pathname);
  events?.close();
  if (range) load(); else listen();
}
$("live").onclick = () => choose(null);
$("range").onsubmit = (e) => {
  e.preventDefault();
  const f = e.target.elements, from = new Date(f.from.value).getTime(), to = new Date(f.to.value).getTime() + 60_000; // the last minute is part of it
  f.to.setCustomValidity(to > from ? "" : "This is before the start");
  if (e.target.reportValidity()) choose([from, to]);
};
$("range").oninput = () => $("range").elements.to.setCustomValidity("");
function renderRange() {
  const f = $("range").elements;
  if (info.saves === false) { $("range").hidden = true; return; }
  if (!f.from.value) { f.from.value = field(past?.[0] ?? new Date(Date.now() - DAY).setHours(0, 0, 0, 0)); f.to.value = field(past ? past[1] - 60_000 : new Date(Date.now() - DAY).setHours(23, 59, 0, 0)); }
  if (info.days?.length) { f.from.min = f.to.min = field(Date.parse(info.days[0]) - DAY).slice(0, 11) + "00:00"; f.from.max = f.to.max = field(Date.now() + DAY).slice(0, 11) + "00:00"; }
}
async function renderSystems() {
  const res = await fetch("../../api/systems");
  if (!res.ok) return;
  const own = location.pathname.split("/").at(-2), { systems } = await res.json();
  $("system").replaceChildren(...systems.map((s) => new Option(s.name, s.id, false, s.id === own)));
  $("system").hidden = systems.length < 2;
}
$("system").onchange = (e) => { location.href = `../${encodeURIComponent(e.target.value)}/`; };
const here = new URL(".", location.href).href.replace(/\/$/, "");
$("otel").textContent = `OTEL_EXPORTER_OTLP_ENDPOINT=${here}\nOTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`;
$("post").textContent = `curl ${here}/steps -H 'content-type: application/json' \\\n  -d '{"trace":"1","step":"1","block":"api","name":"GET /","ms":12}'`;

function listen() {
events = new EventSource("api/events");
events.addEventListener("traces", (e) => arrive(JSON.parse(e.data)));
events.addEventListener("insight", (e) => { insight = JSON.parse(e.data); renderInsight(); });
events.addEventListener("summary", (e) => { info = { ...info, offline: false, ...JSON.parse(e.data) }; drawMap(); renderBrake(); renderInfo(); });
events.addEventListener("reload", load);
events.onopen = () => { if (!past) load(); };
events.onerror = async () => {
  info = { ...info, offline: true }; renderInfo();
  if (events.readyState !== EventSource.CLOSED) return; // it tries again by itself
  const again = events, res = await fetch("../../api/session").catch(() => null);
  if (again !== events || past) return;
  if (res && !(await res.json()).in) return signIn(listen);
  if (res) load(); // it says what is wrong
  setTimeout(() => { if (again === events && !past) listen(); }, 3000);
};
}
const asked = new URLSearchParams(location.search), span = [Number(asked.get("from")), Number(asked.get("to"))];
choose(span[0] > 0 && span[1] > span[0] ? span : null);
requestAnimationFrame(frame);
