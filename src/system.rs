//! One system: its log sources, the requests of the last hours in memory, and its past days on disk.

use crate::adapter::{Adapter, Answer, Program, lock};
use crate::advice::{advice, stats};
use crate::config::{Config, Source};
use crate::db::Db;
use crate::infer::Infer;
use crate::json::{Json, object};
use crate::limits::{DEFAULTS, Limit, Limits};
use crate::proxy;
use crate::sources::{self, From, Stop};
use crate::step::{self, Step};
use crate::store::Store;
use crate::text::{Line, cut};
use crate::time;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const REORDER_MS: f64 = 150.0; // lines of different sources arrive slightly out of order
/// A new system reads this much of its logs, to have past days from the start.
const FIRST_DAYS: f64 = 7.0;
/// How many requests of a range the page gets.
const MAX_RANGE: usize = 500;

type Code = Box<dyn FnMut(&Line) -> Answer + Send>;

struct Core {
    name: Option<String>,
    nodes: Json,
    custom: Json,
    store: Store,
    infer: Infer,
    hold: Vec<(String, f64)>,
    brakes: bool,
    ready: bool,
    sources: Vec<(String, String, String)>, // key, src, name
    pushed: BTreeSet<String>,
    problems: Vec<String>,
    buffer: Vec<Line>,
    pages: Vec<SyncSender<Arc<str>>>,
    blocks: usize,
    changed: bool,
    swept: f64,
    said: HashSet<String>,
}

/// A running system. See [`crate::Server::add`].
pub struct System {
    /// Its name in addresses.
    pub id: String,
    core: Mutex<Core>,
    code: Mutex<Option<Code>>,
    program: Option<Arc<Program>>,
    logs: Vec<Source>,
    hours: f64,
    db: Option<Mutex<Db>>,
    look: Option<PathBuf>,
    stop: Stop,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

fn event(name: &str, data: &Json) -> Arc<str> {
    format!("event: {name}\ndata: {data}\n\n").into()
}

fn page_limits(custom: &Json) -> HashMap<String, Limit> {
    custom.get("targets").map_or(&[][..], Json::obj).iter().filter_map(|(k, v)| Some((k.clone(), Limit::from_json(v)?))).collect()
}

impl Core {
    fn send(&mut self, name: &str, data: &Json) {
        if self.pages.is_empty() {
            return;
        }
        let text = event(name, data);
        // a page that does not keep up is let go; it connects again and loads everything
        self.pages.retain(|p| !matches!(p.try_send(text.clone()), Err(TrySendError::Full(_) | TrySendError::Disconnected(_))));
    }
    fn blocks(&self) -> Vec<String> {
        self.store.blocks().into_iter().map(String::from).collect()
    }
    fn kinds(store: &Store) -> (Json, Json) {
        let kinds = store.kinds.iter().map(|(b, k)| (b.clone(), Json::from(k))).collect();
        let limits = store.kinds.iter().map(|(b, k)| (b.clone(), store.limits.of(b, k).json())).collect();
        (Json::Obj(kinds), Json::Obj(limits))
    }
    fn summary(&self) -> Json {
        let named = |b: &String| self.nodes.get(b).and_then(|n| n.get("name")).map_or_else(|| b.clone(), Json::text);
        let mut stages = vec![Json::Arr(vec!["all".into(), "Every step".into()])];
        stages.extend(self.blocks().iter().map(|b| Json::Arr(vec![b.into(), named(b).into()])));
        let (kinds, limits) = Core::kinds(&self.store);
        let mut sources: Vec<Json> = self.sources.iter().map(|(_, src, name)| object! { "src" => src, "name" => name }).collect();
        sources.extend(self.pushed.iter().map(|src| object! { "src" => src, "name" => "sent by a log tool" }));
        let links: Vec<Json> = self.infer.links.iter().map(|l| object! { "from" => &l.from, "to" => &l.to, "kind" => &l.kind, "count" => l.count, "line" => &l.line }).collect();
        object! {
            "ready" => self.ready, "system" => self.name.as_ref(), "brakes" => self.brakes, "hold" => self.holds(), "stages" => stages, "kinds" => kinds,
            "custom" => self.custom.clone(), "limits" => limits, "links" => links, "lines" => object! { "read" => self.infer.read, "used" => self.infer.used },
            "sources" => sources, "problems" => self.problems.clone(), "exact" => self.brakes || self.store.traces.iter().any(|t| t.exact),
        }
    }
    fn tell_summary(&mut self) {
        if !self.pages.is_empty() {
            let s = self.summary();
            self.send("summary", &s);
        }
    }
    fn holds(&self) -> Json {
        Json::Obj(self.hold.iter().map(|(k, v)| (k.clone(), Json::Num(*v))).collect())
    }
    fn insight(store: &Store) -> Json {
        let list: Vec<Json> = advice(store).iter().map(|a| a.json()).collect();
        object! { "stats" => stats(store), "advice" => list }
    }

    fn add(&mut self, s: Step, now: f64) -> bool {
        let brake = s.brake;
        let ok = self.store.add(s, now);
        let news = (ok && brake && !self.brakes) || self.store.kinds.len() != self.blocks;
        if news {
            self.brakes |= ok && brake;
            self.blocks = self.store.kinds.len();
            self.tell_summary();
        }
        ok
    }
    /// A line and what the adapter made of it.
    fn take(&mut self, line: &Line, answer: Answer) {
        let now = if self.ready { time::now() } else { line.ts };
        match answer {
            None => self.infer.handle(line),
            Some(steps) => {
                for s in steps {
                    self.add(s.complete(Some(line)), now);
                }
            }
        }
        if !self.ready && line.ts - self.swept > 1000.0 {
            self.swept = line.ts;
            self.infer.sweep(line.ts, &mut self.store);
            self.store.sweep(line.ts);
        }
    }
    fn complain(&mut self, what: String) {
        if self.said.len() < 100 && self.said.insert(what.clone()) {
            eprintln!("{what}");
        }
    }
}

/// Names of the first and the last part of an object, joined.
fn join(a: Json, b: Json) -> Json {
    let (Json::Obj(mut a), Json::Obj(b)) = (a, b) else { return Json::Null };
    a.extend(b);
    Json::Obj(a)
}

impl System {
    /// Starts reading. It returns at once; `ready` says when the old logs are read.
    pub(crate) fn start(id: &str, config: Config) -> Result<Arc<System>, String> {
        let look = config.folder.as_ref().map(|f| f.join("architura.look.json"));
        let custom = match look.as_ref().map(std::fs::read_to_string) {
            Some(Ok(text)) => Json::parse(&text).map_err(|e| format!("architura.look.json: {e}"))?,
            _ => Json::Obj(vec![]),
        };
        let nodes = config.map().get("nodes").cloned().unwrap_or_default();
        let stop = Stop::default();
        let system = Arc::new_cyclic(|weak: &Weak<System>| {
            let (mut code, mut program) = (None, None);
            match config.adapter {
                Some(Adapter::Code(f)) => code = Some(f),
                Some(Adapter::Program { command, dir }) => {
                    let me = weak.clone();
                    let out = move |line: Line, answer: Answer| {
                        if let Some(s) = me.upgrade() {
                            lock(&s.core).take(&line, answer);
                        }
                    };
                    program = Some(Program::new(command, dir, Arc::new(out)));
                }
                None => {}
            }
            let limits = Limits { page: page_limits(&custom), config: config.limits };
            let core = Core {
                name: config.name,
                nodes,
                custom,
                store: Store::new(limits),
                infer: Infer::new(config.rules, config.alias, &config.routes),
                hold: vec![],
                brakes: false,
                ready: false,
                sources: vec![],
                pushed: BTreeSet::new(),
                problems: vec![],
                buffer: vec![],
                pages: vec![],
                blocks: 0,
                changed: false,
                swept: 0.0,
                said: HashSet::new(),
            };
            System {
                id: id.into(),
                core: Mutex::new(core),
                code: Mutex::new(code),
                program,
                logs: config.logs,
                hours: config.hours,
                db: config.folder.filter(|_| config.keep_days > 0).map(|f| Mutex::new(Db::new(f, config.keep_days))),
                look,
                stop,
                threads: Mutex::new(vec![]),
            }
        });
        for p in &config.proxies {
            let me = Arc::downgrade(&system);
            let out = move |s: Step| {
                if let Some(me) = me.upgrade() {
                    me.add(s);
                }
            };
            match proxy::open(p, Arc::new(out), system.stop.flag.clone()) {
                Ok(port) => lock(&system.core).sources.push((format!("proxy {port}"), p.name.clone().unwrap_or_else(|| p.to.clone()), format!("http://localhost:{port} for {}", p.to))),
                Err(e) => lock(&system.core).problems.push(e),
            }
        }
        let (a, b) = (system.clone(), system.clone());
        *lock(&system.threads) = vec![std::thread::spawn(move || a.work()), std::thread::spawn(move || b.look_for_logs())];
        Ok(system)
    }

    /// Takes in one step, as the clients and OpenTelemetry send them.
    pub fn add(&self, s: Step) -> bool {
        lock(&self.core).add(s, time::now())
    }
    /// Takes in a line of a log, as if it had been read from a source called `src`.
    pub fn line(&self, text: &str, src: &str) {
        if let Some(l) = crate::text::plain(text, src) {
            self.push(l);
        }
    }
    pub(crate) fn push(&self, line: Line) {
        let mut core = lock(&self.core);
        if core.pushed.len() < 200 {
            core.pushed.insert(line.src.clone());
        }
        core.buffer.push(line);
    }
    /// Are the old logs read?
    pub fn ready(&self) -> bool {
        lock(&self.core).ready
    }
    /// Waits until the old logs are read.
    pub fn wait_ready(&self) {
        while !self.ready() && !self.stop.over() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    /// The requests of the last hours, as the page gets them.
    pub fn requests(&self) -> Vec<Json> {
        lock(&self.core).store.traces.iter().map(|t| t.json()).collect()
    }

    fn handle(&self, line: Line) {
        if let Some(found) = step::in_line(&line) {
            let wrong = found.as_ref().map_or_else(|e| vec![e.clone()], step::validate);
            let mut core = lock(&self.core);
            return match (found, wrong.first()) {
                (Ok(json), None) => core.take(&line, Some(vec![Step::from_json(&json)])),
                (_, e) => core.complain(format!("Step left out, {}: {}. Check the log with: architura check", line.src, e.map_or("", String::as_str))),
            };
        }
        if let Some(p) = &self.program {
            return p.send(line);
        }
        let answer = lock(&self.code).as_mut().and_then(|f| f(&line));
        lock(&self.core).take(&line, answer);
    }

    /// Reads what came in, tells the pages, saves.
    fn work(&self) {
        let (mut told, mut saved, mut tidied) = (Instant::now(), Instant::now(), None::<Instant>);
        while !self.stop.over() {
            std::thread::sleep(Duration::from_millis(50));
            let due = {
                let mut core = lock(&self.core);
                if core.ready {
                    let now = time::now();
                    core.buffer.sort_by(|a, b| a.ts.total_cmp(&b.ts));
                    // a clock that is far ahead must not hold a line back for ever
                    let (due, later) = std::mem::take(&mut core.buffer).into_iter().partition(|l| l.ts <= now - REORDER_MS || l.ts > now + 60_000.0);
                    core.buffer = later;
                    due
                } else {
                    vec![]
                }
            };
            for l in due {
                self.handle(l);
            }
            {
                let mut guard = lock(&self.core);
                let core = &mut *guard;
                if core.ready {
                    let now = time::now();
                    core.infer.sweep(now, &mut core.store);
                    core.store.sweep(now);
                    let changed = core.store.take_changed();
                    if !changed.is_empty() {
                        core.changed = true;
                        core.send("traces", &Json::Arr(changed));
                    }
                    if core.changed && told.elapsed() > Duration::from_secs(2) {
                        (core.changed, told) = (false, Instant::now());
                        if !core.pages.is_empty() {
                            let v = Core::insight(&core.store);
                            core.send("insight", &v);
                        }
                    }
                }
            }
            if saved.elapsed() > Duration::from_millis(500) {
                saved = Instant::now();
                self.save();
            }
            if tidied.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
                tidied = Some(Instant::now());
                if let Some(db) = &self.db {
                    lock(db).tidy();
                }
            }
        }
        self.save();
    }

    fn save(&self) {
        let Some(db) = &self.db else { return };
        let list = lock(&self.core).store.take_finished();
        if let Err(e) = lock(db).save(&list) {
            lock(&self.core).complain(format!("The requests of {} could not be saved: {e}", self.id));
        }
    }

    /// How far back to read. A new system fills its past days too, and after a pause the gap is filled.
    fn since(&self) -> f64 {
        let hours = time::now() - self.hours * 3_600_000.0;
        let Some(db) = self.db.as_ref().filter(|_| self.hours > 0.0) else { return hours };
        let db = lock(db);
        let last = db.days().into_iter().max().and_then(|d| time::parse(&format!("{d}T00:00:00Z")));
        // a day is named in local time, so its start is up to 14 hours away
        let from = last.map_or(time::now() - FIRST_DAYS * 86_400_000.0, |t| t - 14.0 * 3_600_000.0);
        from.max(time::now() - db.keeps() * 86_400_000.0).min(hours)
    }

    fn look_for_logs(self: Arc<Self>) {
        let mut docker = true;
        let (list, errors) = sources::find(&self.logs, &mut docker);
        let since = self.since();
        let threads: Vec<_> = list.into_iter().map(|f| std::thread::spawn(move || (sources::history(&f, since), f))).collect();
        let (mut lines, mut found, mut problems) = (vec![], vec![], errors);
        for (old, f) in threads.into_iter().filter_map(|t| t.join().ok()) {
            match old {
                Ok((l, from)) => {
                    lines.extend(l);
                    found.push((f, from));
                }
                Err(e) => {
                    problems.push(format!("{}: {e}", f.name));
                    found.push((f, From::Time(time::now())));
                }
            }
        }
        lines.sort_by(|a, b| a.ts.total_cmp(&b.ts));
        for l in lines {
            if self.stop.over() {
                return;
            }
            self.handle(l);
        }
        if let Some(p) = &self.program {
            p.settle();
        }
        {
            let mut guard = lock(&self.core);
            let core = &mut *guard;
            let now = time::now();
            core.infer.sweep(now, &mut core.store);
            core.store.sweep(now);
            core.store.take_changed();
            core.problems.extend(problems);
            core.ready = true;
        }
        for (f, from) in found {
            self.follow(f, from);
        }
        lock(&self.core).send("reload", &Json::Bool(true));
        while !self.stop.over() {
            self.stop.sleep(Duration::from_secs(4));
            if self.stop.over() {
                return;
            }
            let (list, errors) = sources::find(&self.logs, &mut docker);
            let now = time::now();
            for f in list {
                let new = !lock(&self.core).sources.iter().any(|(k, ..)| *k == f.key);
                if new {
                    self.follow(f, From::Time(now));
                }
            }
            let mut core = lock(&self.core);
            let kept: Vec<String> = core.problems.iter().filter(|p| !p.ends_with("is not there yet")).cloned().collect();
            let all: Vec<String> = kept.into_iter().chain(errors.into_iter().filter(|e| e.ends_with("is not there yet"))).collect();
            if all != core.problems {
                core.problems = all;
                core.tell_summary();
            }
        }
    }

    fn follow(self: &Arc<Self>, f: sources::Found, from: From) {
        let key = f.key.clone();
        {
            let mut core = lock(&self.core);
            core.sources.push((f.key.clone(), f.src.clone(), f.name.clone()));
            core.tell_summary();
        }
        let (me, other) = (Arc::downgrade(self), Arc::downgrade(self));
        let out = move |l: Line| {
            if let Some(s) = me.upgrade() {
                lock(&s.core).buffer.push(l);
            }
        };
        sources::follow(f, from, Arc::new(out), self.stop.clone(), move || {
            if let Some(s) = other.upgrade() {
                let mut core = lock(&s.core);
                core.sources.retain(|(k, ..)| *k != key);
                core.tell_summary();
            }
        });
    }

    // -- for the web server ---------------------------------------------------------------------------

    pub(crate) fn subscribe(&self) -> Receiver<Arc<str>> {
        let (to, from) = sync_channel(256);
        let mut core = lock(&self.core);
        let _ = to.try_send(event("summary", &core.summary()));
        core.pages.push(to);
        from
    }

    /// Everything the page needs. `None` for the live view, or a range of time.
    pub(crate) fn state(&self, range: Option<(f64, f64)>) -> Result<Json, String> {
        let days = |db: &Option<Mutex<Db>>| db.as_ref().map_or(vec![], |d| lock(d).days());
        let targets = |l: &Limits| {
            let mut all: Vec<(String, Json)> = DEFAULTS.iter().map(|(k, d)| (k.to_string(), l.config.get(*k).unwrap_or(d).json())).collect();
            all.extend(l.config.iter().filter(|(k, _)| !DEFAULTS.iter().any(|(d, _)| d == k)).map(|(k, l)| (k.clone(), l.json())));
            Json::Obj(all)
        };
        let rest = |core: &Core, days: Vec<String>| object! { "map" => object! { "nodes" => core.nodes.clone() }, "groups" => Json::Arr(vec![]), "labels" => Json::Obj(vec![]), "targets" => targets(&core.store.limits), "days" => days, "saves" => self.db.is_some() };
        let Some((from, to)) = range else {
            let days = days(&self.db);
            let core = lock(&self.core);
            let traces: Vec<Json> = core.store.traces.iter().map(|t| t.json()).collect();
            return Ok(join(join(join(core.summary(), Core::insight(&core.store)), rest(&core, days)), object! { "traces" => traces }));
        };
        let db = self.db.as_ref().ok_or("nothing is saved for this system")?;
        let found = lock(db).range(from, to, MAX_RANGE).map_err(|e| e.to_string())?;
        let days = days(&self.db);
        let core = lock(&self.core);
        let store = Store::of_saved(&found.list, core.store.limits.clone());
        // the state of then, with the names and limits of now
        let mut summary = core.summary();
        let (kinds, limits) = Core::kinds(&store);
        if let Json::Obj(all) = &mut summary {
            for (k, v) in all {
                match k.as_str() {
                    "links" => *v = Json::Arr(vec![]),
                    "kinds" => *v = kinds.clone(),
                    "limits" => *v = limits.clone(),
                    _ => {}
                }
            }
        }
        let range = object! { "from" => from, "to" => to, "total" => found.total, "shown" => found.list.len() };
        Ok(join(join(join(summary, Core::insight(&store)), rest(&core, days)), object! { "range" => range, "traces" => found.list }))
    }

    /// One line for the first page.
    pub(crate) fn brief(&self) -> Json {
        let core = lock(&self.core);
        let failed = core.store.traces.iter().filter(|t| t.status == "failed").count();
        let last = core.store.traces.iter().map(|t| t.t0).reduce(f64::max);
        let mut names: Vec<&String> = core.sources.iter().map(|(_, src, _)| src).chain(&core.pushed).collect();
        names.sort();
        names.dedup();
        object! {
            "id" => &self.id, "name" => core.name.as_ref().unwrap_or(&self.id), "ready" => core.ready, "sources" => names, "requests" => core.store.traces.len(),
            "failed" => failed, "last" => last, "problems" => core.problems.clone(), "saves" => self.db.is_some(),
        }
    }

    pub(crate) fn hold(&self) -> Json {
        let core = lock(&self.core);
        object! { "holdMs" => if core.pages.is_empty() { Json::Obj(vec![]) } else { core.holds() } } // nobody watching: no hold
    }
    pub(crate) fn set_hold(&self, v: &Json) -> Result<Json, String> {
        let mut core = lock(&self.core);
        let known = core.blocks();
        let mut hold = vec![];
        for (k, v) in v.get("holdMs").map_or(&[][..], Json::obj) {
            let ms = v.num().filter(|n| (0.0..=5000.0).contains(n) && n.fract() == 0.0 && (k == "all" || known.contains(k))).ok_or("holdMs: { step: 0..5000 }")?;
            if ms > 0.0 {
                hold.push((k.clone(), ms));
            }
        }
        core.hold = hold;
        core.tell_summary();
        Ok(object! { "holdMs" => core.holds() })
    }

    /// What the page changed: names, places and limits of blocks.
    pub(crate) fn set_look(&self, v: &Json) -> Result<Json, String> {
        let word = |n: &Json, k: &str| n.get(k).and_then(Json::str).map(|s| (k.to_string(), Json::from(cut(s, 60))));
        let mut nodes = vec![];
        for (id, n) in v.get("nodes").map_or(&[][..], Json::obj).iter().take(300) {
            let mut one: Vec<(String, Json)> = ["name", "role"].iter().filter_map(|k| word(n, k)).collect();
            if let Some([Json::Num(x), Json::Num(y)]) = n.get("at").map(Json::arr) {
                one.push(("at".into(), Json::Arr(vec![Json::Num(*x), Json::Num(*y)])));
            }
            if n.get("hidden") == Some(&Json::Bool(true)) {
                one.push(("hidden".into(), Json::Bool(true)));
            }
            nodes.push((id.clone(), Json::Obj(one)));
        }
        let limits = page_limits(v);
        let mut targets: Vec<(String, Json)> = limits.iter().take(300).map(|(k, l)| (k.clone(), l.json())).collect();
        targets.sort_by(|a, b| a.0.cmp(&b.0));
        let clean = object! { "nodes" => Json::Obj(nodes), "targets" => Json::Obj(targets) };
        if let Some(path) = &self.look {
            std::fs::write(path, clean.pretty() + "\n").map_err(|e| e.to_string())?;
        }
        let mut core = lock(&self.core);
        core.custom = clean;
        core.store.limits.page = limits;
        core.store.rescore();
        core.send("reload", &Json::Bool(true));
        Ok(object! { "saved" => self.look.is_some() })
    }

    /// Stops reading, and saves what is not saved yet.
    pub fn stop(&self) {
        self.stop.stop();
        if let Some(p) = &self.program {
            p.stop();
        }
        lock(&self.core).pages.clear();
        for t in std::mem::take(&mut *lock(&self.threads)) {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
    }
}
