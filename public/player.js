// The clock of a replay. Real time is stretched so that a 3 ms hop can still be seen: every
// stretch between two events lasts at least MIN_MS on screen. Everything drawn is a function of
// one real-time position, so pausing, stepping and scrubbing need no code of their own.

export const MIN_MS = 240;

export function edges(trace, now) {
  const at = new Set([trace.t0]);
  for (const h of trace.hops) { at.add(h.t0); if (h.t1 != null) at.add(h.t1); }
  if (trace.t1 == null) at.add(Math.max(now, ...at));
  return [...at].sort((a, b) => a - b).filter((t, i, l) => i === 0 || t - l[i - 1] > 0.5);
}

/** Pairs [real, shown] with both increasing. */
export function warp(trace, now) {
  let shown = 0;
  return edges(trace, now).map((t, i, l) => {
    if (i) shown += Math.max(MIN_MS, t - l[i - 1]);
    return [t, shown];
  });
}

function between(table, value, from, to) {
  if (!table.length) return 0;
  if (value <= table[0][from]) return table[0][to];
  for (let i = 1; i < table.length; i++) {
    const [a, b] = [table[i - 1], table[i]];
    if (value <= b[from]) return a[to] + ((value - a[from]) / (b[from] - a[from] || 1)) * (b[to] - a[to]);
  }
  return table.at(-1)[to];
}
export const toReal = (table, shown) => between(table, shown, 1, 0);
export const toShown = (table, real) => between(table, real, 0, 1);
