//! One log line -> what it says happened, for the formats most systems write: JSON (any field names
//! in common use), key=value, web server access lines, HTTP client lines, SQL with a time.

use crate::http::Url;
use crate::json::Json;
use crate::regex::{Regex, re};
use crate::text::{Line, cut};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// this service answered a request
    Served,
    /// this service called another block
    Called,
    /// this service is set up to use a block
    Link,
    Socket,
    Job,
}

/// What a line says.
#[derive(Clone, Debug)]
pub struct Fact {
    pub kind: Kind,
    pub service: String,
    pub to: Option<String>,
    pub name: String,
    /// kind of work of the block that was called
    pub work: Option<String>,
    pub method: Option<String>,
    pub path: Option<String>,
    pub ms: Option<f64>,
    pub status: Option<u16>,
    pub error: Option<String>,
    pub trace: Option<String>,
}

/// A rule of the config: what one kind of line means. Named groups of the pattern fill in what is not fixed.
#[derive(Clone, Debug)]
pub struct Rule {
    pub pattern: Regex,
    /// only for the lines of this source
    pub from: Option<String>,
    pub skip: bool,
    /// fixed values: block, to, name, kind, method, path, type, status, error, trace
    pub fixed: Vec<(String, String)>,
}

const TRACE: &[&str] = &["trace_id", "traceid", "trace.id", "request_id", "requestid", "req_id", "reqid", "correlation_id", "correlationid", "x_request_id", "x-request-id", "req.id"];
const SERVICE: &[&str] = &["service.name", "service", "service_name", "app", "application"];
const METHOD: &[&str] = &["method", "http.method", "http.request.method", "request_method", "req.method", "request.method", "verb"];
const PATH: &[&str] = &["path", "url.path", "uri", "request_uri", "http.target", "http.route", "route", "url", "http.url", "req.url", "request.url", "request.path", "request.uri"];
const STATUS: &[&str] = &["status", "status_code", "statuscode", "http.status_code", "http.response.status_code", "res.statuscode", "response.status", "response.status_code", "response_code", "code"];
const TO: &[&str] = &["upstream", "peer", "peer.service", "target", "upstream_addr", "destination", "server.address", "remote_service"];
const SQL: &[&str] = &["sql", "query", "statement", "db.statement", "db.query.text"];
const ERROR: &[&str] = &["error.code", "err.code", "error", "err", "error.message", "err.message", "exception", "reason"];
const LEVEL: &[&str] = &["level", "severity", "lvl", "log.level"];
const MESSAGE: &[&str] = &["message", "msg", "event", "log"];
const MS: &[&str] = &[
    "duration_ms",
    "durationms",
    "elapsed_ms",
    "elapsedms",
    "latency_ms",
    "latencyms",
    "response_time_ms",
    "responsetime",
    "took_ms",
    "ms",
    "duration",
    "elapsed",
    "latency",
    "took",
    "response_time",
    "time_taken",
];
const SECONDS: &[&str] = &["request_time", "upstream_response_time", "duration_s", "duration_seconds", "elapsed_seconds", "latency_seconds"];
const VERBS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// The fields of a line, names in small letters, `a.b` for what lies inside.
struct Fields(Vec<(String, Json)>);
impl Fields {
    fn of(line: &Line) -> Fields {
        fn flat(o: &Json, prefix: &str, depth: usize, out: &mut Vec<(String, Json)>) {
            for (k, v) in o.obj() {
                let key = format!("{prefix}{}", k.to_lowercase());
                match v {
                    Json::Obj(_) if depth < 2 => flat(v, &format!("{key}."), depth + 1, out),
                    Json::Obj(_) | Json::Null => {}
                    _ if out.iter().any(|(o, _)| *o == key) => {}
                    _ => out.push((key, v.clone())),
                }
            }
        }
        let mut out = Vec::new();
        match &line.json {
            Some(j) => flat(j, "", 0, &mut out),
            None if line.text.contains('=') => {
                for m in re!(r#"(?:^|\s)([\w.-]+)=("(?:[^"\\]|\\.)*"|\S+)"#).find_all(&line.text) {
                    let (key, v) = (m.at(1).to_lowercase(), m.at(2));
                    if !out.iter().any(|(o, _)| *o == key) {
                        let v = v.strip_prefix('"').unwrap_or(v);
                        out.push((key, Json::from(v.strip_suffix('"').unwrap_or(v))));
                    }
                }
            }
            None => {}
        }
        Fields(out)
    }
    fn get(&self, names: &[&str]) -> Option<&Json> {
        names.iter().find_map(|n| self.0.iter().find(|(k, _)| k == n)).map(|(_, v)| v).filter(|v| v.str() != Some(""))
    }
    fn text(&self, names: &[&str]) -> Option<String> {
        names.iter().find_map(|n| self.get(&[n])).map(Json::text)
    }
}

/// A duration with or without a unit, in milliseconds.
pub fn millis(text: &str, seconds: bool) -> Option<f64> {
    let text = text.trim();
    let n = text.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
    let value: f64 = text[..n].parse().ok()?;
    let unit = match text[n..].trim_start() {
        "" if seconds => 1000.0,
        "" | "ms" => 1.0,
        "ns" => 1e-6,
        "us" | "µs" | "μs" => 1e-3,
        "s" | "sec" | "seconds" => 1000.0,
        "m" => 60_000.0,
        _ => return None,
    };
    Some(value * unit)
}
fn duration(v: &Json, seconds: bool) -> Option<f64> {
    match v {
        Json::Num(n) => Some(if seconds { n * 1000.0 } else { *n }),
        Json::Str(s) => millis(s, seconds),
        _ => None,
    }
    .filter(|n| *n >= 0.0)
}

/// Is this part of a path an id?
fn is_id(p: &str) -> bool {
    let all = |f: fn(&u8) -> bool| p.bytes().all(|b| f(&b));
    let digit = p.bytes().any(|b| b.is_ascii_digit());
    if p.is_empty() {
        return false;
    }
    if all(u8::is_ascii_digit) || p.contains('…') || p.contains("...") {
        return true;
    }
    let wordy = p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if p.len() >= 16 && wordy && (digit || p.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')) {
        return true;
    }
    // cus_9s6XKzkNRiz8i3 and the like
    p.split_once('_').is_some_and(|(a, b)| {
        (1..=4).contains(&a.len()) && a.bytes().all(|c| c.is_ascii_alphabetic()) && b.len() >= 8 && b.bytes().any(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}
fn bare(path: &str) -> &str {
    path.split(['?', '#']).next().unwrap_or("")
}
/// A path without its ids, so that the same call has the same name every time.
pub fn shape(path: &str) -> String {
    let out: Vec<_> = bare(path).split('/').map(|p| if is_id(p) { ":id" } else { p }).collect();
    let out = cut(&out.join("/"), 100).to_string();
    if out.is_empty() { "/".into() } else { out }
}

/// Health checks and the files of a page.
pub fn quiet(path: &str) -> bool {
    re!(r"(?i)/(health|healthz|livez|readyz|ready|live|ping|metrics|favicon\.ico)/?$|/_next/|\.(js|css|png|svg|ico|woff2?|map)$").is_match(bare(path))
}
/// A line about a health check or a file of the page: understood, and left out on purpose.
pub fn monitored(text: &str) -> bool {
    re!(r"\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b").is_match(text) && text.split(|c: char| c.is_whitespace() || c == '"' || c == '\'').any(|w| w.contains('/') && quiet(w))
}

/// Host of an address -> block. Containers call each other by name; the port only matters on one machine.
fn host(url: &str) -> Option<String> {
    let u = Url::parse(url)?;
    let own = matches!(u.host.as_str(), "localhost" | "127.0.0.1" | "host.docker.internal" | "[::1]");
    Some(if own { format!("localhost:{}", if u.secure && u.port == 443 { 80 } else { u.port }) } else { u.host })
}
fn after_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r.find('/').map_or("", |i| &r[i..]));
    if rest.is_empty() { "/".into() } else { rest.into() }
}
fn verdict(v: &str) -> Option<u16> {
    v.trim().parse::<f64>().ok().filter(|c| (100.0..600.0).contains(c)).map(|c| c as u16)
}
fn failed(text: &str) -> bool {
    re!(r"(?i)\b(fail(?:ed|ure)?|refused|unreachable|timed? ?out|reset|ECONN\w+|ENOTFOUND|ETIMEDOUT|\w*(?:Error|Timeout|Exception))\b").is_match(text)
}

fn by_rule(line: &Line, rules: &[Rule]) -> Option<Option<Fact>> {
    for r in rules {
        if r.from.as_ref().is_some_and(|f| *f != line.src) {
            continue;
        }
        let Some(m) = r.pattern.find(&line.text) else { continue };
        if r.skip {
            return Some(None);
        }
        let f = |name: &str| r.fixed.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).or_else(|| m.name(name)).map(String::from);
        let (to, path, method) = (f("to"), f("path"), f("method"));
        let kind = match f("type").as_deref() {
            _ if to.is_some() => Kind::Called,
            Some("called") => Kind::Called,
            Some("job") => Kind::Job,
            Some("link") => Kind::Link,
            _ => Kind::Served,
        };
        let name = f("name").unwrap_or_else(|| method.as_ref().map_or_else(|| cut(&line.text, 60).to_string(), |v| format!("{v} {}", shape(path.as_deref().unwrap_or("/")))));
        return Some(Some(Fact {
            kind,
            service: f("block").unwrap_or_else(|| line.src.clone()),
            to,
            name,
            work: f("kind"),
            ms: f("ms").and_then(|v| millis(&v, false)).or_else(|| f("seconds").and_then(|v| millis(&v, true))),
            status: f("status").and_then(|v| verdict(&v)),
            error: f("error"),
            trace: f("trace"),
            method: path.as_ref().map(|_| method.unwrap_or_else(|| "GET".into())),
            path,
        }));
    }
    None
}

/// What a line says, or `None` when it says nothing about a request.
pub fn understand(line: &Line, rules: &[Rule]) -> Option<Fact> {
    if let Some(ruled) = by_rule(line, rules) {
        return ruled;
    }
    let f = Fields::of(line);
    let is_json = line.json.is_some();
    let text = if is_json { f.text(MESSAGE).unwrap_or_default() } else { line.text.clone() };
    let mut out = Fact {
        kind: Kind::Served,
        service: if is_json { f.text(SERVICE).unwrap_or_else(|| line.src.clone()) } else { line.src.clone() },
        to: None,
        name: String::new(),
        work: None,
        method: None,
        path: None,
        ms: None,
        status: None,
        error: None,
        trace: f.text(TRACE),
    };
    let status = f.text(STATUS).and_then(|s| verdict(&s));
    let known = |names: &[&str], seconds| names.iter().find_map(|n| f.get(&[n]).and_then(|v| duration(v, seconds)));
    out.ms = known(SECONDS, true)
        .or_else(|| known(MS, false))
        .or_else(|| re!(r"(?i)(?:\bin|took|duration[:=]?|elapsed[:=]?|\()\s*([\d.]+\s?(?:ms|µs|us|s))\b").find(&text).and_then(|m| millis(m.at(1), false)));

    // a call to another address: "HTTP Request: POST http://search:8000/find "HTTP/1.1 200 OK""
    if text.contains("://")
        && let Some(m) = re!(r#"\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b[\s:]+"?(https?://[^\s"']+)"?(.*)$"#).find(&text)
    {
        let (to, path, rest) = (host(m.at(2))?, after_host(m.at(2)), m.at(3));
        if quiet(&path) {
            return None;
        }
        let code = re!(r#"(?:HTTP/[\d.]+["\s]+|\b(?:status|returned|->|=>)\D{0,4}|\s)(\d{3})\b"#).find(rest).map_or(status, |c| verdict(c.at(1)));
        // it never got an answer: the other side is down, or too slow
        if code.is_none() && failed(rest) {
            let why = rest.trim_start_matches(|c: char| c.is_whitespace() || ":,-".contains(c));
            out.error = Some(cut(why.strip_prefix("failed: ").unwrap_or(why), 80).into());
        }
        return Some(Fact {
            kind: Kind::Called,
            to: Some(to),
            work: Some("http".into()),
            name: format!("{} {}", m.at(1), shape(&path)),
            method: Some(m.at(1).into()),
            path: Some(path),
            status: code,
            ..out
        });
    }
    // SQL written by the application, with a time
    if out.ms.is_some() {
        let sql = f.text(SQL).or_else(|| re!(r#"(?is)\b((?:SELECT\s.+?\sFROM|INSERT\s+INTO|UPDATE|DELETE\s+FROM)\s+["`\w.]+)"#).find(&text).map(|m| m.at(1).into()));
        if let Some(sql) = sql
            && let Some(verb) = re!(r"(?i)\b(SELECT|INSERT|UPDATE|DELETE)\b").find(&sql)
            && let Some(table) = re!(r#"(?i)\b(?:FROM|INTO|UPDATE)\s+["`]?([\w.]+)"#).find(&sql)
        {
            let to = f.text(&["db.system"]).unwrap_or_else(|| "database".into());
            return Some(Fact { kind: Kind::Called, to: Some(to), work: Some("db".into()), name: format!("{} {}", verb.at(1).to_uppercase(), table.at(1)), ..out });
        }
    }
    // a request this service answered
    if let (Some(method), Some(raw)) = (f.text(METHOD), f.text(PATH)) {
        let verb = method.to_uppercase();
        if VERBS.contains(&verb.as_str()) {
            let full = re!("^https?:").is_match(&raw);
            let path = if full { after_host(&raw) } else { raw.clone() };
            if quiet(&path) {
                return None;
            }
            let named = Fact { name: format!("{verb} {}", shape(&path)), method: Some(verb), path: Some(path), status, ..out.clone() };
            let error = f.text(ERROR);
            let level = f.text(LEVEL).unwrap_or_default().to_lowercase();
            if status.is_none() && full && (error.is_some() || ["error", "fatal", "critical", "50", "60"].contains(&level.as_str()) || failed(&text)) {
                let error = Some(cut(error.as_deref().unwrap_or(&text), 80).to_string());
                return Some(Fact { kind: Kind::Called, to: Some(host(&raw).unwrap_or_else(|| "unknown".into())), work: Some("http".into()), error, ..named });
            }
            let way = format!("{text} {} {}", f.text(&["kind"]).unwrap_or_default(), f.text(&["direction"]).unwrap_or_default());
            let outside = if full && re!("(?i)client|outgoing|upstream|request to|call").is_match(&way) { host(&raw) } else { None };
            if let Some(to) = outside.or_else(|| f.text(TO).map(|t| host(&format!("http://{t}")).unwrap_or(t))) {
                return Some(Fact { kind: Kind::Called, to: Some(to), work: Some("http".into()), ..named });
            }
            if status.is_some() || out.ms.is_some() {
                return Some(named);
            }
        }
    }
    if let Some(m) = re!(r#""?\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS) (/[^\s"]*)(?: HTTP/[\d.]+)?"?(.*)$"#).find(&text) {
        let (path, rest) = (m.at(2), m.at(3));
        let code = re!(r"^\D{0,12}(\d{3})\b").find(rest).map_or(status, |c| verdict(c.at(1)));
        if code.is_some() && !quiet(path) {
            // nginx "$request_time" and similar: a bare number of seconds at the end
            let tail = || re!(r"\s(\d+\.\d{3})$").find(&text).filter(|_| re!(r#"HTTP/[\d.]+""#).is_match(&text)).and_then(|s| millis(s.at(1), true));
            let ms = out.ms.or_else(|| re!(r"\s([\d.]+ ?(?:ms|µs))\b").find(rest).and_then(|t| millis(t.at(1), false))).or_else(tail);
            return Some(Fact { method: Some(m.at(1).into()), path: Some(path.into()), name: format!("{} {}", m.at(1), shape(path)), ms, status: code, ..out });
        }
        re!(r#""GET /\S* HTTP/[\d.]+" 101\b"#).find(&text)?;
    }
    if let Some(m) = re!(r#""WebSocket (/[^\s"]*)"? \[accepted\]|"GET (/\S*) HTTP/[\d.]+" 101\b"#).find(&text) {
        let path = m.get(1).or(m.get(2)).unwrap_or("/");
        return Some(Fact { kind: Kind::Socket, name: format!("WebSocket {}", shape(path)), ms: None, ..out });
    }
    // background jobs: "Task app.send[id] succeeded in 0.12s"
    if let Some(m) = re!(r"(?i)\b(?:Task|Job)\s+([\w.:-]+)(?:\[[^\]]*\])?\s+(succeeded|completed|finished|done|failed|raised)\b").find(&text) {
        let bad = ["failed", "raised"].contains(&m.at(2).to_lowercase().as_str());
        let name = m.at(1).rsplit('.').next().unwrap_or("").replace('_', " ");
        return Some(Fact { kind: Kind::Job, name, ms: Some(out.ms.unwrap_or(0.0)), error: bad.then(|| "failed".into()), ..out });
    }
    // "redis HGETALL" with a time
    let message = f.text(MESSAGE).unwrap_or_else(|| text.clone());
    if out.ms.is_some()
        && let Some(m) = re!(r"(?i)^(redis|memcached|postgres(?:ql)?|mysql|mongo(?:db)?|kafka|rabbitmq|elasticsearch|opensearch|s3)\b[\s:.]+([a-z]\w*)").find(&message)
    {
        let to = m.at(1).to_lowercase();
        let work = if ["redis", "memcached"].contains(&to.as_str()) {
            "cache"
        } else if ["kafka", "rabbitmq"].contains(&to.as_str()) {
            "queue"
        } else {
            "db"
        };
        return Some(Fact { kind: Kind::Called, name: format!("{} {}", m.at(1), m.at(2)), to: Some(to), work: Some(work.into()), ..out });
    }
    if text.contains("://")
        && let Some(m) = re!(r"(?i)\b(postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|rediss?|amqps?|kafka|nats|memcached|clickhouse)(?:\+\w+)?://(?:[^@\s/]*@)?([\w.-]+)?").find(&text)
    {
        let scheme = m.at(1).to_lowercase();
        let own = |h: &&str| !["localhost", "127", "host.docker"].iter().any(|p| h.starts_with(p));
        let to = m.get(2).filter(own).map_or_else(|| scheme.split('+').next().unwrap_or("").to_string(), String::from);
        let work = if scheme.starts_with("redis") || scheme == "memcached" {
            "cache"
        } else if ["amqp", "amqps", "kafka", "nats"].contains(&scheme.as_str()) {
            "queue"
        } else {
            "db"
        };
        return Some(Fact { kind: Kind::Link, to: Some(to), work: Some(work.into()), ..out });
    }
    // any other line that names a request and a time is a step of that request
    if out.trace.is_some() && out.ms.is_some() && !text.is_empty() {
        let name = cut(&re!(r"\d+").replace(&text, |_| "#".into()), 60).to_string();
        return Some(Fact { name, ..out });
    }
    None
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn line(text: &str, src: &str, ts: f64) -> Line {
        Line { ts, src: src.into(), text: text.into(), json: if text.starts_with('{') { Json::parse(text).ok() } else { None } }
    }
    pub fn rule(pattern: &str, fixed: &[(&str, &str)]) -> Rule {
        Rule { pattern: Regex::new(pattern).unwrap(), from: None, skip: false, fixed: fixed.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }
    fn facts(text: &str, rules: &[Rule]) -> Option<String> {
        let f = understand(&line(text, "api", 1e12), rules)?;
        let show = |v: Option<String>| v.unwrap_or_else(|| "-".into());
        Some(format!("{:?} {} {} [{}] {} {}", f.kind, f.service, show(f.to), f.name, show(f.ms.map(|m| m.to_string())), show(f.status.map(|s| s.to_string()))))
    }

    #[test]
    fn common_formats_without_rules() {
        for (text, want) in [
            (r#"1.2.3.4 - - [22/Dec/2026] "GET /shop/42 HTTP/1.1" 200 512 "-" "curl" 0.045"#, "Served api - [GET /shop/:id] 45 200"),
            (r#"INFO:  172.18.0.2:5000 - "POST /pay HTTP/1.1" 503 Service Unavailable"#, "Served api - [POST /pay] - 503"),
            ("GET /p 200 15ms", "Served api - [GET /p] 15 200"),
            ("level=info method=GET path=/cart status=200 duration=1.2s", "Served api - [GET /cart] 1200 200"),
            (r#"{"service":"web","req":{"method":"GET","url":"/v?x=1"},"res":{"statusCode":200},"responseTime":12}"#, "Served web - [GET /v] 12 200"),
            (r#"INFO httpx HTTP Request: POST http://search:8000/find "HTTP/1.1 200 OK""#, "Called api search [POST /find] - 200"),
            ("SELECT id FROM orders WHERE id = 1 (12.5ms)", "Called api database [SELECT orders] 12.5 -"),
            ("Connecting to redis://:secret@cache-1:6379/0", "Link api cache-1 [] - -"),
            (r#"x "GET /ws HTTP/1.1" 101 0"#, "Served api - [GET /ws] - 101"),
            (r#"INFO: ('1.1.1.1', 1) - "WebSocket /ws/42" [accepted]"#, "Socket api - [WebSocket /ws/:id] - -"),
            ("Task app.send_mail[1-2] succeeded in 0.12s: None", "Job api - [send mail] 120 -"),
            (r#"{"msg":"redis HGETALL","ms":3}"#, "Called api redis [redis HGETALL] 3 -"),
            (r#"{"msg":"rendered 12 rows","trace_id":"a","ms":3}"#, "Served api - [rendered # rows] 3 -"),
        ] {
            assert_eq!(facts(text, &[]).as_deref(), Some(want), "{text}");
        }
        for text in ["Server started", r#"x "GET /healthz HTTP/1.1" 200 OK"#, "", "{}", "GET /app.js 200 1ms"] {
            assert_eq!(facts(text, &[]), None, "{text}");
        }
        assert!(monitored(r#"x "GET /healthz?x HTTP/1.1" 200 OK"#) && !monitored("GET /p 200"));
    }

    #[test]
    fn one_rule_covers_a_format_of_your_own() {
        let rules = [Rule { skip: true, ..rule("^noise", &[]) }, rule(r"^PAY (?<name>\w+) took (?<ms>\d+) result=(?<status>\d+)", &[("block", "payments")])];
        assert_eq!(facts("PAY visa took 120 result=200", &rules).as_deref(), Some("Served payments - [visa] 120 200"));
        assert_eq!(facts("noise GET /p 200 15ms", &rules), None);
    }

    #[test]
    fn names_carry_no_ids() {
        for (path, want) in [
            ("/a/123/tools/get_order_status?x=1", "/a/:id/tools/get_order_status"),
            ("/c/cus_9s6XKzkNRiz8i3", "/c/:id"),
            ("/d/3f2504e0-4f89-11d3-9a0c-0305e82c3301", "/d/:id"),
            ("/products/low-tide", "/products/low-tide"),
            ("?q", "/"),
            ("/é/1", "/é/:id"),
        ] {
            assert_eq!(shape(path), want);
        }
    }
}
