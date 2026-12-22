// Blocks and connections seen in the data -> a map. Callers stand left of what they call. A
// system can place its own blocks (`map.nodes`), and what was moved on the page wins.

export const W = 180, H = 96;
const GAP_X = 70, GAP_Y = 44;
const ROLES = { db: "database", cache: "cache", queue: "queue", ai: "AI model", http: "other service", job: "background jobs", server: "service", work: "service" };

/** Everything known about the system: from the config, the links in the logs and the requests. */
export function gather({ map = {}, links = [], kinds = {}, custom = {} }, traces) {
  const nodes = new Map(), wires = new Map();
  const node = (id) => { if (id && !nodes.has(id)) nodes.set(id, { id, ...map.nodes?.[id] }); };
  const wire = (a, b, more = {}) => {
    if (!a || !b || a === b) return;
    node(a); node(b);
    const back = wires.get(`${b}>${a}`);
    if (!back) wires.set(`${a}>${b}`, { from: a, to: b, count: 0, ...wires.get(`${a}>${b}`), ...more });
  };
  for (const id of Object.keys(map.nodes ?? {})) node(id);
  for (const [a, b, path] of map.wires ?? []) wire(a, b, { path });
  if (!map.closed) {
    for (const l of links) wire(l.from, l.to, { count: l.count, line: l.line });
    for (const t of traces) for (const h of t.hops) { node(h.block); if (h.from !== h.block) wire(h.from, h.block); }
  }
  for (const n of nodes.values()) {
    const mine = custom.nodes?.[n.id] ?? {};
    n.name = mine.name || n.name || (n.id === "user" ? "Outside" : n.id);
    n.role = mine.role ?? n.role ?? (n.id === "user" ? "users, unknown callers" : ROLES[kinds[n.id]] ?? "");
    n.moved = mine.at;
    n.hidden = mine.hidden;
  }
  const shown = [...nodes.values()].filter((n) => !n.hidden), ids = new Set(shown.map((n) => n.id));
  return { nodes: shown, wires: [...wires.values()].filter((w) => ids.has(w.from) && ids.has(w.to)), hidden: [...nodes.values()].filter((n) => n.hidden) };
}

/** id -> [x, y, width, height] */
export function arrange(nodes, wires) {
  const at = {}, free = nodes.filter((n) => { if (n.box) at[n.id] = [...n.box]; return !n.box; });
  const ids = new Set(free.map((n) => n.id)), into = {}, out = {};
  for (const w of wires) if (ids.has(w.from) && ids.has(w.to)) { (out[w.from] ??= []).push(w.to); (into[w.to] ??= []).push(w.from); }
  // column: the longest way from a block nobody calls; a circle is cut where it closes
  const column = {};
  const walk = (id, depth, path) => {
    if (path.has(id) || depth > 12 || column[id] >= depth) return;
    column[id] = depth;
    path.add(id);
    for (const next of out[id] ?? []) walk(next, depth + 1, path);
    path.delete(id);
  };
  if (ids.has("user")) walk("user", 0, new Set());
  for (const n of free) if (!into[n.id] && n.id !== "user") walk(n.id, 1, new Set());
  for (const n of free) if (column[n.id] == null) walk(n.id, 1, new Set());
  const columns = [];
  for (const n of free) (columns[column[n.id]] ??= []).push(n.id);
  const order = {};
  for (let round = 0; round < 4; round++) {
    columns.forEach((list) => {
      const mean = (id) => { const near = [...(into[id] ?? []), ...(round ? out[id] ?? [] : [])].map((x) => order[x]).filter((x) => x != null); return near.length ? near.reduce((a, b) => a + b, 0) / near.length : order[id] ?? 0; };
      const rank = Object.fromEntries(list.map((id) => [id, mean(id)]));
      list.sort((a, b) => rank[a] - rank[b]);
      list.forEach((id, i) => { order[id] = i - (list.length - 1) / 2; });
    });
  }
  const top = Math.max(0, ...Object.values(at).map(([, y, , h]) => y + h + GAP_Y));
  const tallest = Math.max(1, ...columns.filter(Boolean).map((l) => l.length));
  columns.filter(Boolean).forEach((list, x) => list.forEach((id, i) => { at[id] = [x * (W + GAP_X), top + (i + (tallest - list.length) / 2) * (H + GAP_Y), W, H]; }));
  for (const n of nodes) if (n.moved) at[n.id] = [n.moved[0], n.moved[1], at[n.id][2], at[n.id][3]];
  return at;
}

export function bounds(at) {
  const b = Object.values(at);
  if (!b.length) return [0, 0, 1000, 600];
  const x0 = Math.min(...b.map((n) => n[0])) - 30, y0 = Math.min(...b.map((n) => n[1])) - 50;
  return [x0, y0, Math.max(640, Math.max(...b.map((n) => n[0] + n[2])) + 30 - x0), Math.max(300, Math.max(...b.map((n) => n[1] + n[3])) + 50 - y0)];
}

export function route([ax, ay, aw, ah], [bx, by, bw, bh]) {
  const acx = ax + aw / 2, bcx = bx + bw / 2;
  if (bx >= ax + aw || ax >= bx + bw) { // side by side
    const right = bx >= ax + aw, x1 = right ? ax + aw : ax, x2 = right ? bx : bx + bw, mid = (x1 + x2) / 2;
    // a tall block is left at the height of the other one
    const level = (y, h, o, oh) => (h > 2 * oh ? Math.max(y + 25, Math.min(y + h - 25, o + oh / 2)) : y + h / 2);
    const y1 = level(ay, ah, by, bh), y2 = level(by, bh, ay, ah);
    return `M${x1},${y1} C${mid},${y1} ${mid},${y2} ${x2},${y2}`;
  }
  const down = by > ay, y1 = down ? ay + ah : ay, y2 = down ? by : by + bh, mid = (y1 + y2) / 2;
  return `M${acx},${y1} C${acx},${mid} ${bcx},${mid} ${bcx},${y2}`;
}
