//! One raw log line -> its time, its text and, if it is one, its JSON.

use crate::json::Json;
use crate::regex::re;
use crate::time;

/// One line of a log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    /// When it was written, in milliseconds since 1970.
    pub ts: f64,
    /// The name of the source: `as` in the config.
    pub src: String,
    /// The line. Keys, tokens and e-mail addresses are masked.
    pub text: String,
    /// The object, if the line is one.
    pub json: Option<Json>,
}

const MAX_TEXT: usize = 16_000;

/// The first `n` characters.
pub fn cut(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// Keys, tokens and e-mail addresses never reach the browser.
pub fn mask(text: &str) -> String {
    let mut out = text.to_string();
    let any = |out: &str, words: &[&str]| words.iter().any(|w| out.contains(w));
    if any(&out, &["_live_", "_test_", "_sites_", "_prod_"]) {
        out = re!(r"\b([a-z]{2,6}_(?:live|test|sites|prod))_[A-Za-z0-9_-]+").replace(&out, |m| format!("{}_…", m.at(1)));
    }
    if any(&out, &["sk", "pk", "ghp", "xox"]) {
        out = re!(r"\b(sk|pk|ghp|xox[a-z])[-_][A-Za-z0-9_-]{12,}").replace(&out, |m| format!("{}-…", m.at(1)));
    }
    if out.contains("eyJ") {
        out = re!(r"eyJ[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)*").replace(&out, |_| "<token>".into());
    }
    if any(&out, &["?", "&"]) {
        out = re!(r#"(?i)([?&](?:token|key|signature|X-Amz-[A-Za-z]+)=)[^&\s"]+"#).replace(&out, |m| format!("{}…", m.at(1)));
    }
    out = re!(r"(?i)(Bearer|Credential=)\s*\S+").replace(&out, |m| format!("{} …", m.at(1)));
    if out.contains('@') {
        out = re!(r"[\w.+-]+@[\w-]+\.[\w.]+").replace(&out, |_| "<email>".into());
    }
    out
}

fn object(text: &str) -> Option<Json> {
    if text.starts_with('{') { Json::parse(text).ok() } else { None }
}

/// "2026-12-22 10:00:00,123 - " of a Python logger, taken away.
fn without_time(line: &str) -> &str {
    re!(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d+\s*-?\s*").find(line).map_or(line, |m| &line[m.end()..])
}

fn epoch(n: f64) -> f64 {
    if n > 1e17 {
        n / 1e6
    } else if n > 1e14 {
        n / 1e3
    } else if n > 1e11 {
        n
    } else {
        n * 1000.0
    }
}
fn moment(v: &Json) -> Option<f64> {
    match v {
        Json::Num(n) => Some(epoch(*n)),
        Json::Str(s) => time::parse(s).or_else(|| s.parse().ok().map(epoch)),
        _ => None,
    }
}

/// The time written in a line: ISO, "2026-12-22 10:00:00,123" or a web server's.
fn time_in(line: &str) -> Option<f64> {
    let head = cut(line, 80);
    let digit = |i: usize| head.as_bytes()[i].is_ascii_digit();
    let starts = (0..head.len()).filter(|i| digit(*i) && (*i == 0 || !digit(i - 1)));
    starts.filter_map(|i| time::read(&head[i..])).next().map(|(ms, _)| ms).or_else(|| re!(r"\[(\d\d/\w{3}/\d{4}:\d\d:\d\d:\d\d [+-]\d{4})\]").find(line).and_then(|m| time::web(m.at(1))))
}

/// A line of a file or of a program. Without a time of its own it happened now.
pub fn plain(line: &str, src: &str) -> Option<Line> {
    if line.trim().is_empty() {
        return None;
    }
    let json = object(line);
    let own = match &json {
        Some(j) => ["ts", "time", "timestamp", "@timestamp"].iter().find_map(|k| j.get(k)).and_then(moment),
        None => time_in(line),
    };
    let ts = own.filter(|t| *t > 1e12).unwrap_or_else(time::now);
    Some(Line { ts, src: src.into(), text: mask(cut(without_time(line), MAX_TEXT)), json })
}

/// A line of `docker logs -t`, which begins with the time.
pub fn docker(line: &str, src: &str) -> Option<Line> {
    let (stamp, rest) = line.split_once(' ').unwrap_or((line, ""));
    let ts = time::parse(stamp).filter(|_| stamp.ends_with('Z'))?;
    let text = without_time(rest);
    Some(Line { ts, src: src.into(), text: mask(cut(text, MAX_TEXT)), json: object(text) })
}

/// A record sent by a log tool: the line and its labels, in whatever fields the tool uses.
pub fn shipped(ts: Option<f64>, line: Option<&str>, fields: Option<&Json>, src: Option<&str>) -> Line {
    let empty = Json::Obj(vec![]);
    let f = fields.unwrap_or(&empty);
    const TEXT: [&str; 7] = ["message", "log", "msg", "line", "body", "MESSAGE", "text"];
    let text = match (line, TEXT.iter().find_map(|k| f.get(k))) {
        (Some(l), _) => l.to_string(),
        (None, Some(v)) => v.text(),
        (None, None) => f.to_string(),
    };
    let text = text.trim_end();
    let known = ["architura", "method", "status", "path", "url", "duration", "duration_ms", "trace_id", "request_id", "http"];
    let json = object(text).or_else(|| known.iter().any(|k| f.get(k).is_some()).then(|| f.clone()));
    let at = ts.or_else(|| ["@timestamp", "timestamp", "time", "ts", "date"].iter().find_map(|k| f.get(k)).and_then(moment));
    let name = |v: Option<&Json>| v.and_then(|v| if let Json::Obj(_) = v { v.get("name") } else { Some(v) }).map(Json::text);
    let k = f.get("kubernetes").unwrap_or(&empty);
    let from = name(f.get("service.name"))
        .or_else(|| name(f.get("service")))
        .or_else(|| name(f.get("container_name")))
        .or_else(|| name(k.get("labels").and_then(|l| l.get("app"))))
        .or_else(|| name(k.get("container_name")))
        .or_else(|| name(k.get("container")))
        .or_else(|| name(f.get("container")))
        .or_else(|| name(f.get("app")))
        .or_else(|| name(f.get("_SYSTEMD_UNIT")))
        .or_else(|| src.map(String::from))
        .unwrap_or_else(|| "app".into());
    Line { ts: at.unwrap_or_else(time::now), src: from.trim_start_matches('/').into(), text: mask(cut(without_time(text), MAX_TEXT)), json }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_masked() {
        let out = mask("wk_live_abcDEF123 sk-abcdefghijklmnop eyJhbGciOi.eyJzdWIi.sig a.person@example.com ?token=xyz Bearer abc.def");
        for secret in ["abcDEF123", "abcdefghijkl", "hbGciOi", "a.person", "xyz", "abc.def"] {
            assert!(!out.contains(secret), "{out}");
        }
        assert_eq!(mask("GET /skis 200"), "GET /skis 200");
    }

    #[test]
    fn times_and_names() {
        let ten = time::parse("2026-12-22T10:00:00Z").unwrap();
        for line in ["  2026-12-22T10:00:00.500Z x", "1.1.1.1 - - [22/Dec/2026:12:00:00 +0200] \"GET / HTTP/1.1\" 200", "a-2026-12-22_1 2026-12-22T10:00:00Z é"] {
            assert_eq!((plain(line, "a").unwrap().ts / 1000.0).floor() * 1000.0, ten, "{line}");
        }
        assert!((plain("   indented, no time", "a").unwrap().ts - time::now()).abs() < 1000.0);
        assert_eq!(plain(r#"{"time":"2026-12-22T10:00:00Z","msg":"x"}"#, "a").unwrap().ts, ten);
        assert_eq!(plain(&format!(r#"{{"ts":{}}}"#, ten / 1000.0), "a").unwrap().ts, ten);
        assert_eq!(plain("2026-12-22 10:00:00,123 - INFO hi", "a").unwrap().text, "INFO hi");
        assert_eq!(docker("2026-12-22T10:00:00.000000000Z {\"a\":1}", "a").unwrap(), Line { ts: ten, src: "a".into(), text: "{\"a\":1}".into(), json: Some(Json::parse("{\"a\":1}").unwrap()) });
        assert!(docker("no time here", "a").is_none() && plain("  ", "a").is_none());
        let f = Json::parse(r#"{"log":"hi","container_name":"/api","date":1.7e9}"#).unwrap();
        let l = shipped(None, None, Some(&f), None);
        assert_eq!((l.src.as_str(), l.text.as_str(), l.ts), ("api", "hi", 1.7e12));
    }
}
