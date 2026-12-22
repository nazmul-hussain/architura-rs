//! A step: one piece of work that one block did for one request. And the standard format it is written in.

use crate::json::Json;
use crate::regex::re;
use crate::text::Line;
use crate::time;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether a step is reported once, or when it starts and again when it ends.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Event {
    /// Once, when it is over, with [`Step::ms`].
    #[default]
    Whole,
    /// It begins; the end follows.
    Start,
    /// It is over.
    End,
}

/// One piece of work that one block did for one request.
///
/// ```
/// use architura::Step;
/// let step = Step::new("request-1", "database", "Save order").kind("db").at(1_700_000_000_000.0).ms(12.0);
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    /// The request it belongs to.
    pub trace: String,
    /// Its id, unique in its trace. Without one, the times say which step lies in which.
    pub step: Option<String>,
    /// The step that caused it.
    pub parent: Option<String>,
    /// Where the work was done.
    pub block: String,
    /// What was done, in the same words every time.
    pub name: String,
    /// server, http, db, cache, queue, job, ai or default
    pub kind: String,
    /// Is it whole, or does it begin or end?
    pub event: Event,
    /// When it began (for [`Event::End`]: ended), in milliseconds since 1970.
    pub at: Option<f64>,
    /// How long it took.
    pub ms: Option<f64>,
    /// ok, error, cancelled or held
    pub status: Option<String>,
    /// Why it failed.
    pub error: Option<String>,
    /// One more fact, such as `HTTP 201`.
    pub detail: String,
    /// Who asked, for a step without a parent. Default: "user", shown as "Outside".
    pub origin: Option<String>,
    pub(crate) by: Option<String>,
    pub(crate) loose: bool,
    pub(crate) estimated: bool,
    pub(crate) unscored: bool,
    pub(crate) inferred: bool,
    pub(crate) brake: bool,
    pub(crate) line: Option<String>,
}

impl Step {
    /// A finished step of the request `trace`, done in `block`.
    pub fn new(trace: impl Into<String>, block: impl Into<String>, name: impl Into<String>) -> Step {
        Step { trace: trace.into(), block: block.into(), name: name.into(), ..Step::default() }
    }
    /// Its id, unique in its trace.
    pub fn id(mut self, id: impl Into<String>) -> Step {
        self.step = Some(id.into());
        self
    }
    /// The id of the step that caused it. This draws the arrow.
    pub fn parent(mut self, id: impl Into<String>) -> Step {
        self.parent = Some(id.into());
        self
    }
    /// server, http, db, cache, queue, job, ai or default
    pub fn kind(mut self, kind: impl Into<String>) -> Step {
        self.kind = kind.into();
        self
    }
    /// When it began, in milliseconds since 1970. Default: the time of the line, less `ms`.
    pub fn at(mut self, at: f64) -> Step {
        self.at = Some(at);
        self
    }
    /// How long it took, in milliseconds.
    pub fn ms(mut self, ms: f64) -> Step {
        self.ms = Some(ms);
        self
    }
    /// Why it failed.
    pub fn error(mut self, why: impl Into<String>) -> Step {
        self.error = Some(why.into());
        self
    }
    /// One more fact, such as `HTTP 201`.
    pub fn detail(mut self, detail: impl Into<String>) -> Step {
        self.detail = detail.into();
        self
    }
    /// Who asked, for a step without a parent.
    pub fn origin(mut self, block: impl Into<String>) -> Step {
        self.origin = Some(block.into());
        self
    }

    /// Fills in what a step read from a line may leave out.
    pub(crate) fn complete(mut self, line: Option<&Line>) -> Step {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        if let Some(l) = line {
            if self.at.is_none() {
                self.at = Some(l.ts - if self.event == Event::Whole { self.ms.unwrap_or(0.0) } else { 0.0 });
            }
            if self.block.is_empty() && self.event != Event::End {
                self.block = l.src.clone();
            }
            self.line.get_or_insert_with(|| l.text.clone());
        }
        if self.event == Event::Whole {
            self.ms = Some(self.ms.unwrap_or(0.0));
        }
        self.loose = self.step.is_none() && self.parent.is_none();
        if self.step.is_none() {
            self.step = Some(format!("line-{}", SEQ.fetch_add(1, Ordering::Relaxed) + 1));
        }
        self
    }

    /// A step as JSON, as the clients and `POST /steps` send it. Nothing is checked here.
    pub(crate) fn from_json(v: &Json) -> Step {
        let text = |k: &str| v.get(k).map(Json::text).filter(|s| !s.is_empty());
        Step {
            trace: text("trace").unwrap_or_default(),
            step: text("step"),
            parent: text("parent"),
            block: text("block").unwrap_or_default(),
            name: text("name").unwrap_or_default(),
            kind: text("kind").unwrap_or_default(),
            event: match v.get("event").and_then(Json::str) {
                Some("start") => Event::Start,
                Some("end") => Event::End,
                _ => Event::Whole,
            },
            at: v.get("at").and_then(when),
            ms: v.get("ms").and_then(Json::num),
            status: text("status"),
            error: text("error"),
            detail: text("detail").unwrap_or_default(),
            origin: text("origin"),
            by: text("by"),
            brake: v.get("brake").and_then(Json::bool).unwrap_or(false),
            ..Step::default()
        }
    }
}

fn when(v: &Json) -> Option<f64> {
    match v {
        Json::Num(n) => Some(*n),
        Json::Str(s) => time::parse(s).filter(|_| s.len() > 10),
        _ => None,
    }
}

const KINDS: [&str; 8] = ["server", "http", "db", "cache", "queue", "job", "ai", "default"];

/// What is wrong with a step in the standard format, in words; empty when it is right.
/// The rules are those of `schema/step.v1.schema.json`.
pub fn validate(step: &Json) -> Vec<String> {
    let Json::Obj(all) = step else { return vec![format!("step must be a object, not {}", step.kind())] };
    let mut out = Vec::new();
    let has = |k: &str| all.iter().any(|(n, _)| n == k);
    if !has("trace") {
        out.push("\"trace\" is missing".to_string());
    }
    for (k, v) in all {
        let mut say = |what: String| out.push(format!("\"{k}\" {what}"));
        let limits = match k.as_str() {
            "trace" => (1, 128),
            "name" => (1, 120),
            "block" => (1, 60),
            "step" | "parent" => (1, 64),
            "error" => (1, 500),
            "detail" => (0, 500),
            "v" => {
                if *v != Json::Num(1.0) {
                    say("must be 1".into());
                }
                continue;
            }
            "kind" | "status" | "event" => {
                let words: &[&str] = match k.as_str() {
                    "kind" => &KINDS,
                    "status" => &["ok", "error", "cancelled"],
                    _ => &["start", "end"],
                };
                if !v.str().is_some_and(|s| words.contains(&s)) {
                    say(format!("must be one of {}", words.join(", ")));
                }
                continue;
            }
            "ms" => {
                match v {
                    Json::Num(n) if n.is_finite() && *n >= 0.0 => {}
                    Json::Num(_) => say("must be 0 or more".into()),
                    _ => say(format!("must be a number, not {}", v.kind())),
                }
                continue;
            }
            "at" => {
                if when(v).is_none() {
                    say("must be ISO 8601 or milliseconds since 1970".into());
                }
                continue;
            }
            _ => continue,
        };
        match v.str().map(|s| s.chars().count()) {
            None => say(format!("must be a string, not {}", v.kind())),
            Some(n) if n < limits.0 => say("must not be empty".into()),
            Some(n) if n > limits.1 => say(format!("must not be longer than {} characters", limits.1)),
            _ => {}
        }
    }
    let event = step.get("event").and_then(Json::str);
    let needed: &[&str] = match event {
        Some("end") => &["step"],
        Some("start") => &["name", "step"],
        _ => &["name", "ms"],
    };
    out.extend(needed.iter().filter(|k| !has(k)).map(|k| format!("\"{k}\" is missing")));
    out
}

/// The step in a log line: `None` when the line carries none, an error when what is there is no JSON.
pub fn in_line(line: &Line) -> Option<Result<Json, String>> {
    if let Some(j) = &line.json {
        return j.get("architura").map(|s| Ok(s.clone()));
    }
    let i = line.text.find("architura={")?;
    Some(Json::parse(&line.text[i + "architura=".len()..]).map_err(|_| "not JSON up to the end of the line".into()))
}

/// What `architura check` found in a log.
#[derive(Debug, Default)]
pub struct Report {
    /// All lines.
    pub lines: usize,
    /// Correct steps.
    pub steps: usize,
    /// Different requests.
    pub traces: usize,
    /// Names of the blocks.
    pub blocks: Vec<String>,
    /// The number of a line and what is wrong there.
    pub errors: Vec<(usize, Vec<String>)>,
    /// What is right but could be better.
    pub warnings: Vec<String>,
}

/// Checks a whole log.
pub fn inspect<'a>(lines: impl Iterator<Item = &'a str>, src: &str) -> Report {
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    #[derive(Default)]
    struct Trace {
        ids: HashSet<String>,
        parents: HashSet<String>,
        open: HashSet<String>,
    }
    let mut out = Report::default();
    let (mut traces, mut names) = (BTreeMap::<String, Trace>::new(), BTreeMap::<String, BTreeSet<String>>::new());
    for (i, text) in lines.enumerate() {
        out.lines += 1;
        let Some(line) = crate::text::plain(text, src) else { continue };
        let Some(found) = in_line(&line) else { continue };
        let errors = found.as_ref().map_or_else(|e| vec![e.clone()], validate);
        let (Ok(json), true) = (found, errors.is_empty()) else {
            out.errors.push((i + 1, errors));
            continue;
        };
        out.steps += 1;
        let s = Step::from_json(&json);
        let t = traces.entry(s.trace.clone()).or_default();
        t.parents.extend(s.parent.clone());
        if let Some(id) = &s.step {
            t.ids.insert(id.clone());
            match s.event {
                Event::Start => drop(t.open.insert(id.clone())),
                Event::End => drop(t.open.remove(id)),
                Event::Whole => {}
            }
        }
        if s.event != Event::End {
            let block = if s.block.is_empty() { src.to_string() } else { s.block };
            if !out.blocks.contains(&block) {
                out.blocks.push(block.clone());
            }
            names.entry(block).or_default().insert(s.name);
        }
    }
    out.traces = traces.len();
    let all = traces.len();
    let lost = traces.values().filter(|t| t.parents.iter().any(|p| !t.ids.contains(p))).count();
    let open = traces.values().filter(|t| !t.open.is_empty()).count();
    if lost > 0 {
        out.warnings.push(format!("{lost} of {all} traces name a parent that is not in this log. Fine if another service logs it."));
    }
    if open > 0 {
        out.warnings.push(format!("{open} of {all} traces have a step that started and never ended."));
    }
    if out.steps >= 5 && all == out.steps {
        out.warnings.push("Every step has a trace of its own. Pass the trace on, so that the steps of one request are joined.".into());
    }
    for (b, n) in names.iter().filter(|(_, n)| n.len() > 50) {
        out.warnings.push(format!("\"{b}\" uses {} different names. Leave ids out of names: \"GET /orders/:id\".", n.len()));
    }
    out
}

/// `traceparent: 00-<trace>-<step>-01` -> (trace, step)
pub fn traceparent(header: &str) -> Option<(String, String)> {
    let m = re!("^00-([0-9a-f]{32})-([0-9a-f]{16})-").find(header.trim())?;
    Some((m.at(1).into(), m.at(2).into()))
}

/// `n` random bytes in hex. Good for ids, not for secrets.
pub fn random_hex(n: usize) -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut out = String::new();
    while out.len() < 2 * n {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out.truncate(2 * n);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_right_and_what_is_wrong() {
        let errors = |s: &str| validate(&Json::parse(s).unwrap());
        for good in [r#"{"trace":"r","name":"n","ms":0}"#, r#"{"trace":"r","event":"end","step":"1","anything":1}"#, r#"{"trace":"r","name":"n","ms":1,"at":"2026-12-22T10:00:00Z"}"#] {
            assert!(errors(good).is_empty(), "{good}");
        }
        for (bad, about) in [
            (r#"{"name":"n","ms":1}"#, "trace"),
            (r#"{"trace":"r","ms":1}"#, "name"),
            (r#"{"trace":"r","name":"n"}"#, "ms"),
            (r#"{"trace":"r","name":"n","ms":"12"}"#, "ms"),
            (r#"{"trace":"r","name":"n","ms":-1}"#, "ms"),
            (r#"{"trace":7,"name":"n","ms":1}"#, "trace"),
            (r#"{"trace":"r","name":"n","ms":1,"kind":"sql"}"#, "kind"),
            (r#"{"trace":"r","name":"n","ms":1,"at":"yesterday"}"#, "at"),
            (r#"{"trace":"r","name":"n","ms":1,"v":2}"#, "v"),
            (r#"{"trace":"r","name":"n","event":"start"}"#, "step"),
            ("[]", "object"),
            ("\"x\"", "object"),
        ] {
            let e = errors(bad);
            assert!(e.len() == 1 && e[0].contains(about), "{bad}: {e:?}");
        }
    }

    #[test]
    fn where_it_may_stand() {
        let line = |t: &str| crate::text::plain(t, "api").unwrap();
        assert_eq!(in_line(&line(r#"10:00 INFO saved architura={"trace":"r","ms":1}"#)).unwrap().unwrap().to_string(), r#"{"trace":"r","ms":1}"#);
        assert!(in_line(&line(r#"saved architura={"trace":"r"} and more"#)).unwrap().is_err());
        assert!(in_line(&line("the architura=on flag")).is_none());
        let l = Line { ts: 1000.0, src: "api".into(), ..Line::default() };
        let s = Step::new("r", "", "n").ms(30.0).complete(Some(&l));
        assert_eq!((s.at, s.block.as_str(), s.loose), (Some(970.0), "api", true)); // the line is written at the end
        let r = inspect([r#"{"architura":{"trace":"a","name":"n","ms":1,"parent":"9"}}"#, r#"{"architura":{"trace":"a"}}"#, "hello"].into_iter(), "x");
        assert_eq!((r.lines, r.steps, r.errors[0].0, r.warnings.len()), (3, 1, 2, 1));
    }

    #[test]
    fn every_example_in_the_documentation_is_right() {
        let is_step = re!(r#"architura(=|"\s*:)\s*\{""#);
        let lines: Vec<_> = include_str!("../FORMAT.md").lines().filter(|l| is_step.is_match(l) && !l.starts_with("print") && !l.contains("format!")).collect();
        assert!(lines.len() >= 8);
        for l in lines {
            let l = l.trim_start_matches("echo '").trim_end_matches('\'');
            let found = in_line(&crate::text::plain(l, "x").unwrap()).unwrap().unwrap();
            assert!(validate(&found).is_empty(), "{l}");
        }
    }

    #[test]
    fn ids() {
        assert_eq!(random_hex(16).len(), 32);
        assert_ne!(random_hex(8), random_hex(8));
        let id = format!("00-{}-{}-01", "a".repeat(32), "b".repeat(16));
        assert_eq!(traceparent(&id).unwrap().1, "b".repeat(16));
        assert!(traceparent("00-x-y-01").is_none());
    }
}
