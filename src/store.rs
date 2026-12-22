//! Steps -> requests. A request is a trace; its hops say which block worked, from when to when, and
//! how it ended. The last requests are kept in memory.

use crate::json::{Json, object};
use crate::limits::{Limits, covered, score};
use crate::secret::{hex, sha256};
use crate::step::{Event, Step};
use crate::text::{cut, mask};
use std::collections::{BTreeSet, HashMap, HashSet};

const KEEP: usize = 400;
const MAX_HOPS: usize = 1000;
const MAX_LOGS: usize = 160;
const GRACE_MS: f64 = 1500.0; // a remote step can arrive after the first one ended
const STALE_MS: f64 = 60_000.0;

#[derive(Clone, Debug)]
pub struct Hop {
    pub step: String,
    pub block: String,
    pub kind: String,
    pub label: String,
    pub detail: String,
    pub from: String,
    pub t0: f64,
    pub t1: Option<f64>,
    pub self_ms: f64,
    pub status: &'static str,
    pub score: Option<f64>,
    /// index of the step that caused it
    pub parent: Option<usize>,
    pub estimated: bool,
    up: Option<String>,
    by: Option<String>,
    origin: Option<String>,
    loose: bool,
    scored: bool,
}

#[derive(Clone, Debug)]
pub struct Trace {
    pub id: u64,
    pub key: String,
    pub title: String,
    pub t0: f64,
    pub t1: Option<f64>,
    pub status: &'static str,
    pub exact: bool,
    pub shared: bool,
    pub hops: Vec<Hop>,
    pub stopped_at: Option<String>,
    pub reason: Option<String>,
    pub score: Option<f64>,
    logs: Vec<(f64, String, String)>,
    notes: Vec<String>,
    held_ms: f64,
    touched: f64,
    index: HashMap<String, usize>,
}

impl Trace {
    /// The first step: nothing above it, and the earliest of those.
    fn root(&self) -> usize {
        let top = |h: &&(usize, &Hop)| h.1.up.is_none();
        let all: Vec<_> = self.hops.iter().enumerate().collect();
        let list: Vec<_> = if all.iter().any(|h| top(&h)) { all.iter().filter(top).collect() } else { all.iter().collect() };
        let end = |h: &Hop| h.t1.unwrap_or(f64::INFINITY);
        list.into_iter().copied().reduce(|a, b| if b.1.t0 < a.1.t0 || (b.1.t0 == a.1.t0 && end(b.1) > end(a.1)) { b } else { a }).map_or(0, |h| h.0)
    }

    pub fn hop(&self, step: &str) -> Option<&Hop> {
        self.index.get(step).map(|i| &self.hops[*i])
    }

    /// Time and score of every step.
    fn settle(&mut self, limits: &Limits) {
        let mut inner: Vec<Vec<(f64, f64)>> = vec![vec![]; self.hops.len()];
        for h in &self.hops {
            if let (Some(p), Some(t1)) = (h.parent, h.t1) {
                inner[p].push((h.t0, t1));
            }
        }
        for (h, inner) in self.hops.iter_mut().zip(inner) {
            let Some(t1) = h.t1 else { continue };
            h.self_ms = (t1 - h.t0 - covered(h.t0, t1, inner.into_iter())).max(0.0);
            h.score = match h.status {
                "error" => Some(0.0),
                "cancelled" => None,
                _ if !h.scored => None,
                _ => Some(score(h.self_ms, limits.of(&h.block, &h.kind))),
            };
        }
    }

    /// An id that is the same when the same logs are read again.
    fn lasting_id(&self) -> String {
        let root = &self.hops[self.root()];
        let day = (self.t0 / 86_400_000.0).floor();
        let what = if self.key.starts_with("log-") { format!("{} {} {}", self.t0, root.block, root.label) } else { format!("{day} {}", self.key) };
        hex(&sha256(what.as_bytes())[..12])
    }
    /// For the database: id, begin, request.
    fn saved(&self) -> (String, f64, Json) {
        let id = self.lasting_id();
        let json = self.json_as(&id);
        (id, self.t0, json)
    }

    pub fn json(&self) -> Json {
        self.json_as(&format!("request-{}", self.id))
    }
    fn json_as(&self, id: &str) -> Json {
        let hop_id = |i: usize| format!("{id}.{i}");
        let hops: Vec<Json> = self
            .hops
            .iter()
            .enumerate()
            .map(|(i, h)| {
                object! {
                    "id" => hop_id(i), "from" => &h.from, "block" => &h.block, "stage" => &h.kind, "label" => &h.label, "detail" => &h.detail,
                    "t0" => h.t0, "t1" => h.t1, "selfMs" => h.self_ms, "status" => h.status, "score" => h.score,
                    "parent" => h.parent.map(hop_id), "estimated" => h.estimated,
                }
            })
            .collect();
        let logs: Vec<Json> = self.logs.iter().map(|(ts, src, text)| object! { "ts" => *ts, "src" => src, "text" => text }).collect();
        object! {
            "id" => id, "kind" => "request", "title" => &self.title, "t0" => self.t0, "t1" => self.t1, "status" => self.status,
            "exact" => self.exact, "shared" => self.shared, "score" => self.score, "heldMs" => self.held_ms,
            "stoppedAt" => self.stopped_at.as_ref(), "reason" => self.reason.as_ref(), "notes" => self.notes.clone(), "hops" => hops, "logs" => logs,
        }
    }

    /// A request from the database, as far as numbers and suggestions need it.
    fn from_json(v: &Json) -> Option<Trace> {
        let text = |v: &Json, k: &str| v.get(k).map(Json::text).unwrap_or_default();
        let num = |v: &Json, k: &str| v.get(k).and_then(Json::num);
        let list = v.get("hops")?.arr();
        let place: HashMap<&str, usize> = list.iter().enumerate().filter_map(|(i, h)| Some((h.get("id")?.str()?, i))).collect();
        let hops = list
            .iter()
            .map(|h| {
                Some(Hop {
                    step: text(h, "id"),
                    block: text(h, "block"),
                    kind: text(h, "stage"),
                    label: text(h, "label"),
                    detail: text(h, "detail"),
                    from: text(h, "from"),
                    t0: num(h, "t0")?,
                    t1: num(h, "t1"),
                    self_ms: num(h, "selfMs").unwrap_or(0.0),
                    status: ["error", "cancelled", "held"].into_iter().find(|s| *s == text(h, "status")).unwrap_or("ok"),
                    score: num(h, "score"),
                    parent: h.get("parent").and_then(Json::str).and_then(|p| place.get(p)).copied(),
                    estimated: h.get("estimated").and_then(Json::bool).unwrap_or(false),
                    up: None,
                    by: None,
                    origin: None,
                    loose: false,
                    scored: true,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Trace { t1: num(v, "t1"), hops, shared: v.get("shared").and_then(Json::bool).unwrap_or(false), ..Trace::new(0, "", text(v, "title"), num(v, "t0")?, true) })
    }

    fn new(id: u64, key: &str, title: String, t0: f64, exact: bool) -> Trace {
        Trace {
            id,
            key: key.into(),
            title,
            t0,
            t1: None,
            status: "running",
            exact,
            shared: false,
            hops: vec![],
            stopped_at: None,
            reason: None,
            score: None,
            logs: vec![],
            notes: vec![],
            held_ms: 0.0,
            touched: t0,
            index: HashMap::new(),
        }
    }
}

fn clean(text: &str, max: usize) -> String {
    cut(&mask(text), max).to_string()
}

#[derive(Default)]
pub struct Store {
    pub traces: Vec<Trace>,
    /// block -> kind of work, for its look and its limits
    pub kinds: Vec<(String, String)>,
    pub limits: Limits,
    keys: HashMap<String, u64>,
    dirty: BTreeSet<u64>,
    /// finished, and not in the database yet
    unsaved: BTreeSet<u64>,
    saved: HashSet<u64>,
    leaving: Vec<(String, f64, Json)>,
    last: u64,
}

impl Store {
    pub fn new(limits: Limits) -> Store {
        Store { limits, ..Store::default() }
    }
    fn at(&self, key: &str) -> Option<usize> {
        let id = self.keys.get(key)?;
        self.traces.binary_search_by_key(id, |t| t.id).ok()
    }
    pub fn get(&self, key: &str) -> Option<&Trace> {
        self.at(key).map(|i| &self.traces[i])
    }
    fn remove(&mut self, i: usize) {
        let t = self.traces.remove(i);
        self.keys.remove(&t.key);
        self.dirty.remove(&t.id);
        self.saved.remove(&t.id);
        self.unsaved.remove(&t.id);
    }
    fn changed(&mut self, i: usize) {
        let t = &self.traces[i];
        self.dirty.insert(t.id);
        if t.t1.is_some() {
            self.unsaved.insert(t.id);
        }
    }
    /// Finished requests that the database does not have in this form.
    pub fn take_finished(&mut self) -> Vec<(String, f64, Json)> {
        let mut out = std::mem::take(&mut self.leaving);
        for id in std::mem::take(&mut self.unsaved) {
            if let Ok(i) = self.traces.binary_search_by_key(&id, |t| t.id) {
                out.push(self.traces[i].saved());
                self.saved.insert(id);
            }
        }
        out
    }
    /// Requests from the database, to work out numbers and suggestions.
    pub fn of_saved(list: &[Json], limits: Limits) -> Store {
        let mut s = Store::new(limits);
        s.traces = list.iter().filter_map(Trace::from_json).collect();
        for h in s.traces.iter().flat_map(|t| &t.hops) {
            if !s.kinds.iter().any(|(b, _)| *b == h.block) {
                s.kinds.push((h.block.clone(), h.kind.clone()));
            }
        }
        s
    }
    /// The requests that changed since the last time.
    pub fn take_changed(&mut self) -> Vec<Json> {
        let dirty = std::mem::take(&mut self.dirty);
        dirty.iter().filter_map(|id| self.traces.binary_search_by_key(id, |t| t.id).ok()).map(|i| self.traces[i].json()).collect()
    }

    fn open(&mut self, key: &str, title: String, t0: f64, exact: bool) -> usize {
        self.last += 1;
        let id = self.last;
        self.keys.insert(key.into(), id);
        self.traces.push(Trace::new(id, key, title, t0, exact));
        if self.traces.len() > KEEP {
            // single calls such as polling must not push out the requests worth looking at
            let mut small = self.traces.iter().enumerate().filter(|(_, t)| t.t1.is_some() && t.status == "ok" && t.hops.len() < 2).map(|(i, _)| i);
            let first = small.next();
            let old = if small.count() + 1 > KEEP / 4 { first.unwrap_or(0) } else { 0 };
            if self.unsaved.contains(&self.traces[old].id) {
                self.leaving.push(self.traces[old].saved());
            }
            self.remove(old);
        }
        self.traces.len() - 1
    }

    /// Takes one step in. `false` when it cannot be used. `now`: when it was seen.
    pub fn add(&mut self, e: Step, now: f64) -> bool {
        let Some(step) = e.step.as_deref().filter(|_| !e.trace.is_empty() && (!e.block.is_empty() || e.event == Event::End)) else { return false };
        let at = e.at.filter(|a| a.is_finite()).unwrap_or(now);
        let ended = e.event != Event::Start;
        let ms = e.ms.filter(|m| m.is_finite()).map(|m| m.max(0.0));
        let t0 = if e.event == Event::Whole && e.at.is_none() { at - ms.unwrap_or(0.0) } else { at };
        let known = self.at(&e.trace).filter(|i| self.traces[*i].index.contains_key(step));
        if known.is_none() && e.event == Event::End && e.block.is_empty() {
            return false; // the start was never seen
        }
        let n = match known.or_else(|| self.at(&e.trace)) {
            Some(n) => n,
            None => {
                let title = clean(if e.name.is_empty() { &e.block } else { &e.name }, 90);
                self.open(&e.trace, title, t0, !e.inferred)
            }
        };
        let limits = &self.limits;
        let trace = &mut self.traces[n];
        let i = match trace.index.get(step) {
            Some(i) => *i,
            None => {
                if trace.hops.len() >= MAX_HOPS {
                    if trace.hops.len() == MAX_HOPS && trace.notes.is_empty() {
                        trace.notes.push(format!("Only its first {MAX_HOPS} steps are shown."));
                    }
                    return true;
                }
                let block = clean(&e.block, 60);
                let kind = if e.kind.is_empty() { "default".to_string() } else { clean(&e.kind, 20) };
                match self.kinds.iter_mut().find(|(b, _)| *b == block) {
                    None => self.kinds.push((block.clone(), kind.clone())),
                    Some((_, k)) if k == "http" && kind == "server" => *k = kind.clone(),
                    _ => {}
                }
                trace.index.insert(step.into(), trace.hops.len());
                trace.hops.push(Hop {
                    step: step.into(),
                    label: if e.name.is_empty() { block.clone() } else { clean(&e.name, 120) },
                    block,
                    kind,
                    detail: clean(&e.detail, 160),
                    from: String::new(),
                    t0,
                    t1: None,
                    self_ms: 0.0,
                    status: "ok",
                    score: None,
                    parent: None,
                    estimated: e.estimated,
                    up: e.parent.clone(),
                    by: e.by.as_deref().map(|s| clean(s, 60)),
                    origin: e.origin.as_deref().map(|s| clean(s, 60)),
                    loose: e.loose,
                    scored: !e.unscored,
                });
                trace.t0 = trace.t0.min(t0);
                trace.hops.len() - 1
            }
        };
        let hop = &mut trace.hops[i];
        if ended && hop.t1.is_none() {
            let end = if e.event == Event::End { at } else { t0 + ms.unwrap_or(0.0) };
            hop.t1 = Some(end.max(hop.t0));
            hop.status = match e.status.as_deref() {
                _ if e.error.is_some() => "error",
                Some("error") => "error",
                Some("cancelled") => "cancelled",
                Some("held") => "held",
                _ => "ok",
            };
            if hop.status == "held" {
                hop.scored = false;
                trace.held_ms += end.max(hop.t0) - hop.t0;
            }
            if let Some(d) = e.error.as_deref().or(Some(e.detail.as_str()).filter(|d| !d.is_empty())) {
                hop.detail = clean(d, 160);
            }
        }
        trace.touched = trace.touched.max(now);
        if trace.logs.len() < MAX_LOGS {
            let hop = &trace.hops[i];
            let text = e.line.as_deref().map_or_else(
                || {
                    let word = match e.event {
                        Event::Whole => "step",
                        Event::Start => "start",
                        Event::End => "end",
                    };
                    format!("{word} {}{}", hop.label, e.error.as_deref().map_or(String::new(), |x| format!(": {}", clean(x, 160))))
                },
                |l| clean(l, 420),
            );
            let ts = if e.event == Event::End { hop.t1.unwrap_or(hop.t0) } else { hop.t0 };
            trace.logs.push((ts, hop.block.clone(), text));
        }
        link(trace, limits);
        let root = &trace.hops[trace.root()];
        if trace.t1.is_some() || (root.up.is_none() && trace.hops.iter().all(|h| h.t1.is_some())) {
            wrap(trace, limits);
        }
        self.changed(n);
        true
    }

    /// Works out again who called whom, and marks the request as changed.
    pub fn relink(&mut self, key: &str) {
        let Some(n) = self.at(key) else { return };
        let trace = &mut self.traces[n];
        link(trace, &self.limits);
        if trace.t1.is_some() {
            wrap(trace, &self.limits);
        }
        self.changed(n);
    }
    /// Puts a step that was reported on its own under another one.
    pub fn adopt(&mut self, key: &str, step: &str, parent: &str) {
        if let Some(n) = self.at(key)
            && let Some(i) = self.traces[n].index.get(step).copied()
        {
            self.traces[n].hops[i].up = Some(parent.into());
            self.relink(key);
        }
    }
    pub fn drop_key(&mut self, key: &str) {
        if let Some(n) = self.at(key) {
            if self.saved.contains(&self.traces[n].id) {
                let (id, t0, _) = self.traces[n].saved();
                self.leaving.push((id, t0, Json::Null));
            }
            self.remove(n);
        }
    }
    pub fn share(&mut self, key: &str) {
        if let Some(n) = self.at(key) {
            self.traces[n].shared = true;
            self.changed(n);
        }
    }
    /// Changes the names of steps, such as when a word of a path turned out to be a name.
    pub fn rename(&mut self, by: impl Fn(&str, &str) -> Option<String>) {
        for t in &mut self.traces {
            let mut changed = false;
            for h in &mut t.hops {
                if let Some(label) = by(&h.block, &h.label) {
                    h.label = label;
                    changed = true;
                }
            }
            if changed {
                t.title = t.hops[t.root()].label.clone();
                self.dirty.insert(t.id);
                self.unsaved.extend(t.t1.map(|_| t.id));
            }
        }
    }
    /// After a limit changed.
    pub fn rescore(&mut self) {
        for t in &mut self.traces {
            t.settle(&self.limits);
            if t.t1.is_some() {
                grade(t, &self.limits);
            }
        }
    }

    /// Ends what never reported its end.
    pub fn sweep(&mut self, now: f64) {
        for t in self.traces.iter_mut().filter(|t| t.t1.is_none()) {
            // part of a request whose first step is reported elsewhere, or not at all
            if now - t.touched > GRACE_MS && t.hops.iter().all(|h| h.t1.is_some()) {
                wrap(t, &self.limits);
            } else if now - t.touched > STALE_MS {
                t.notes.push("It never reported its end.".into());
                finish(t, t.touched, "cancelled", None, &self.limits);
            } else {
                continue;
            }
            self.dirty.insert(t.id);
            self.unsaved.insert(t.id);
        }
    }

    pub fn blocks(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        self.traces.iter().flat_map(|t| &t.hops).map(|h| h.block.as_str()).filter(|b| seen.insert(*b)).collect()
    }
}

fn link(t: &mut Trace, limits: &Limits) {
    // lines that only share a request id: the shortest step around this one is its caller
    for i in 0..t.hops.len() {
        let h = &t.hops[i];
        let (true, Some(t1)) = (h.loose, h.t1) else { continue };
        let long = t1 - h.t0;
        let around = t.hops.iter().enumerate().filter_map(|(j, o)| {
            let (o1, more) = (o.t1?, o.t1? - o.t0);
            (j != i && o.t0 <= h.t0 + 5.0 && o1 >= t1 - 5.0 && (more > long || (more == long && j < i))).then_some((j, more))
        });
        let near = around.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(j, _)| t.hops[j].step.clone());
        t.hops[i].up = near;
    }
    // a call to a service that reports itself is that service's step, not one of an unknown host
    for i in 0..t.hops.len() {
        let Some(u) = t.hops[i].up.as_ref().and_then(|u| t.index.get(u)).copied() else { continue };
        if t.hops[i].kind == "server" && t.hops[u].kind == "http" {
            let above = t.hops[u].up.as_ref().and_then(|x| t.index.get(x)).map(|x| t.hops[*x].block.clone());
            if let Some(block) = t.hops[u].by.clone().or(above) {
                t.hops[u].block = block;
            }
            t.hops[u].kind = "default".into();
        }
    }
    for i in 0..t.hops.len() {
        let h = &t.hops[i];
        let up = h.up.as_ref().and_then(|u| t.index.get(u)).copied().filter(|u| *u != i);
        let from = match (up, &h.origin, &h.by) {
            (Some(u), ..) => t.hops[u].block.clone(),
            (None, Some(o), _) => o.clone(),
            (None, None, _) if h.up.is_some() => h.block.clone(),
            (None, None, Some(by)) if h.kind != "server" => by.clone(),
            _ => "user".into(),
        };
        (t.hops[i].parent, t.hops[i].from) = (up, from);
    }
    t.title = t.hops[t.root()].label.clone();
    t.settle(limits);
}

fn wrap(t: &mut Trace, limits: &Limits) {
    let root = t.root();
    let failed = t.hops[root].status == "error";
    let deeper = |i: usize| t.hops.iter().any(|c| c.parent == Some(i) && c.status == "error");
    let bad = (0..t.hops.len()).rev().find(|i| t.hops[*i].status == "error" && !deeper(*i));
    let cause = &t.hops[bad.unwrap_or(root)];
    let reason = failed.then(|| if cause.detail.is_empty() { cause.label.clone() } else { format!("{}: {}", cause.label, cause.detail) });
    t.stopped_at = failed.then(|| cause.block.clone());
    let status = if failed {
        "failed"
    } else if t.hops[root].status == "cancelled" {
        "cancelled"
    } else {
        "ok"
    };
    let end = t.hops.iter().map(|h| h.t1.unwrap_or(h.t0)).fold(t.t0, f64::max);
    finish(t, end, status, reason, limits);
}

fn finish(t: &mut Trace, ts: f64, status: &'static str, reason: Option<String>, limits: &Limits) {
    let last = if status == "failed" { "error" } else { status };
    if t.hops.iter().any(|h| h.t1.is_none()) {
        for h in t.hops.iter_mut().filter(|h| h.t1.is_none()) {
            (h.t1, h.status) = (Some(ts.max(h.t0)), last);
        }
        t.settle(limits);
    }
    t.t1 = Some(t.hops.iter().filter_map(|h| h.t1).fold(ts, f64::max));
    t.status = status;
    if reason.is_some() || status != "failed" {
        t.reason = reason;
    }
    grade(t, limits);
}

fn grade(t: &mut Trace, limits: &Limits) {
    if t.status == "failed" {
        t.score = Some(0.0);
        return;
    }
    let lowest = t.hops.iter().filter_map(|h| h.score).reduce(f64::min);
    let whole = score(t.t1.unwrap_or(t.t0) - t.t0 - t.held_ms, limits.request());
    // a group of work has no target of its own
    t.score = Some(if t.hops[t.root()].scored { lowest.unwrap_or(100.0).min(whole) } else { lowest.unwrap_or(100.0) });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(event: Event, step: &str, at: f64) -> Step {
        Step { trace: "t".into(), step: Some(step.into()), event, at: Some(at), ..Step::default() }
    }

    #[test]
    fn a_failure_names_the_block_waiting_is_not_blamed_late_steps_join() {
        let mut s = Store::default();
        let start = |id, block: &str, name: &str, at| Step { block: block.into(), name: name.into(), ..part(Event::Start, id, at) };
        s.add(start("1", "web", "Buy", 1000.0).kind("server"), 1000.0);
        s.add(start("2", "bank", "Charge", 1010.0).parent("1"), 1010.0);
        s.add(part(Event::End, "2", 1510.0).error("declined"), 1510.0);
        s.add(part(Event::End, "1", 1520.0).error("HTTP 502"), 1520.0);
        let t = &s.traces[0];
        assert_eq!((t.status, t.stopped_at.as_deref(), t.reason.as_deref(), t.hops[0].self_ms), ("failed", Some("bank"), Some("Charge: declined"), 20.0));
        s.add(Step::new("t", "db", "Log").id("3").parent("1").at(1511.0).ms(5.0), 1600.0);
        assert_eq!(s.traces[0].hops[2].from, "web");
        assert!(!s.add(Step { trace: "t".into(), ..Step::default() }, 0.0));
        assert!(!s.add(part(Event::End, "9", 0.0), 0.0)); // never started
        assert_eq!(s.take_changed().len(), 1);
        assert!(s.take_changed().is_empty());
    }

    #[test]
    fn work_handed_over_is_not_added_to_the_one_who_answered() {
        let mut s = Store::default();
        s.add(Step::new("t", "api", "Create").id("1").at(0.0).ms(500.0), 0.0);
        s.add(Step::new("t", "worker", "Build").id("2").parent("1").at(900.0).ms(20_000.0), 0.0);
        assert_eq!((s.traces[0].hops[0].self_ms, s.traces[0].t1), (500.0, Some(20_900.0)));
    }

    #[test]
    fn old_requests_make_room_and_silent_ones_end() {
        let mut s = Store::default();
        for i in 0..1000 {
            s.add(Step::new(format!("t{i}"), "a", "x").id("1").at(f64::from(i)).ms(1.0), 0.0);
        }
        assert_eq!((s.traces.len(), s.keys.len()), (KEEP, KEEP));
        s.add(Step { block: "a".into(), ..part(Event::Start, "1", 5000.0) }, 5000.0);
        s.sweep(5000.0 + STALE_MS + 1.0);
        assert_eq!(s.get("t").unwrap().status, "cancelled");
        for i in 0..MAX_HOPS + 50 {
            assert!(s.add(Step::new("big", "a", "x").id(format!("{i}")).at(1.0).ms(1.0), 0.0));
        }
        assert_eq!(s.get("big").unwrap().hops.len(), MAX_HOPS);
    }

    #[test]
    fn what_is_saved_gives_the_same_numbers() {
        let mut s = Store::default();
        let fill = |s: &mut Store| {
            s.add(Step::new("log-7", "web", "GET /").id("1").kind("server").at(1000.0).ms(500.0), 0.0);
            s.add(Step::new("log-7", "db", "SELECT").id("2").parent("1").kind("db").at(1100.0).ms(100.0).error("gone"), 0.0);
        };
        fill(&mut s);
        let saved = s.take_finished();
        assert!(saved.len() == 1 && s.take_finished().is_empty());
        let mut again = Store::default();
        again.add(Step::new("x", "a", "b").ms(1.0), 0.0);
        fill(&mut again);
        assert_eq!(again.take_finished().last().unwrap().2.to_string(), saved[0].2.to_string()); // the same after a restart
        let old = Store::of_saved(&[Json::parse(&saved[0].2.to_string()).unwrap()], Limits::default());
        assert_eq!(crate::advice::stats(&old), crate::advice::stats(&s));
        s.drop_key("log-7");
        assert_eq!(s.take_finished()[0].2, Json::Null); // a monitor after all
    }

    #[test]
    fn a_step_above_itself_does_no_harm() {
        let mut s = Store::default();
        s.add(Step::new("t", "a", "x").id("1").parent("2").ms(1.0), 0.0);
        s.add(Step::new("t", "b", "y").id("2").parent("1").ms(1.0), 0.0);
        s.add(Step::new("u", "b", "y").id("2").parent("2").ms(1.0), 0.0);
        s.sweep(10_000.0);
        assert!(s.traces.iter().all(|t| t.t1.is_some()));
    }
}
