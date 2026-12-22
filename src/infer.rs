//! What single lines say -> requests that move through blocks, without anybody describing the system.
//! Most logs name a call only after it ended and carry no request id, so this waits a moment and then
//! puts together what belongs together:
//!   - a call from A to B and the line B wrote about it are one step;
//!   - the calls A made while it was answering a request belong to that request;
//!   - lines with the same request id are one request;
//!   - calls of a service that never logs a request (sockets, workers) are grouped by pauses.
//!
//! Everything concluded this way is marked as an estimate on the page.

use crate::step::Step;
use crate::store::Store;
use crate::text::{Line, cut, mask};
use crate::understand::{Fact, Kind, Rule, shape, understand};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

const WAIT_MS: f64 = 1500.0; // the two ends of one call are logged within this time
const PAUSE_MS: f64 = 4000.0;
const MAX_KEYS: usize = 20_000;

/// A connection of the map, with how often it was seen and one line that shows it.
#[derive(Clone, Debug)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub count: usize,
    pub line: String,
}

/// A fact with its place in time.
#[derive(Clone, Debug)]
struct Seen {
    f: Fact,
    id: String,
    t0: Option<f64>,
    t1: f64,
    line: String,
    /// this request also has a line of its own from the other side
    twin: bool,
    /// the request id of the service that was called
    own: Option<String>,
    /// the request this belongs to, when that is certain
    owner: Option<String>,
    double: bool,
}

struct Burst {
    key: String,
    root: String,
    t0: f64,
    t1: f64,
}
struct Window {
    key: String,
    t0: f64,
    t1: f64,
    loose: bool,
}
#[derive(Default)]
struct Beat {
    last: Option<f64>,
    gaps: VecDeque<f64>,
    shown: VecDeque<String>,
}
#[derive(Default)]
struct Words {
    all: BTreeSet<String>,
    below: HashMap<String, HashSet<String>>,
    pages: HashSet<String>,
    list: bool,
    done: bool,
}
struct Route {
    block: Option<String>,
    parts: Vec<String>,
}

#[derive(Default)]
pub struct Infer {
    rules: Vec<Rule>,
    alias: HashMap<String, String>,
    routes: Vec<Route>,
    queue: Vec<Seen>,
    calls: Vec<(String, Vec<Seen>)>,
    bursts: HashMap<String, Burst>,
    pub links: Vec<Link>,
    sockets: HashSet<String>,
    words: HashMap<String, Words>,
    windows: HashMap<String, Vec<Window>>,
    beats: HashMap<String, Beat>,
    seq: usize,
    pub read: usize,
    pub used: usize,
}

fn push(list: &mut VecDeque<impl Sized>) {
    if list.len() >= 12 {
        list.pop_front();
    }
}
fn code(status: Option<u16>) -> String {
    status.map_or(String::new(), |s| format!("HTTP {s}"))
}

impl Infer {
    pub fn new(rules: Vec<Rule>, alias: HashMap<String, String>, routes: &[String]) -> Infer {
        let routes = routes.iter().map(|r| Route { block: None, parts: r.split('/').map(String::from).collect() }).collect();
        Infer { rules, alias, routes, ..Infer::default() }
    }

    fn calls_of(&mut self, service: &str) -> &mut Vec<Seen> {
        let i = self.calls.iter().position(|(s, _)| s == service).unwrap_or_else(|| {
            self.calls.push((service.into(), vec![]));
            self.calls.len() - 1
        });
        &mut self.calls[i].1
    }

    pub fn handle(&mut self, line: &Line) {
        self.read += 1;
        let Some(mut f) = understand(line, &self.rules) else { return };
        self.used += 1;
        let real = |name: &String| self.alias.get(name).unwrap_or(name).clone();
        (f.service, f.to) = (real(&f.service), f.to.as_ref().map(real));
        match f.kind {
            Kind::Link => return self.link(&f.service, f.to.as_deref().unwrap_or(""), f.work.as_deref().unwrap_or("default"), &line.text),
            Kind::Socket => drop(self.sockets.insert(f.service.clone())),
            _ => {}
        }
        if f.error.is_none() && f.status.is_some_and(|s| s >= 400) {
            f.error = Some(code(f.status));
        }
        self.seq += 1;
        let e = Seen { t0: f.ms.map(|m| line.ts - m), t1: line.ts, id: format!("log-{}", self.seq), line: line.text.clone(), f, twin: false, own: None, owner: None, double: false };
        if e.f.kind == Kind::Called {
            let service = e.f.service.clone();
            self.calls_of(&service).push(e);
            return;
        }
        // a web server and the application behind it often both log one request
        let same = |s: &&mut Seen| {
            let (Some(a), Some(b)) = (&s.f.path, &e.f.path) else { return false };
            s.f.service == e.f.service && s.f.method == e.f.method && !s.double && (s.t1 - e.t1).abs() < 60.0 && s.f.ms.is_none() != e.f.ms.is_none() && shape(a) == shape(b)
        };
        match self.queue.iter_mut().rev().find(same) {
            None => self.queue.push(e),
            Some(s) => {
                s.double = true;
                s.f.ms = s.f.ms.or(e.f.ms);
                s.t0 = s.t0.or(e.t0);
                s.f.trace = s.f.trace.take().or(e.f.trace);
                s.f.status = s.f.status.or(e.f.status);
            }
        }
    }

    pub fn link(&mut self, from: &str, to: &str, kind: &str, line: &str) {
        if from == to {
            return;
        }
        let line = cut(&mask(line), 200).to_string();
        match self.links.iter_mut().find(|l| l.from == from && l.to == to) {
            Some(l) => (l.count, l.line) = (l.count + 1, line),
            None => self.links.push(Link { from: from.into(), to: to.into(), kind: kind.into(), count: 1, line }),
        }
    }

    /// Something that asks the same thing at a steady pace is a monitor, not a user.
    fn heartbeat(&mut self, s: &Seen, store: &mut Store) -> bool {
        let Some(method) = s.f.method.as_deref().filter(|m| ["GET", "HEAD"].contains(m)) else { return false };
        if self.beats.len() > MAX_KEYS {
            self.beats.clear();
        }
        let b = self.beats.entry(format!("{} {method} {}", s.f.service, s.f.path.as_deref().unwrap_or(""))).or_default();
        if let Some(last) = b.last {
            push(&mut b.gaps);
            b.gaps.push_back(s.t1 - last);
        }
        b.last = Some(s.t1);
        let mut sorted: Vec<f64> = b.gaps.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let mid = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
        let near = sorted.iter().filter(|g| (**g - mid).abs() <= (mid * 0.05).max(300.0)).count();
        if sorted.len() < 5 || mid > 120_000.0 || (near as f64) < sorted.len() as f64 * 0.75 {
            push(&mut b.shown);
            b.shown.push_back(s.f.trace.clone().unwrap_or_else(|| s.id.clone()));
            return false;
        }
        for key in b.shown.drain(..) {
            store.drop_key(&key);
        }
        true
    }

    /// Turns what is complete into requests. `now` is the time of the newest line while old logs are read.
    pub fn sweep(&mut self, now: f64, store: &mut Store) {
        self.pair();
        self.pass_on(now);
        for s in std::mem::take(&mut self.queue) {
            if now - s.t1 < WAIT_MS {
                self.queue.push(s);
            } else if !self.heartbeat(&s, store) {
                self.request(s, store);
            }
        }
        for i in 0..self.calls.len() {
            if self.calls[i].1.last().is_none_or(|c| now - c.t1 < PAUSE_MS) {
                continue;
            }
            let service = self.calls[i].0.clone();
            let mut group: Vec<Seen> = vec![];
            for c in std::mem::take(&mut self.calls[i].1) {
                if group.last().is_some_and(|g| c.t1 - c.f.ms.unwrap_or(0.0) - g.t1 > PAUSE_MS) {
                    self.burst(&service, std::mem::take(&mut group), store);
                }
                group.push(c);
            }
            self.burst(&service, group, store);
        }
    }

    /// B's own line about a call that A logged: the call takes B's time, B's line needs no request of its own.
    fn pair(&mut self) {
        let queue = &mut self.queue;
        for c in self.calls.iter_mut().flat_map(|(_, l)| l) {
            let (false, Some(path)) = (c.twin, &c.f.path) else { continue };
            let form = shape(path);
            let far = |s: &Seen| {
                let same = s.f.trace.is_some() && s.f.trace == c.f.trace;
                (s.t1 - c.t1).abs() + if s.f.path == c.f.path { 0.0 } else { WAIT_MS } + if same { 0.0 } else { 2.0 * WAIT_MS }
            };
            let fits = |s: &Seen| Some(&s.f.service) == c.f.to.as_ref() && s.f.method == c.f.method && (s.t1 - c.t1).abs() < WAIT_MS && s.f.path.as_ref().is_some_and(|p| shape(p) == form);
            let near = queue.iter().enumerate().filter(|(_, s)| fits(s)).min_by(|a, b| far(a.1).total_cmp(&far(b.1))).map(|(i, _)| i);
            let Some(i) = near else { continue };
            let s = queue.remove(i);
            c.twin = true;
            c.own = s.f.trace.clone();
            c.f.trace = c.f.trace.take().or(s.f.trace);
            if let (None, Some(ms)) = (c.f.ms, s.f.ms) {
                (c.f.ms, c.t0) = (Some(ms), Some(c.t1 - ms));
            }
        }
    }

    /// A proxy or a web front end answered the same request around it: it passed the request on.
    fn pass_on(&mut self, now: f64) {
        let bare = |p: &str| p.split('?').next().unwrap_or("").to_string();
        let mut i = 0;
        while i < self.queue.len() {
            let s = &self.queue[i];
            let around = |q: &&Seen| {
                let (Some(sp), Some(qp)) = (&s.f.path, &q.f.path) else { return false };
                q.f.service != s.f.service
                    && q.f.method == s.f.method
                    && q.f.ms.is_some_and(|m| s.f.ms.is_none_or(|n| m >= n))
                    && sp.len() > 1
                    && bare(qp).ends_with(&bare(sp))
                    && q.t1 >= s.t1 - 5.0
                    && q.t0.is_some_and(|t| t <= s.t0.unwrap_or(s.t1) + 5.0)
            };
            let front = if s.f.path.is_none() || now - s.t1 < WAIT_MS / 2.0 { None } else { self.queue.iter().find(around).map(|p| (p.id.clone(), p.f.service.clone())) };
            let Some((owner, from)) = front else {
                i += 1;
                continue;
            };
            let mut s = self.queue.remove(i);
            (s.f.kind, s.f.to, s.twin, s.own, s.owner) = (Kind::Called, Some(s.f.service.clone()), true, s.f.trace.clone(), Some(owner));
            self.calls_of(&from).push(s);
        }
    }

    /// Calls that `service` made between two moments, taken out of the waiting list. `own`: its request id.
    fn take(&mut self, key: &str, service: &str, (t0, t1): (f64, f64), owner: &str, own: Option<&String>, store: &mut Store) -> Vec<Seen> {
        let list = std::mem::take(self.calls_of(service));
        let fits = |c: &Seen| {
            let whose = match &c.owner {
                Some(o) => o == owner,
                None => !(own.is_some() && c.f.trace.is_some() && own != c.f.trace.as_ref()),
            };
            whose && c.t1 >= t0 - 5.0 && c.t1 <= t1 + 5.0
        };
        let (mine, rest): (Vec<_>, Vec<_>) = list.into_iter().partition(fits);
        *self.calls_of(service) = rest;
        // it answered two requests at once and nothing in the lines says which call was for which
        let loose = mine.iter().any(|c| c.owner.is_none() && c.f.trace.is_none());
        let open = self.windows.entry(service.into()).or_default();
        open.retain(|w| w.t1 > t0 - 60_000.0);
        for w in open.iter().filter(|w| w.key != key && w.t0 < t1 && w.t1 > t0 && (w.loose || loose)) {
            store.share(&w.key);
            store.share(key);
        }
        open.push(Window { key: key.into(), t0, t1, loose });
        mine
    }

    fn request(&mut self, s: Seen, store: &mut Store) {
        let t0 = s.t0.unwrap_or(s.t1);
        // a long request: its calls were already shown while it was still running
        let old = self.bursts.get(&s.f.service).filter(|b| s.f.trace.is_none() && b.t0 >= t0 - 5.0 && b.t1 <= s.t1 + 5.0).map(|b| (b.key.clone(), b.root.clone()));
        let key = s.f.trace.clone().or_else(|| old.as_ref().map(|o| o.0.clone())).unwrap_or_else(|| s.id.clone());
        let job = s.f.kind == Kind::Job;
        let step = Step {
            step: Some(s.id.clone()),
            kind: if job { "job" } else { "server" }.into(),
            error: s.f.error.clone(),
            detail: code(s.f.status),
            estimated: s.f.ms.is_none(),
            loose: s.f.trace.is_some(),
            origin: job.then(|| s.f.service.clone()),
            line: Some(s.line.clone()),
            ..Step::new(key.clone(), s.f.service.clone(), s.f.name.clone()).at(t0).ms(s.t1 - t0)
        };
        self.emit(step, store);
        if let Some((_, root)) = old {
            store.adopt(&key, &root, &s.id);
            self.bursts.remove(&s.f.service);
        }
        let list = self.take(&key, &s.f.service, (t0, s.t1), &s.id, s.f.trace.as_ref(), store);
        self.children(&key, &s.id, &s.f.service, list, t0, 0, store);
    }

    #[allow(clippy::too_many_arguments)]
    fn children(&mut self, key: &str, parent: &str, from: &str, list: Vec<Seen>, start: f64, depth: usize, store: &mut Store) {
        let mut last = start;
        for c in list {
            let to = c.f.to.clone().unwrap_or_default();
            let t0 = c.t0.filter(|_| c.f.ms.is_some()).unwrap_or(last.min(c.t1));
            let kind = if c.twin { "server".into() } else { c.f.work.clone().unwrap_or_else(|| "http".into()) };
            let step = Step {
                step: Some(c.id.clone()),
                parent: Some(parent.into()),
                kind,
                error: c.f.error.clone(),
                detail: code(c.f.status),
                estimated: c.f.ms.is_none(),
                line: Some(c.line.clone()),
                ..Step::new(key, to.clone(), c.f.name.clone()).at(t0).ms(c.t1 - t0)
            };
            self.emit(step, store);
            if depth < 6 && to != from {
                let inner = self.take(key, &to, (t0, c.t1), &c.id, c.own.as_ref(), store);
                self.children(key, &c.id, &to, inner, t0, depth + 1, store);
            }
            last = c.t1;
        }
    }

    fn burst(&mut self, service: &str, list: Vec<Seen>, store: &mut Store) {
        let (Some(first), Some(last)) = (list.first(), list.last()) else { return };
        let t0 = list.iter().map(|c| c.t0.unwrap_or(c.t1)).fold(f64::INFINITY, f64::min);
        let t1 = last.t1;
        let key = list.iter().find_map(|c| c.f.trace.clone()).unwrap_or_else(|| format!("{}-burst", first.id));
        let root = format!("{key}-root");
        let name = if list.len() == 1 { first.f.name.clone() } else { format!("Work in {service}") };
        let origin = (!self.sockets.contains(service)).then(|| service.to_string());
        let step = Step { step: Some(root.clone()), kind: "work".into(), estimated: true, unscored: true, origin, ..Step::new(key.clone(), service, name).at(t0).ms(t1 - t0) };
        self.emit(step, store);
        self.children(&key, &root, service, list, t0, 0, store);
        self.bursts.insert(service.into(), Burst { key, root, t0, t1 });
    }

    /// `/products/low-tide` and `/products/metronome` are one kind of request. A word in a path is a name
    /// when many differ in that place and `/products` is a page itself, or the same page lies below them.
    fn route(&mut self, block: &str, name: &str, store: &mut Store) -> String {
        let Some(path) = name.split_once(' ').filter(|(v, p)| v.bytes().all(|b| b.is_ascii_uppercase()) && p.starts_with('/') && !p.contains(' ')).map(|(_, p)| p) else { return name.into() };
        let parts: Vec<&str> = path.split('/').collect();
        for (i, word) in parts.iter().enumerate().skip(1) {
            if word.is_empty() || word.starts_with(':') || self.words.len() > MAX_KEYS {
                continue;
            }
            let prefix = parts[..i].join("/");
            let listed = i > 1 && self.words.get(&format!("{block} {}", parts[..i - 1].join("/"))).is_some_and(|w| w.pages.contains(parts[i - 1]));
            let seen = self.words.entry(format!("{block} {prefix}")).or_default();
            if seen.done {
                continue;
            }
            if seen.all.len() < 40 {
                seen.all.insert(word.to_string());
            }
            if let Some(under) = parts.get(i + 1).filter(|u| !u.is_empty() && !u.starts_with(':'))
                && seen.below.len() < 40
            {
                seen.below.entry(under.to_string()).or_default().insert(word.to_string());
            }
            seen.list |= listed;
            if i == parts.len() - 1 && seen.pages.len() < 1000 {
                seen.pages.insert(word.to_string());
            }
            if seen.all.len() >= 40 || (seen.list && prefix.ends_with('s') && seen.all.len() >= 5) || seen.below.values().any(|w| w.len() >= 3) {
                seen.done = true;
                self.routes.push(Route { block: Some(block.into()), parts: format!("{prefix}/:name").split('/').map(String::from).collect() });
                let routes = &self.routes;
                store.rename(|b, label| Some(fit(routes, b, label)).filter(|n| n != label));
            }
        }
        fit(&self.routes, block, name)
    }

    fn emit(&mut self, mut e: Step, store: &mut Store) {
        e.name = self.route(&e.block, &e.name, store);
        e.inferred = true;
        let from = match &e.parent {
            Some(p) => store.get(&e.trace).and_then(|t| t.hop(p)).map(|h| h.block.clone()),
            None => Some(e.origin.clone().unwrap_or_else(|| "user".into())),
        };
        if let Some(from) = from {
            self.link(&from, &e.block, &e.kind, e.line.as_deref().unwrap_or(""));
        }
        let now = crate::time::now();
        store.add(e, now);
    }
}

fn fit(routes: &[Route], block: &str, name: &str) -> String {
    let mut name = name.to_string();
    for r in routes.iter().filter(|r| r.block.as_deref().is_none_or(|b| b == block)) {
        let Some((verb, path)) = name.split_once(' ') else { break };
        let parts: Vec<&str> = path.split('/').collect();
        let same = parts.len() >= r.parts.len() && r.parts.iter().zip(&parts).all(|(a, b)| a == b || (a.starts_with(':') && !b.is_empty()));
        if same {
            let all: Vec<&str> = r.parts.iter().map(String::as_str).chain(parts[r.parts.len()..].iter().copied()).collect();
            name = format!("{verb} {}", all.join("/"));
        }
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advice::advice;
    use crate::understand::tests::{line, rule};

    const T: f64 = 1.7e12;
    fn infer(lines: &[(f64, &str, &str)]) -> (Store, Infer, Vec<String>) {
        let (mut s, mut i) = (Store::default(), Infer::default());
        for (at, src, text) in lines {
            i.handle(&line(text, src, T + at));
            i.sweep(T + at, &mut s);
        }
        i.sweep(T + 1e6, &mut s);
        s.sweep(f64::MAX);
        let mut wires: Vec<_> = i.links.iter().map(|l| format!("{}>{}", l.from, l.to)).collect();
        wires.sort();
        (s, i, wires)
    }

    #[test]
    fn the_architecture_comes_out_of_lines_that_share_no_id() {
        let (s, _, wires) = infer(&[
            (100.0, "web", "level=info started"),
            (140.0, "stock", r#"x "GET /stock/7 HTTP/1.1" 200 1 "-" "-" 0.030"#),
            (142.0, "web", r#"HTTP Request: GET http://stock:80/stock/7 "HTTP/1.1 200 OK""#),
            (200.0, "web", "method=POST path=/buy status=200 duration=100ms"),
        ]);
        assert_eq!(wires, ["user>web", "web>stock"]);
        assert_eq!((s.traces.len(), s.traces[0].title.as_str()), (1, "POST /buy"));
        let call = &s.traces[0].hops[1];
        assert_eq!((call.block.as_str(), call.from.as_str(), call.parent, (call.t1.unwrap() - call.t0).round()), ("stock", "web", Some(0), 30.0));
    }

    #[test]
    fn ids_join_monitors_and_double_lines_go_a_proxy_passes_on() {
        let (s, ..) = infer(&[
            (100.0, "b", r#"{"request_id":"r1","method":"GET","path":"/b","status":200,"duration_ms":20}"#),
            (150.0, "a", r#"{"request_id":"r1","method":"GET","path":"/a","status":200,"duration_ms":100}"#),
        ]);
        assert_eq!((s.traces.len(), s.traces[0].title.as_str(), s.traces[0].hops[0].from.as_str()), (1, "GET /a", "a"));
        let steady: Vec<_> = (0..12).map(|n| (f64::from(n) * 5000.0, "web", "GET /login 200 3ms")).collect();
        assert_eq!(infer(&steady).0.traces.len(), 0);
        let (s, ..) = infer(&[(100.0, "web", r#"x "GET /p HTTP/1.1" 200 OK"#), (101.0, "web", r#"{"method":"GET","path":"/p","status":200,"duration_ms":9}"#)]);
        assert_eq!(s.traces.len(), 1);
        assert_eq!(infer(&[(100.0, "app", "GET /x/list 200 20ms"), (103.0, "front", "GET /api/x/list 200 30ms")]).2, ["front>app", "user>front"]);
    }

    #[test]
    fn a_shop_refused_requests_product_names_two_customers_at_once() {
        let (mut s, mut i) = (Store::default(), Infer::new(vec![rule(r"PAY (\w+) after (?<ms>\d+)", &[("method", "POST"), ("path", "/charges")])], HashMap::new(), &[]));
        i.handle(&line(r#"{"method":"GET","path":"/products","status":200,"duration_ms":3}"#, "gateway", T));
        let mut log = |at: f64, src: &str, text: &str| i.handle(&line(text, src, T + at));
        let mut page = |at: f64, slug: &str, id: &str| {
            log(at + 12.0, "catalog", "SELECT * FROM products (1.0 ms)");
            log(at + 14.0, "catalog", &format!(r#""GET /products/{slug} HTTP/1.1" 200"#));
            log(at + 15.0, "gateway", &format!(r#"{{"request_id":"{id}","method":"GET","url":"http://catalog:8000/products/{slug}","upstream":"catalog","status":200,"duration_ms":10}}"#));
            log(at + 16.0, "gateway", &format!(r#"{{"request_id":"{id}","method":"GET","path":"/products/{slug}","status":200,"duration_ms":14}}"#));
        };
        for (n, slug) in ["low-tide", "metronome", "noon", "frost", "fleet", "ridge"].iter().enumerate() {
            page(5000.0 * (n as f64 + 1.0), slug, &format!("a{n}"));
        }
        page(60_000.0, "low-tide", "b1");
        page(60_003.0, "noon", "b2");
        log(50_300.0, "payments", "PAY declined after 200");
        log(50_301.0, "orders", r#"HTTP Request: POST http://payments:8080/charges "HTTP/1.1 402 Payment Required""#);
        log(50_302.0, "orders", r#""POST /orders HTTP/1.1" 402 210ms"#);
        i.sweep(T + 1e5, &mut s);
        let names: BTreeSet<_> = s.traces.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["GET /products", "GET /products/:name", "POST /orders"]);
        let order = s.traces.iter().find(|t| t.title == "POST /orders").unwrap();
        assert_eq!((order.status, order.stopped_at.as_deref(), order.hops.iter().find(|h| h.block == "payments").unwrap().self_ms.round()), ("failed", Some("payments"), 200.0));
        for id in ["b1", "b2"] {
            let both = s.get(id).unwrap();
            assert!(both.shared && both.hops.iter().filter(|h| h.block == "catalog").count() == 1);
        }
        assert!(!s.get("a0").unwrap().shared);
        assert_eq!(advice(&s).iter().map(|a| format!("{} {}", a.block, a.title)).collect::<Vec<_>>(), ["payments POST /charges refuses requests"]);
    }

    #[test]
    fn a_service_that_is_down_is_named_by_its_caller() {
        let (s, ..) = infer(&[
            (20.0, "orders", "ERROR orders POST http://payments:8080/charges failed: ConnectError"),
            (25.0, "orders", r#""POST /orders HTTP/1.1" 503 20ms"#),
            (9000.0, "gateway", r#"{"level":"error","request_id":"r9","msg":"upstream failed","method":"GET","url":"http://catalog:8000/products","error":"ECONNREFUSED"}"#),
            (9001.0, "gateway", r#"{"level":"info","request_id":"r9","method":"GET","path":"/api/products","status":503,"duration_ms":12}"#),
        ]);
        let seen: Vec<_> = s.traces.iter().map(|t| (t.stopped_at.as_deref().unwrap(), t.reason.as_deref().unwrap())).collect();
        assert_eq!(seen, [("payments", "POST /charges: ConnectError"), ("catalog", "GET /products: ECONNREFUSED")]);
    }
}
