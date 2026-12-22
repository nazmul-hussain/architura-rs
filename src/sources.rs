//! Log lines of the system, read-only. One method for each kind of source: a file is checked for new
//! lines, a tool is run with its own follow command, a log store is asked over HTTP.

use crate::adapter::lock;
use crate::config::{Place, Source};
use crate::http::{ask, encode};
use crate::json::{Json, object};
use crate::sys;
use crate::text::{self, Line, shipped};
use crate::time;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FILE_EVERY: Duration = Duration::from_millis(200);
const ASK_EVERY: Duration = Duration::from_secs(1);
const MAX_HISTORY: u64 = 64 << 20;
const MAX_LINE: usize = 1 << 20;

/// A source that is there now.
#[derive(Clone, Debug)]
pub struct Found {
    /// What makes it the same source the next time.
    pub key: String,
    /// The name its lines carry.
    pub src: String,
    /// What to call it on the page.
    pub name: String,
    pub what: What,
}
#[derive(Clone, Debug)]
pub enum What {
    File(PathBuf),
    Docker(String),
    Run(String),
    Store(Source),
}

/// Where to go on after the lines that were read at the start.
#[derive(Clone, Copy, Debug)]
pub enum From {
    Byte(u64),
    Time(f64),
}

pub type Out = Arc<dyn Fn(Line) + Send + Sync>;

/// What is stopped together: threads by the flag, programs by ending them.
#[derive(Clone, Default)]
pub struct Stop {
    pub flag: Arc<AtomicBool>,
    children: Arc<Mutex<Vec<Arc<Mutex<Child>>>>>,
}
impl Stop {
    pub fn over(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
    pub fn stop(&self) {
        self.flag.store(true, Ordering::Relaxed);
        for c in lock(&self.children).drain(..) {
            sys::end(&mut lock(&c), false);
        }
    }
    /// Sleeps, but not longer than it has to run.
    pub fn sleep(&self, time: Duration) {
        let mut left = time;
        while !left.is_zero() && !self.over() {
            let part = left.min(Duration::from_millis(100));
            std::thread::sleep(part);
            left -= part;
        }
    }
}

struct Container {
    id: String,
    name: String,
    project: String,
    service: String,
    label: String,
}
fn containers() -> Result<Vec<Container>, String> {
    let format = "{{.ID}}\t{{.Names}}\t{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.docker.compose.service\"}}\t{{.Label \"architura.as\"}}";
    let out = sys::run("docker", &["ps", "--format", format])?;
    Ok(out
        .lines()
        .map(|l| {
            let mut p = l.split('\t').map(String::from);
            let mut next = || p.next().unwrap_or_default();
            Container { id: next(), name: next(), project: next(), service: next(), label: next() }
        })
        .collect())
}

/// Looks for the sources. What is not there yet may come later. The second part says what went wrong.
/// A container with the label `architura.as=<name>` is read without any configuration.
pub fn find(logs: &[Source], docker: &mut bool) -> (Vec<Found>, Vec<String>) {
    let (mut out, mut errors) = (vec![], vec![]);
    let wants = logs.iter().any(|l| matches!(l.place, Place::Docker(_) | Place::Compose(_)));
    if *docker || wants {
        match containers() {
            Err(e) => {
                *docker = false; // not installed or not running: do not ask again and again
                if wants {
                    errors.push(e);
                }
            }
            Ok(all) => {
                for c in all {
                    let hit = logs.iter().find(|l| match &l.place {
                        Place::Docker(n) => *n == c.name || *n == c.id,
                        Place::Compose(p) => !p.is_empty() && *p == c.project,
                        _ => false,
                    });
                    let own = if c.service.is_empty() { &c.name } else { &c.service };
                    let src = if !c.label.is_empty() { c.label.clone() } else { hit.map(|h| h.name.as_ref().unwrap_or(own).clone()).unwrap_or_default() };
                    if !src.is_empty() {
                        out.push(Found { key: c.id.clone(), src, name: c.name, what: What::Docker(c.id) });
                    }
                }
            }
        }
    }
    for l in logs {
        let named = |other: &str| l.name.clone().unwrap_or_else(|| other.into());
        match &l.place {
            Place::File(p) => {
                if p.is_file() {
                    let stem = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let path = p.display().to_string();
                    out.push(Found { key: path.clone(), src: named(stem.strip_suffix(".log").unwrap_or(&stem)), name: path, what: What::File(p.clone()) });
                } else {
                    errors.push(format!("{} is not there yet", p.display()));
                }
            }
            Place::Run(c) => out.push(Found { key: c.clone(), src: named("app"), name: c.clone(), what: What::Run(c.clone()) }),
            Place::Loki(u) | Place::Elastic(u) => {
                let more = l.query.as_ref().or(l.index.as_ref()).map(String::as_str).unwrap_or("");
                let name = crate::http::Url::parse(u).map_or_else(|| u.clone(), |a| a.place());
                out.push(Found { key: format!("{u} {more}"), src: named("logs"), name, what: What::Store(l.clone()) });
            }
            _ => {}
        }
    }
    (out, errors)
}

fn parse(found: &Found, line: &[u8]) -> Option<Line> {
    let line = String::from_utf8_lossy(&line[..line.len().min(MAX_LINE)]);
    let line = line.trim_end_matches(['\n', '\r']);
    if matches!(found.what, What::Docker(_)) { text::docker(line, &found.src) } else { text::plain(line, &found.src) }
}

/// Reads whole lines from `at` on. Gives the place after the last whole one.
fn whole_lines(file: &mut File, at: u64, max: u64, mut each: impl FnMut(&[u8])) -> std::io::Result<u64> {
    file.seek(SeekFrom::Start(at))?;
    let (mut from, mut at, mut line) = (BufReader::new(file.take(max)), at, Vec::new());
    loop {
        line.clear();
        let n = from.read_until(b'\n', &mut line)?;
        // a line without an end is still being written, unless it is absurdly long
        if n == 0 || (!line.ends_with(b"\n") && n < MAX_LINE) {
            return Ok(at);
        }
        at += n as u64;
        each(&line);
    }
}

/// Output of a program that ends by itself, both streams.
fn output(mut command: std::process::Command, found: &Found) -> Result<Vec<Line>, String> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let read = |from: Option<Box<dyn Read + Send>>| {
        let found = found.clone();
        std::thread::spawn(move || from.map_or(vec![], |f| BufReader::new(f).split(b'\n').map_while(Result::ok).filter_map(|l| parse(&found, &l)).collect::<Vec<_>>()))
    };
    let (a, b) = (read(child.stdout.take().map(|s| Box::new(s) as _)), read(child.stderr.take().map(|s| Box::new(s) as _)));
    let mut out = a.join().unwrap_or_default();
    out.extend(b.join().unwrap_or_default());
    let _ = child.wait();
    Ok(out)
}
fn docker_logs(args: &[&str]) -> std::process::Command {
    let mut c = std::process::Command::new("docker");
    c.args(["logs", "-t"]).args(args);
    c
}

/// The lines since a time, and where to go on.
pub fn history(found: &Found, since: f64) -> Result<(Vec<Line>, From), String> {
    let now = time::now();
    let mut lines = match &found.what {
        What::Run(_) => return Ok((vec![], From::Time(0.0))), // it starts now
        What::File(path) => {
            let mut file = File::open(path).map_err(|e| e.to_string())?;
            let size = file.metadata().map_err(|e| e.to_string())?.len();
            let start = size.saturating_sub(MAX_HISTORY);
            let (mut out, mut first) = (vec![], start > 0);
            let end = whole_lines(&mut file, start, u64::MAX, |l| {
                // the first one may have lost its beginning
                if !std::mem::take(&mut first) {
                    out.extend(parse(found, l).filter(|l| l.ts >= since));
                }
            })
            .map_err(|e| e.to_string())?;
            return Ok((out, From::Byte(end)));
        }
        What::Docker(id) => output(docker_logs(&["--since", &time::iso(since), id]), found)?.into_iter().filter(|l| l.ts >= since).collect(),
        What::Store(s) => from_store(s, &found.src, since)?,
    };
    lines.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    let last = lines.last().map_or(now, |l| l.ts);
    Ok((lines, From::Time(last)))
}

/// Some of the last lines, to see what they look like. A command is followed for a few seconds.
pub fn sample(found: &Found, max: usize) -> Result<Vec<Line>, String> {
    let mut out = match &found.what {
        What::File(path) => {
            let mut file = File::open(path).map_err(|e| e.to_string())?;
            let size = file.metadata().map_err(|e| e.to_string())?.len();
            let mut out = vec![];
            whole_lines(&mut file, size.saturating_sub(max as u64 * 1000), u64::MAX, |l| out.extend(parse(found, l))).map_err(|e| e.to_string())?;
            out
        }
        What::Docker(id) => output(docker_logs(&["--tail", &max.to_string(), id]), found)?,
        What::Store(s) => from_store(s, &found.src, time::now() - 3_600_000.0)?,
        What::Run(line) => {
            let mut c = sys::shell(line);
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut c, 0);
            let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
            let (from, copy) = (child.stdout.take(), found.clone());
            let read = std::thread::spawn(move || from.map_or(vec![], |f| BufReader::new(f).split(b'\n').map_while(Result::ok).filter_map(|l| parse(&copy, &l)).collect::<Vec<_>>()));
            for _ in 0..100 {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            sys::end(&mut child, true);
            read.join().unwrap_or_default()
        }
    };
    out.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    Ok(out.split_off(out.len().saturating_sub(max)))
}

/// Lines newer than `since` from Loki or Elasticsearch.
fn from_store(s: &Source, src: &str, since: f64) -> Result<Vec<Line>, String> {
    let get = |url: &str, post: Option<&str>| {
        let mut headers = s.headers.clone();
        if post.is_some() {
            headers.push(("content-type".into(), "application/json".into()));
        }
        let (code, body) = ask(url, &headers, post, Duration::from_secs(10), 64 << 20)?;
        if code != 200 {
            return Err(format!("HTTP {code}"));
        }
        Json::parse(&String::from_utf8_lossy(&body))
    };
    let mut out = vec![];
    match &s.place {
        Place::Loki(url) => {
            let query = encode(s.query.as_deref().unwrap_or(r#"{job=~".+"}"#));
            let start = (since * 1000.0) as u64 + 1;
            let all = get(&format!("{url}/loki/api/v1/query_range?query={query}&start={start}000&limit=5000&direction=forward"), None)?;
            for r in all.get("data").and_then(|d| d.get("result")).map_or(&[][..], Json::arr) {
                loki_stream(r, src, &mut out);
            }
        }
        Place::Elastic(url) => {
            let body = object! {
                "size" => 5000, "sort" => vec![object! { "@timestamp" => "asc" }],
                "query" => object! { "range" => object! { "@timestamp" => object! { "gt" => time::iso(since) } } },
            };
            let all = get(&format!("{url}/{}/_search", encode(s.index.as_deref().unwrap_or("logs-*")).replace("%2A", "*").replace("%2C", ",")), Some(&body.to_string()))?;
            for h in all.get("hits").and_then(|h| h.get("hits")).map_or(&[][..], Json::arr) {
                out.push(shipped(None, None, h.get("_source"), Some(src)));
            }
        }
        _ => {}
    }
    out.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    Ok(out)
}

/// `{ "stream": { labels }, "values": [["<nanoseconds>", "<line>"], ...] }`, as Loki gives and takes it.
pub fn loki_stream(r: &Json, src: &str, out: &mut Vec<Line>) {
    let labels = r.get("stream");
    let name = ["service_name", "app", "container", "job"].iter().find_map(|k| labels?.get(k)).map_or_else(|| src.to_string(), Json::text);
    for v in r.get("values").map_or(&[][..], Json::arr) {
        if let [ns, line, ..] = v.arr() {
            let ts = ns.text().parse::<u64>().ok().map(|n| (n / 1000) as f64 / 1000.0);
            out.push(shipped(ts, line.str(), None, Some(&name)));
        }
    }
}

/// Follows one source in the background. `ended` is called when it is over: a container was replaced, a program ended.
pub fn follow(found: Found, from: From, out: Out, stop: Stop, ended: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        match (&found.what, from) {
            (What::File(path), from) => follow_file(path, &found, from, &out, &stop),
            (What::Store(s), From::Time(since)) => follow_store(s, &found, since, &out, &stop),
            (What::Docker(id), From::Time(since)) => follow_program(docker_logs(&["-f", "--since", &time::iso(since), id]), &found, since, &out, &stop),
            (What::Run(line), _) => follow_program(sys::shell(line), &found, 0.0, &out, &stop),
            _ => {}
        }
        if !stop.over() {
            ended();
        }
    });
}

/// Is there another file in the place of this one now?
#[cfg(unix)]
fn replaced(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!((file.metadata(), std::fs::metadata(path)), (Ok(a), Ok(b)) if (a.dev(), a.ino()) != (b.dev(), b.ino()))
}
/// Windows gives a new file the birthday of the one it replaces. But a log only grows: one that is
/// shorter than ours was, or longer than ours is, is another one.
#[cfg(not(unix))]
fn replaced(file: &File, path: &Path) -> bool {
    let (before, there, after) = (file.metadata(), std::fs::metadata(path), file.metadata());
    matches!((before, there, after), (Ok(a), Ok(b), Ok(c)) if b.len() < a.len() || b.len() > c.len() || a.created().ok() != b.created().ok())
}

fn follow_file(path: &Path, found: &Found, from: From, out: &Out, stop: &Stop) {
    // a file that came later is read from its beginning, but only what is new
    let (mut at, since) = match from {
        From::Byte(at) => (at, 0.0),
        From::Time(since) => (0, since),
    };
    let mut open: Option<File> = None;
    while !stop.over() {
        if let Some(file) = &mut open {
            // written anew in the same place
            if file.metadata().is_ok_and(|m| m.len() < at) {
                at = 0;
            }
            at = whole_lines(file, at, 32 << 20, |l| {
                if let Some(l) = parse(found, l).filter(|l| l.ts >= since) {
                    out(l);
                }
            })
            .unwrap_or(at);
            // renamed, and another file is in its place: the old one was just read to its end
            if replaced(file, path) {
                (open, at) = (None, 0);
                continue;
            }
        } else if let Ok(file) = File::open(path) {
            open = Some(file);
            continue;
        }
        stop.sleep(FILE_EVERY);
    }
}

fn follow_store(s: &Source, found: &Found, since: f64, out: &Out, stop: &Stop) {
    let (mut last, mut failed) = (since, false);
    while !stop.over() {
        match from_store(s, &found.src, last) {
            Ok(lines) => {
                failed = false;
                for l in lines {
                    last = last.max(l.ts);
                    out(l);
                }
            }
            Err(e) => {
                if !std::mem::replace(&mut failed, true) {
                    eprintln!("{}: {e}", found.name);
                }
            }
        }
        stop.sleep(ASK_EVERY);
    }
}

fn follow_program(mut command: std::process::Command, found: &Found, since: f64, out: &Out, stop: &Stop) {
    let mut child = match command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return eprintln!("{}: {e}", found.name),
    };
    let streams: [Option<Box<dyn Read + Send>>; 2] = [child.stdout.take().map(|s| Box::new(s) as _), child.stderr.take().map(|s| Box::new(s) as _)];
    let child = Arc::new(Mutex::new(child));
    lock(&stop.children).push(child.clone());
    if stop.over() {
        stop.stop(); // it was stopped while this one started
    }
    let threads: Vec<_> = streams
        .into_iter()
        .flatten()
        .map(|s| {
            let (found, out) = (found.clone(), out.clone());
            std::thread::spawn(move || {
                for l in BufReader::new(s).split(b'\n').map_while(Result::ok) {
                    if let Some(l) = parse(&found, &l).filter(|l| l.ts > since) {
                        out(l);
                    }
                }
            })
        })
        .collect();
    for t in threads {
        let _ = t.join();
    }
    lock(&stop.children).retain(|c| !Arc::ptr_eq(c, &child));
    sys::end(&mut lock(&child), false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_file_is_followed_through_rotation() {
        let dir = std::env::temp_dir().join(format!("architura-follow-{}", crate::step::random_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("app.log");
        std::fs::write(&path, "one\ntwo\nhal").unwrap();
        let (mut docker, source) = (false, Source::parse(path.to_str().unwrap(), Path::new("")).unwrap());
        let found = find(&[source], &mut docker).0.remove(0);
        assert_eq!(found.src, "app");
        let (old, from) = history(&found, 0.0).unwrap();
        assert_eq!(old.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        let got = Arc::new(Mutex::new(vec![]));
        let (list, stop) = (got.clone(), Stop::default());
        follow(found, from, Arc::new(move |l: Line| lock(&list).push(l.text)), stop.clone(), || {});
        let wait = |n: usize| {
            for _ in 0..100 {
                if lock(&got).len() >= n {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            lock(&got).clone()
        };
        let add = |text: &str| File::options().append(true).create(true).open(&path).unwrap().write_all(text.as_bytes()).unwrap();
        add("f\r\nthree\n");
        assert_eq!(wait(2), ["half", "three"]);
        add("last\n");
        std::fs::rename(&path, dir.join("app.log.1")).unwrap();
        add("new\n");
        assert_eq!(wait(4)[2..], ["last", "new"]);
        std::fs::write(&path, "x\n").unwrap(); // written anew, shorter
        assert_eq!(wait(5)[4..], ["x"]);
        stop.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_is_followed_and_ended() {
        let stop = Stop::default();
        let found = Found { key: "k".into(), src: "p".into(), name: "p".into(), what: What::Run("echo a; echo b >&2; exec sleep 30".into()) };
        let (send, get) = std::sync::mpsc::channel();
        follow(found, From::Time(0.0), Arc::new(move |l: Line| send.send(l.text).unwrap()), stop.clone(), || {});
        let mut all = [get.recv_timeout(Duration::from_secs(5)).unwrap(), get.recv_timeout(Duration::from_secs(5)).unwrap()];
        all.sort();
        assert_eq!(all, ["a", "b"]);
        stop.stop();
        assert!(get.recv_timeout(Duration::from_secs(5)).is_err()); // and it does not hang
    }
}
