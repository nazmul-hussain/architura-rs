//! Looks at a system it knows nothing about, tries what can be read, learns the formats that cannot,
//! and writes the config. It only reads. Of a container's environment it asks for the names, never the values.

use crate::config::{Place, Source};
use crate::infer::Infer;
use crate::json::{Json, object};
use crate::learn::{Learned, learn, sorts};
use crate::regex::re;
use crate::sources::{What, find, sample};
use crate::step::{self, Step};
use crate::store::Store;
use crate::sys::run;
use crate::text::{Line, cut};
use crate::toml::quote;
use crate::understand::{Fact, Kind, Rule, monitored, understand};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const LINES: usize = 2000;

/// A program that listens on a port.
#[derive(Clone, Debug, Default)]
struct Program {
    id: String,
    name: String,
    command: String,
    port: Option<u16>,
    dir: PathBuf,
    log: Option<PathBuf>,
}

/// What there is to read.
#[derive(Default)]
pub struct Detected {
    pub logs: Vec<Source>,
    programs: Vec<Program>,
    /// Compose projects: name and number of containers
    pub projects: Vec<(String, usize)>,
}

impl Detected {
    pub fn of(logs: Vec<Source>) -> Detected {
        Detected { logs, ..Detected::default() }
    }
}

struct Service {
    lines: usize,
    requests: usize,
    timed: usize,
    ids: usize,
    standard: usize,
    learned: usize,
    store: bool,
    container: Option<String>,
    unread: Vec<Line>,
    known: Vec<Line>,
}
struct Gap {
    service: String,
    why: String,
    wanted: bool,
    seen: bool,
    ways: Vec<String>,
}

/// How well each service can be read.
pub struct Study {
    services: BTreeMap<String, Service>,
    rules: Vec<Learned>,
    gaps: Vec<Gap>,
    connections: Vec<(String, String)>,
}

fn home() -> Option<PathBuf> {
    std::env::home_dir()
}
/// Everything would be "in" these.
fn too_wide(dir: &Path) -> bool {
    dir.parent().is_none() || home().is_some_and(|h| h == dir)
}

/// Programs that listen on a port and were started somewhere in `dir`.
fn programs(dir: &Path) -> Vec<Program> {
    if too_wide(dir) || cfg!(windows) {
        return vec![];
    }
    let mut list: Vec<Program> = vec![];
    for l in run("lsof", &["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]).unwrap_or_default().lines() {
        let Some((kind, rest)) = l.split_at_checked(1) else { continue };
        match (kind, list.last_mut()) {
            ("p", _) => list.push(Program { id: rest.into(), ..Program::default() }),
            ("c", Some(p)) => p.command = rest.into(),
            ("n", Some(p)) => {
                let port = rest.rsplit(':').next().and_then(|n| n.parse::<u16>().ok());
                p.port = [p.port, port].into_iter().flatten().min();
            }
            _ => {}
        }
    }
    if list.is_empty() {
        return list;
    }
    let ids = list.iter().map(|p| p.id.as_str()).collect::<Vec<_>>().join(",");
    let (mut at, mut kind) = (None, "");
    let out = run("lsof", &["-a", "-p", &ids, "-d", "cwd,1", "-Ffpn"]).unwrap_or_default();
    for l in out.lines() {
        let Some((letter, rest)) = l.split_at_checked(1) else { continue };
        match letter {
            "p" => at = list.iter().position(|p| p.id == rest),
            "f" => kind = rest,
            "n" => {
                if let Some(p) = at.map(|i| &mut list[i]) {
                    if kind == "cwd" { p.dir = rest.into() } else { p.log = Some(PathBuf::from(rest)).filter(|p| p.is_file()) }
                }
            }
            _ => {}
        }
    }
    let own = std::process::id().to_string();
    list.retain(|p| p.dir.starts_with(dir) && p.id != own);
    // not itself, nor an editor or another desktop app that was opened in this folder
    for p in &mut list {
        p.command = run("ps", &["-o", "command=", "-p", &p.id]).unwrap_or_default().trim().to_string();
        p.name = p.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    list.retain(|p| !p.command.contains(".app/Contents/") && !p.command.split_whitespace().next().is_some_and(|c| c.ends_with("architura")));
    list
}

fn log_files(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, std::time::SystemTime)>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (name, Ok(kind)) = (e.file_name(), e.file_type()) else { continue };
        let name = name.to_string_lossy();
        if name.starts_with('.') || ["node_modules", "target"].contains(&&*name) || kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            if depth > 1 {
                log_files(&e.path(), depth - 1, out);
            }
        } else if name.ends_with(".log")
            && let Ok(m) = e.metadata()
            && let Ok(at) = m.modified()
            && m.len() > 0
            && at.elapsed().is_ok_and(|a| a.as_secs() < 7 * 86_400)
        {
            out.push((e.path(), at));
        }
    }
}

/// Looks around in `dir` for what can be read.
pub fn detect(dir: &Path) -> Detected {
    let mut projects: BTreeMap<String, (PathBuf, usize)> = BTreeMap::new();
    let format = "{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.docker.compose.project.working_dir\"}}";
    for l in run("docker", &["ps", "--format", format]).unwrap_or_default().lines() {
        let (name, at) = l.split_once('\t').unwrap_or((l, ""));
        if !name.is_empty() {
            projects.entry(name.into()).or_insert_with(|| (at.into(), 0)).1 += 1;
        }
    }
    let wide = too_wide(dir);
    let mut here: Vec<&String> = projects.iter().filter(|(_, (at, _))| !wide && !at.as_os_str().is_empty() && (at.starts_with(dir) || dir.starts_with(at))).map(|(n, _)| n).collect();
    if here.is_empty() {
        // by the name in the compose file
        let file = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"].iter().find_map(|f| std::fs::read_to_string(dir.join(f)).ok());
        if let Some(text) = file {
            let folder = dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            let name = re!(r#"(?m)^name:\s*["']?([\w-]+)"#).find(&text).map_or_else(|| folder.chars().filter(|c| c.is_alphanumeric() || "_-".contains(*c)).collect(), |m| m.at(1).to_string());
            here = projects.keys().filter(|p| **p == name).collect();
        }
    }
    let mut out = Detected { projects: projects.iter().map(|(n, (_, count))| (n.clone(), *count)).collect(), ..Detected::default() };
    if here.len() > 1 {
        out.projects.retain(|(n, _)| here.contains(&n));
        return out; // somebody has to choose
    }
    let source = |from: &str, name: Option<String>| Source::parse(from, dir).ok().map(|s| Source { name: name.or(s.name.clone()), ..s });
    out.logs.extend(here.iter().filter_map(|p| source(&format!("compose:{p}"), None)));
    out.programs = programs(dir);
    out.logs.extend(out.programs.iter().filter_map(|p| source(p.log.as_ref()?.to_str()?, Some(p.name.clone()))));
    if !wide {
        let mut files = vec![];
        log_files(dir, 3, &mut files);
        files.retain(|(p, _)| !out.programs.iter().any(|q| q.log.as_ref() == Some(p)));
        files.sort_by_key(|f| std::cmp::Reverse(f.1));
        out.logs.extend(files.iter().take(10).filter_map(|(p, _)| source(p.to_str()?, None)));
    }
    out
}

fn ways(environment: &str, port: Option<u16>) -> Vec<String> {
    let mut out = vec![];
    if environment.contains("OTEL_") {
        out.push("it is set up for OpenTelemetry: send that to this system's address, protocol http/protobuf".into());
    }
    if let Some(p) = port {
        let other = if p < 55_000 { p + 10_000 } else { p - 10_000 };
        out.push(format!("put a proxy in front of it: [[proxies]] with listen = {other} and to = 'http://localhost:{p}', then use that port"));
    }
    out.push("or log its requests in the standard format, in any language: FORMAT.md".into());
    out
}

fn standard(l: &Line) -> Option<Step> {
    let v = step::in_line(l)?.ok()?;
    step::validate(&v).is_empty().then(|| Step::from_json(&v))
}

fn connections(lines: &[&Line], rules: Vec<Rule>) -> Vec<(String, String)> {
    let (mut store, mut infer, mut swept) = (Store::default(), Infer::new(rules, HashMap::new(), &[]), 0.0);
    for l in lines {
        match standard(l) {
            Some(s) => drop(store.add(s.complete(Some(l)), l.ts)),
            None => infer.handle(l),
        }
        if l.ts - swept > 1000.0 {
            swept = l.ts;
            infer.sweep(l.ts, &mut store);
        }
    }
    infer.sweep(lines.last().map_or(0.0, |l| l.ts) + 60_000.0, &mut store);
    for h in store.traces.iter().filter(|t| t.exact).flat_map(|t| &t.hops).filter(|h| h.from != h.block) {
        infer.link(&h.from, &h.block, &h.kind, "");
    }
    // times are rounded in logs, so now and then a call looks as if it went the other way
    let back = |a: &str, b: &str| infer.links.iter().find(|l| l.from == b && l.to == a).map_or(0, |l| l.count);
    infer.links.iter().filter(|l| l.from != "user" && back(&l.from, &l.to) < 20 * l.count).map(|l| (l.from.clone(), l.to.clone())).collect()
}

const STORE: &str = r"(?i)(^|/)(postgres|postgis|mysql|mariadb|mongo|redis|valkey|memcached|rabbitmq|kafka|cp-kafka|zookeeper|nats|clickhouse|elasticsearch|opensearch|minio|seaweedfs|pgbouncer|vault|mailpit|mailhog)[\w-]*(:|@|$)";

/// Reads a sample of every source and says, service by service, how well that went.
pub fn study(found: &Detected) -> Study {
    let (list, _) = find(&found.logs, &mut false);
    let threads: Vec<_> = list.into_iter().map(|f| std::thread::spawn(move || (sample(&f, LINES).unwrap_or_default(), f))).collect();
    let mut services: BTreeMap<String, Service> = BTreeMap::new();
    let new = || Service { lines: 0, requests: 0, timed: 0, ids: 0, standard: 0, learned: 0, store: false, container: None, unread: vec![], known: vec![] };
    let mut lines: Vec<Line> = vec![];
    for (read, f) in threads.into_iter().filter_map(|t| t.join().ok()) {
        lines.extend(read);
        let s = services.entry(f.src.clone()).or_insert_with(new);
        if let What::Docker(id) = f.what {
            let image = run("docker", &["inspect", &id, "--format", "{{.Config.Image}}"]).unwrap_or_default();
            s.store = re!(STORE).is_match(image.trim());
            s.container = Some(id);
        }
    }
    lines.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    let mut calls: Vec<(Fact, f64)> = vec![];
    let mut links: HashSet<usize> = HashSet::new();
    for (i, l) in lines.iter().enumerate() {
        let s = services.entry(l.src.clone()).or_insert_with(new); // a log store names its own
        s.lines += 1;
        if let Some(own) = standard(l) {
            s.standard += 1;
            s.requests += 1;
            s.timed += 1;
            s.ids += usize::from(!own.trace.is_empty());
            s.known.push(l.clone());
            continue;
        }
        let Some(f) = understand(l, &[]) else {
            if !monitored(&l.text) {
                s.unread.push(l.clone());
            }
            continue;
        };
        s.known.push(l.clone());
        if f.kind == Kind::Link {
            links.insert(i);
        }
        if matches!(f.kind, Kind::Served | Kind::Job | Kind::Called) {
            s.requests += 1;
            s.timed += usize::from(f.ms.is_some());
            s.ids += usize::from(f.trace.is_some());
        }
        if f.kind == Kind::Called {
            calls.push((f, l.ts));
        }
    }
    // a busy service fills its sample sooner: only the time that all samples cover shows who calls whom
    let first = |s: &Service| s.known.iter().chain(&s.unread).map(|l| l.ts).fold(f64::INFINITY, f64::min);
    let start = services.values().filter(|s| s.lines >= LINES).map(first).fold(0.0, f64::max);
    let mut rules = vec![];
    for (name, s) in services.iter_mut().filter(|(_, s)| !s.store) {
        let to: Vec<(Fact, f64)> = calls.iter().filter(|(f, _)| f.to.as_ref() == Some(name)).cloned().collect();
        let all = learn(name, &s.unread.iter().collect::<Vec<_>>(), &to, &s.known.iter().collect::<Vec<_>>());
        s.learned = all.iter().filter(|r| r.sure).map(|r| r.lines).sum();
        rules.extend(all);
    }
    let called: HashSet<&String> = calls.iter().filter_map(|(f, _)| f.to.as_ref()).collect();
    let mut gaps = vec![];
    for (name, s) in services.iter().filter(|(_, s)| !s.store && s.requests + s.learned == 0) {
        let (mut environment, mut port) = (String::new(), None);
        if let Some(id) = &s.container {
            environment = run("docker", &["inspect", id, "--format", "{{range .Config.Env}}{{index (split . \"=\") 0}} {{end}}"]).unwrap_or_default();
            port = run("docker", &["port", id]).ok().and_then(|p| p.lines().next()?.rsplit(':').next()?.trim().parse().ok());
        }
        let seen = called.contains(name);
        let why = if s.lines > 0 { "its lines name no request" } else { "it logs nothing" };
        gaps.push(Gap { service: name.clone(), why: why.into(), wanted: seen || port.is_some(), seen, ways: ways(&environment, port) });
    }
    for p in found.programs.iter().filter(|p| p.log.is_none()) {
        let port = p.port.unwrap_or(0);
        gaps.push(Gap { service: p.name.clone(), why: format!("it listens on port {port} and logs to a terminal"), wanted: true, seen: called.contains(&p.name), ways: ways("", p.port) });
    }
    let sure: Vec<Rule> = rules.iter().filter(|r| r.sure).map(|r| r.rule.clone()).collect();
    let shared: Vec<&Line> = lines.iter().enumerate().filter(|(i, l)| l.ts >= start || links.contains(i)).map(|(_, l)| l).collect();
    Study { connections: connections(&shared, sure), services, rules, gaps }
}

fn percent(n: usize, of: usize) -> usize {
    (100 * n + of / 2).checked_div(of).unwrap_or(0)
}

impl Study {
    /// Nothing was found at all.
    pub fn is_empty(&self) -> bool {
        self.services.is_empty() && self.gaps.is_empty()
    }
    fn state(s: &Service) -> &'static str {
        if s.store {
            "store"
        } else if s.requests + s.learned > 0 {
            "read"
        } else if s.lines > 0 {
            "unreadable"
        } else {
            "silent"
        }
    }

    /// For people.
    pub fn report(&self) -> String {
        let wide = self.services.keys().map(|n| n.chars().count()).max().unwrap_or(0).max(8) + 2;
        let mut out: Vec<String> = vec![];
        for (name, s) in &self.services {
            let n = s.requests + s.learned;
            let (state, mut text) = (Study::state(s), String::new());
            match state {
                "store" => text += "a store, shown through the services that use it",
                "silent" => text += "logs nothing",
                "unreadable" => text += &format!("{} lines, none about a request", s.lines),
                _ => {
                    text += &format!("{n} requests and calls, {}% with a time", percent(s.timed + s.learned, n));
                    if s.ids > 0 {
                        text += &format!(", {}% with a request id", percent(s.ids, n));
                    }
                    if s.standard > 0 {
                        text += &format!("; {} in the standard format", s.standard);
                    }
                    if s.learned > 0 {
                        text += &format!("; {} by a learned format", s.learned);
                    }
                }
            }
            out.push(format!("  {}  {name:wide$}{text}", if ["read", "store"].contains(&state) { "ok" } else { "--" }));
        }
        if !self.connections.is_empty() {
            let list: Vec<String> = self.connections.iter().take(20).map(|(a, b)| format!("{a} > {b}")).collect();
            let more = self.connections.len().saturating_sub(20);
            out.push(format!("\nConnections: {}{}", list.join(", "), if more > 0 { format!(", and {more} more") } else { String::new() }));
        }
        let sure: Vec<&Learned> = self.rules.iter().filter(|r| r.sure).collect();
        if !sure.is_empty() {
            out.push("\nLearned:".into());
            out.extend(sure.iter().map(|r| {
                format!("  {}: \"{}\" is {} {} ({} of {} lines fit a call)", r.from, cut(&r.pattern, 100), r.method.as_deref().unwrap_or(""), r.path.as_deref().unwrap_or(""), r.matched, r.seen)
            }));
        }
        match self.rules.len() - sure.len() {
            0 => {}
            1 => out.push("\n1 more kind of line carries a time but may not be requests. It is in the config, switched off.".into()),
            n => out.push(format!("\n{n} more kinds of line carry a time but may not be requests. They are in the config, switched off.")),
        }
        let (wanted, rest): (Vec<&Gap>, Vec<&Gap>) = self.gaps.iter().partition(|g| g.wanted);
        if !wanted.is_empty() {
            out.push("\nNot seen from the inside:".into());
            for g in wanted {
                out.push(format!("  {}: {}{}", g.service, g.why, if g.seen { "; it is shown through its callers" } else { "" }));
                out.extend(g.ways.iter().map(|w| format!("      {w}")));
            }
        }
        if !rest.is_empty() {
            let names: Vec<&str> = rest.iter().map(|g| g.service.as_str()).collect();
            out.push(format!("\nNothing calls {} and no request is logged there; fine for a tool or a one-off job.", names.join(", ")));
        }
        out.join("\n")
    }

    /// For programs and AI tools.
    pub fn json(&self) -> Json {
        let services: Vec<Json> = self
            .services
            .iter()
            .map(|(name, s)| {
                let left: Vec<&Line> = s.unread.iter().filter(|l| l.json.is_none() && !self.rules.iter().any(|r| r.sure && r.from == *name && r.rule.pattern.is_match(&l.text))).collect();
                let kinds = if s.store { vec![] } else { sorts(&left) };
                let patterns: Vec<Json> = kinds.iter().take(5).map(|k| object! { "lines" => k.lines.len(), "pattern" => cut(&k.pattern, 200) }).collect();
                object! {
                    "name" => name, "state" => Study::state(s), "lines" => s.lines, "requests" => s.requests, "timed" => s.timed, "ids" => s.ids, "standard" => s.standard,
                    "learned" => s.learned, "unread" => if s.store { 0 } else { s.unread.len().saturating_sub(s.learned) }, "patterns" => patterns,
                }
            })
            .collect();
        let rules: Vec<Json> = self
            .rules
            .iter()
            .map(|r| object! { "from" => &r.from, "match" => r.rule.pattern.source(), "method" => r.method.as_ref(), "path" => r.path.as_ref(), "sure" => r.sure, "lines" => r.lines })
            .collect();
        let gaps: Vec<Json> = self.gaps.iter().map(|g| object! { "service" => &g.service, "why" => &g.why, "wanted" => g.wanted, "ways" => g.ways.clone() }).collect();
        let connections: Vec<Json> = self.connections.iter().map(|(a, b)| object! { "from" => a, "to" => b }).collect();
        object! { "services" => services, "rules" => rules, "gaps" => gaps, "connections" => connections }
    }
}

/// `[[logs]]` for one source.
pub fn logs_text(s: &Source) -> String {
    let mut out = format!("[[logs]]\nfrom = {}\n", quote(&s.from));
    let own = matches!(s.place, Place::Docker(_) | Place::Compose(_));
    if let Some(n) = s.name.as_ref().filter(|_| !own) {
        out += &format!("as = {}\n", quote(n));
    }
    for (k, v) in [("query", &s.query), ("index", &s.index)] {
        if let Some(v) = v {
            out += &format!("{k} = {}\n", quote(v));
        }
    }
    out
}

/// The config of a system.
pub fn config_text(name: &str, logs: &[Source], study: Option<&Study>) -> String {
    let mut out = format!("# Written by Architura. Everything here can be changed; docs/config.md says what else fits in.\n# A change is in effect within a second.\n\nname = {}\n", quote(name));
    for l in logs {
        out += &format!("\n{}", logs_text(l));
    }
    let rules = study.map_or(&[][..], |s| &s.rules);
    let text = |r: &Learned| {
        let mut lines = vec!["[[rules]]".to_string(), format!("match = {}", quote(r.rule.pattern.source())), format!("from = {}", quote(&r.from))];
        for (k, v) in [("method", &r.method), ("path", &r.path)] {
            lines.extend(v.as_ref().map(|v| format!("{k} = {}", quote(v))));
        }
        lines
    };
    for r in rules.iter().filter(|r| r.sure) {
        let unit = if r.assumed_ms { "; the number is taken as milliseconds" } else { "" };
        out += &format!(
            "\n# learned: {} of {} such lines were written while {} {} was called{unit}\n{}\n",
            r.matched,
            r.seen,
            r.method.as_deref().unwrap_or(""),
            r.path.as_deref().unwrap_or(""),
            text(r).join("\n")
        );
    }
    let maybe: Vec<&Learned> = rules.iter().filter(|r| !r.sure).collect();
    if !maybe.is_empty() {
        out += "\n# These lines carry a time, but may not be requests: take the # away if they are.\n";
        for r in maybe {
            out += &format!("\n# {}\n", text(r).join("\n# "));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn finds_log_files_learns_and_writes_a_config_that_works() {
        let dir = std::env::temp_dir().join(format!("architura-connect-{}", step::random_hex(6)));
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let start = crate::time::now() - 600_000.0;
        let at = |i: usize, more: f64| crate::time::iso(start + i as f64 * 7000.0 + more);
        let orders: String =
            (0..8).map(|i| format!("{} HTTP Request: POST http://payments:8080/charges \"HTTP/1.1 200 OK\"\n{} \"POST /orders HTTP/1.1\" 201 250ms\n", at(i, 0.0), at(i, 5.0))).collect();
        let payments: String = (0..8).map(|i| format!("[{}] PAY captured order=A{i}F after {}\n{} cleanup removed {i} files took {i}ms\n", at(i, -2.0), 200 + i, at(i, 3000.0))).collect();
        std::fs::write(dir.join("logs/orders.log"), orders).unwrap();
        std::fs::write(dir.join("logs/payments.log"), payments).unwrap();
        let found = detect(&dir);
        assert_eq!(found.logs.len(), 2);
        let s = study(&found);
        let report = s.report();
        assert!(report.contains("orders > payments") && report.contains("POST /charges (8 of 8"), "{report}");
        assert_eq!(s.json().get("services").unwrap().arr().len(), 2);
        let text = config_text("My 'shop'", &found.logs, Some(&s));
        assert!(text.contains("# [[rules]]"), "{text}");
        let c = Config::parse(&text, Path::new("/elsewhere")).unwrap();
        assert_eq!((c.name.as_deref(), c.logs.len(), c.rules.len()), (Some("My 'shop'"), 2, 1));
        assert!(c.logs[0].place == found.logs[0].place);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
