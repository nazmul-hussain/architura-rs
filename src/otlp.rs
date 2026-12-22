//! OpenTelemetry traces and logs (OTLP over HTTP, protobuf or JSON) and Zipkin spans -> steps and lines.
//! Only the few protobuf messages that an export uses are read.

use crate::json::Json;
use crate::regex::re;
use crate::step::Step;
use crate::text::{Line, shipped};

type Attributes = Vec<(String, Json)>;

enum Value<'a> {
    Int(u64),
    Fixed([u8; 8]),
    Bytes(&'a [u8]),
}
impl<'a> Value<'a> {
    fn bytes(&self) -> &'a [u8] {
        if let Value::Bytes(b) = self { b } else { &[] }
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
    fn hex(&self) -> String {
        crate::secret::hex(self.bytes())
    }
    fn millis(&self) -> f64 {
        if let Value::Fixed(b) = self { millis(u64::from_le_bytes(*b)) } else { 0.0 }
    }
    fn int(&self) -> u64 {
        if let Value::Int(n) = self { *n } else { 0 }
    }
}
fn millis(nanos: u64) -> f64 {
    (nanos / 1000) as f64 / 1000.0
}

/// The fields of a message: (number, value).
fn fields(data: &[u8]) -> Result<Vec<(u64, Value<'_>)>, String> {
    let bad = || "bad protobuf".to_string();
    let mut at = 0;
    let mut out = Vec::new();
    let varint = |at: &mut usize| {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let b = *data.get(*at).ok_or_else(bad)?;
            *at += 1;
            v |= u64::from(b & 127).checked_shl(shift).unwrap_or(0);
            if b < 128 {
                return Ok(v);
            }
        }
        Err(bad())
    };
    while at < data.len() {
        let tag = varint(&mut at)?;
        let value = match tag & 7 {
            0 => Value::Int(varint(&mut at)?),
            1 => {
                let b = data.get(at..at + 8).ok_or_else(bad)?;
                at += 8;
                Value::Fixed(b.try_into().map_err(|_| bad())?)
            }
            2 => {
                let n = usize::try_from(varint(&mut at)?).map_err(|_| bad())?;
                let end = at.checked_add(n).ok_or_else(bad)?;
                let b = data.get(at..end).ok_or_else(bad)?;
                at = end;
                Value::Bytes(b)
            }
            5 => {
                at += 4;
                continue;
            }
            _ => return Err(bad()),
        };
        out.push((tag >> 3, value));
    }
    Ok(out)
}
/// The parts of a message that have this number.
fn parts(data: &[u8], number: u64) -> Result<Vec<&[u8]>, String> {
    Ok(fields(data)?.into_iter().filter(|(n, _)| *n == number).map(|(_, v)| v.bytes()).collect())
}
fn key_value(data: &[u8]) -> Result<(String, Json), String> {
    let (mut key, mut value) = (String::new(), Json::Null);
    for (n, v) in fields(data)? {
        match n {
            1 => key = v.text(),
            2 => {
                for (m, x) in fields(v.bytes())? {
                    value = match (m, &x) {
                        (1, _) => Json::Str(x.text()),
                        (2, _) => Json::Bool(x.int() != 0),
                        (3, _) => Json::Num(x.int() as i64 as f64),
                        (4, Value::Fixed(b)) => Json::Num(f64::from_le_bytes(*b)),
                        _ => value,
                    };
                }
            }
            _ => {}
        }
    }
    Ok((key, value))
}

#[derive(Default)]
struct Span {
    trace: String,
    id: String,
    parent: String,
    name: String,
    kind: u64,
    t0: f64,
    t1: f64,
    code: u64,
    message: String,
    attributes: Attributes,
    resource: Attributes,
}

fn proto_spans(body: &[u8]) -> Result<Vec<Span>, String> {
    let mut out = Vec::new();
    for group in parts(body, 1)? {
        let mut resource = Vec::new();
        for r in parts(group, 1)? {
            for a in parts(r, 1)? {
                resource.push(key_value(a)?);
            }
        }
        for scope in parts(group, 2)? {
            for raw in parts(scope, 2)? {
                let mut s = Span { resource: resource.clone(), ..Span::default() };
                for (n, v) in fields(raw)? {
                    match n {
                        1 => s.trace = v.hex(),
                        2 => s.id = v.hex(),
                        4 => s.parent = v.hex(),
                        5 => s.name = v.text(),
                        6 => s.kind = v.int(),
                        7 => s.t0 = v.millis(),
                        8 => s.t1 = v.millis(),
                        9 => s.attributes.push(key_value(v.bytes())?),
                        15 => {
                            for (m, x) in fields(v.bytes())? {
                                match m {
                                    2 => s.message = x.text(),
                                    3 => s.code = x.int(),
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                out.push(s);
            }
        }
    }
    Ok(out)
}

fn read(body: &[u8]) -> Result<Json, String> {
    Json::parse(std::str::from_utf8(body).map_err(|_| "not UTF-8")?)
}
fn list<'a>(v: &'a Json, key: &str) -> &'a [Json] {
    v.get(key).map_or(&[], Json::arr)
}
fn text(v: &Json, key: &str) -> String {
    v.get(key).map(Json::text).unwrap_or_default()
}
/// Nanoseconds as a number or, as the standard says, as a text.
fn nanos(v: &Json, key: &str) -> f64 {
    match v.get(key) {
        Some(Json::Num(n)) => n / 1e6,
        Some(Json::Str(s)) => s.parse().map_or(0.0, millis),
        _ => 0.0,
    }
}
fn plain(v: Option<&Json>) -> Attributes {
    let one = |a: &Json| {
        let v = a.get("value")?;
        let value = v.get("stringValue").or(v.get("boolValue")).or(v.get("doubleValue")).cloned().or_else(|| v.get("intValue").and_then(|i| i.text().parse().ok()).map(Json::Num));
        Some((text(a, "key"), value.unwrap_or(Json::Null)))
    };
    v.map_or(&[][..], |r| list(r, "attributes")).iter().filter_map(one).collect()
}

fn json_spans(body: &[u8]) -> Result<Vec<Span>, String> {
    let all = read(body)?;
    let mut out = Vec::new();
    for group in list(&all, "resourceSpans") {
        let resource = plain(group.get("resource"));
        for s in list(group, "scopeSpans").iter().flat_map(|g| list(g, "spans")) {
            let number = |v: Option<&Json>, words: &[&str]| match v {
                Some(Json::Num(n)) => *n as u64,
                Some(Json::Str(w)) => words.iter().position(|x| w.ends_with(x)).map_or(0, |i| i as u64),
                _ => 0,
            };
            let status = s.get("status").cloned().unwrap_or_default();
            out.push(Span {
                trace: text(s, "traceId"),
                id: text(s, "spanId"),
                parent: text(s, "parentSpanId"),
                name: text(s, "name"),
                kind: number(s.get("kind"), &["UNSPECIFIED", "INTERNAL", "SERVER", "CLIENT", "PRODUCER", "CONSUMER"]),
                t0: nanos(s, "startTimeUnixNano"),
                t1: nanos(s, "endTimeUnixNano"),
                code: number(status.get("code"), &["UNSET", "OK", "ERROR"]),
                message: text(&status, "message"),
                attributes: plain(Some(s)),
                resource: resource.clone(),
            });
        }
    }
    Ok(out)
}

fn attribute(list: &Attributes, names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| list.iter().find(|(k, v)| k == n && *v != Json::Null)).map(|(_, v)| v.text()).filter(|v| !v.is_empty())
}

/// Which block did the work: a database, an AI model or another host is a block of its own.
fn place(s: &Span, own: &str) -> (String, &'static str) {
    let a = |names: &[&str]| attribute(&s.attributes, names);
    if let Some(ai) = a(&["gen_ai.provider.name", "gen_ai.system"]) {
        return (ai, "ai");
    }
    if let Some(db) = a(&["db.system.name", "db.system"]) {
        let kind = if re!("redis|memcached|valkey").is_match(&db) { "cache" } else { "db" };
        return (db, kind);
    }
    if let Some(mq) = a(&["messaging.system"]).filter(|_| s.kind == 4) {
        return (mq, "queue");
    }
    match s.kind {
        3 => a(&["server.address", "peer.service", "net.peer.name"]).map_or((own.into(), "default"), |h| (h, "http")),
        2 | 5 => (own.into(), "server"),
        _ => (own.into(), "default"),
    }
}

pub fn traces(body: &[u8], is_json: bool) -> Result<Vec<Step>, String> {
    let spans = if is_json { json_spans(body)? } else { proto_spans(body)? };
    let mut out: Vec<Step> = spans
        .into_iter()
        .filter(|s| !s.trace.is_empty() && !s.id.is_empty() && s.t0 > 0.0)
        .map(|s| {
            let own = attribute(&s.resource, &["service.name"]).filter(|n| !n.starts_with("unknown_service")).unwrap_or_else(|| "app".into());
            let (block, kind) = place(&s, &own);
            let http = attribute(&s.attributes, &["http.response.status_code", "http.status_code"]);
            let bad = s.code == 2 || http.as_ref().and_then(|c| c.parse::<f64>().ok()).is_some_and(|c| c >= 400.0);
            let code = http.map(|c| format!("HTTP {c}"));
            let why = || code.clone().or_else(|| Some(s.message.clone()).filter(|m| !m.is_empty())).or_else(|| attribute(&s.attributes, &["error.type"])).unwrap_or_else(|| "error".into());
            Step {
                parent: Some(s.parent.clone()).filter(|p| p.bytes().any(|b| b != b'0')),
                by: Some(own),
                error: bad.then(why),
                detail: code.clone().or_else(|| attribute(&s.attributes, &["gen_ai.request.model"])).unwrap_or_default(),
                ..Step::new(s.trace.clone(), block.clone(), if s.name.is_empty() { block } else { s.name.clone() })
                    .id(s.id.clone())
                    .kind(kind)
                    .at(s.t0)
                    .ms((if s.t1 > 0.0 { s.t1 } else { s.t0 } - s.t0).max(0.0))
            }
        })
        .collect();
    out.sort_by(|a, b| a.at.unwrap_or(0.0).total_cmp(&b.at.unwrap_or(0.0)));
    Ok(out)
}

pub fn logs(body: &[u8], is_json: bool) -> Result<Vec<Line>, String> {
    let mut out = Vec::new();
    let mut add = |ts: f64, line: &str, mut fields: Attributes, trace: String, src: Option<&String>| {
        if !trace.is_empty() {
            fields.push(("trace_id".into(), trace.into()));
        }
        out.push(shipped(Some(ts).filter(|t| *t > 0.0), Some(line), Some(&Json::Obj(fields)), src.map(String::as_str)));
    };
    if is_json {
        let all = read(body)?;
        for group in list(&all, "resourceLogs") {
            let src = attribute(&plain(group.get("resource")), &["service.name"]);
            for l in list(group, "scopeLogs").iter().flat_map(|s| list(s, "logRecords")) {
                let own = nanos(l, "timeUnixNano");
                let ts = if own > 0.0 { own } else { nanos(l, "observedTimeUnixNano") };
                add(ts, &l.get("body").map(|b| text(b, "stringValue")).unwrap_or_default(), plain(Some(l)), text(l, "traceId"), src.as_ref());
            }
        }
        return Ok(out);
    }
    for group in parts(body, 1)? {
        let mut resource = Vec::new();
        for r in parts(group, 1)? {
            for a in parts(r, 1)? {
                resource.push(key_value(a)?);
            }
        }
        let src = attribute(&resource, &["service.name"]);
        for scope in parts(group, 2)? {
            for raw in parts(scope, 2)? {
                let (mut own, mut seen, mut line, mut trace, mut all) = (0.0, 0.0, String::new(), String::new(), vec![]);
                for (n, v) in fields(raw)? {
                    match n {
                        1 => own = v.millis(),
                        11 => seen = v.millis(),
                        5 => line = fields(v.bytes())?.iter().find(|(n, _)| *n == 1).map(|(_, t)| t.text()).unwrap_or_default(),
                        6 => all.push(key_value(v.bytes())?),
                        9 => trace = v.hex(),
                        _ => {}
                    }
                }
                add(if own > 0.0 { own } else { seen }, &line, all, trace, src.as_ref());
            }
        }
    }
    Ok(out)
}

/// Zipkin v2 spans, which Jaeger and many libraries can also send.
pub fn zipkin(body: &[u8]) -> Result<Vec<Step>, String> {
    let all = read(body)?;
    let mut out = Vec::new();
    for s in all.arr() {
        let (trace, id, kind) = (text(s, "traceId"), text(s, "id"), text(s, "kind"));
        let at = s.get("timestamp").and_then(Json::num).unwrap_or(0.0) / 1000.0;
        if trace.is_empty() || id.is_empty() || at <= 0.0 {
            continue;
        }
        let end = |k: &str| s.get(k).and_then(|e| e.get("serviceName")).map(Json::text);
        let own = end("localEndpoint").unwrap_or_else(|| "app".into());
        let far = end("remoteEndpoint").filter(|_| ["CLIENT", "PRODUCER"].contains(&kind.as_str()));
        let tag = |k: &str| s.get("tags").and_then(|t| t.get(k)).map(Json::text);
        let db = tag("db.system").or_else(|| tag("sql.query").map(|_| "database".into()));
        // both sides of one call may share an id: the server side then gets its own, under the client's
        let shared = s.get("shared").and_then(Json::bool) == Some(true);
        let work = if db.is_some() {
            "db"
        } else if ["SERVER", "CONSUMER"].contains(&kind.as_str()) {
            "server"
        } else if far.is_some() {
            "http"
        } else {
            "default"
        };
        out.push(Step {
            parent: if shared { Some(id.clone()) } else { s.get("parentId").map(Json::text) },
            by: Some(own.clone()),
            error: tag("error"),
            detail: tag("http.status_code").map_or(String::new(), |c| format!("HTTP {c}")),
            ..Step::new(trace, db.or(far).unwrap_or_else(|| own.clone()), Some(text(s, "name")).filter(|n| !n.is_empty()).unwrap_or(own))
                .id(if shared { format!("{id}-server") } else { id })
                .kind(work)
                .at(at)
                .ms(s.get("duration").and_then(Json::num).unwrap_or(0.0) / 1000.0)
        });
    }
    out.sort_by(|a, b| a.at.unwrap_or(0.0).total_cmp(&b.at.unwrap_or(0.0)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(n: u8, data: &[u8]) -> Vec<u8> {
        [&[n << 3 | 2, data.len() as u8][..], data].concat()
    }
    fn fixed(n: u8, v: u64) -> Vec<u8> {
        [&[n << 3 | 1][..], &v.to_le_bytes()].concat()
    }
    fn attr(n: u8, k: &str, v: &str) -> Vec<u8> {
        part(n, &[part(1, k.as_bytes()), part(2, &part(1, v.as_bytes()))].concat())
    }

    #[test]
    fn spans_in_both_forms_say_the_same() {
        let span = [
            part(1, &[0xab; 16]),
            part(2, &[1; 8]),
            part(5, b"SELECT x"),
            vec![6 << 3, 3],
            fixed(7, 1_700_000_000_000_000_000),
            fixed(8, 1_700_000_000_025_000_000),
            attr(9, "db.system", "postgresql"),
            part(15, &[3 << 3, 2]),
        ]
        .concat();
        let body = part(1, &[part(1, &attr(1, "service.name", "shop")), part(2, &part(2, &span))].concat());
        let json = br#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"shop"}}]},"scopeSpans":[{"spans":[{"traceId":"abababababababababababababababab","spanId":"0101010101010101","parentSpanId":"","name":"SELECT x","kind":"SPAN_KIND_CLIENT","startTimeUnixNano":"1700000000000000000","endTimeUnixNano":"1700000000025000000","status":{"code":2},"attributes":[{"key":"db.system","value":{"stringValue":"postgresql"}}]}]}]}]}"#;
        let one = traces(&body, false).unwrap();
        assert_eq!(one, traces(json, true).unwrap());
        assert_eq!((one[0].block.as_str(), one[0].kind.as_str(), one[0].ms, one[0].error.as_deref(), one[0].by.as_deref()), ("postgresql", "db", Some(25.0), Some("error"), Some("shop")));
        for cut in 1..body.len() {
            let _ = traces(&body[..cut], false); // never panics
        }
        assert!(traces(&[0xff; 30], false).is_err() && traces(b"{", true).is_err());
    }

    #[test]
    fn logs_and_zipkin() {
        let l = logs(br#"{"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"api"}}]},"scopeLogs":[{"logRecords":[{"timeUnixNano":"1700000000000000000","body":{"stringValue":"hi"},"traceId":"t1"}]}]}]}"#, true).unwrap();
        assert_eq!((l[0].src.as_str(), l[0].text.as_str(), l[0].ts), ("api", "hi", 1.7e12));
        let z = zipkin(br#"[{"traceId":"t","id":"1","kind":"CLIENT","timestamp":1700000000000000,"duration":5000,"localEndpoint":{"serviceName":"a"},"remoteEndpoint":{"serviceName":"b"}},{"traceId":"t","id":"1","shared":true,"kind":"SERVER","timestamp":1700000000001000,"localEndpoint":{"serviceName":"b"}}]"#).unwrap();
        assert_eq!((z[0].block.as_str(), z[0].ms, z[1].step.as_deref(), z[1].parent.as_deref()), ("b", Some(5.0), Some("1-server"), Some("1")));
    }
}
