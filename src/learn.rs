//! Lines nobody can read yet -> rules for the config. Lines of one kind differ only in their values, so
//! they are grouped by what stays the same. A rule is only sure of itself when the lines it reads were
//! written at the moments another service called this one; a time alone ("cleanup took 3ms") may be
//! anything, and a request that never happened does not belong on the map.

use crate::limits::quantile;
use crate::regex::{Regex, escape, re};
use crate::text::Line;
use crate::understand::{Fact, Rule, shape};
use std::collections::{HashMap, HashSet};

const NEAR_MS: f64 = 1500.0;

#[derive(Clone, Debug)]
struct Time {
    hint: bool,
    unit: bool,
    pattern: String,
}
/// One word of a line: what is fixed in it, a pattern for it, and the number it carries.
#[derive(Clone, Debug)]
struct Piece {
    text: String,
    any: String,
    word: bool,
    time: Option<Time>,
}
/// Lines of one kind.
pub struct Sort<'a> {
    pub pattern: String,
    pieces: Vec<Piece>,
    pub lines: Vec<&'a Line>,
}
/// A rule and what speaks for it.
pub struct Learned {
    pub from: String,
    pub pattern: String,
    pub rule: Rule,
    pub method: Option<String>,
    pub path: Option<String>,
    pub sure: bool,
    pub lines: usize,
    pub matched: usize,
    pub seen: usize,
    pub assumed_ms: bool,
}

fn piece(word: &str, before: &str, after: &str) -> Piece {
    let (key, value) = re!(r"^([A-Za-z][\w.-]*[=:])(.+)$").find(word).map_or(("", word), |m| (m.at(1), m.at(2)));
    if let Some(m) = re!(r#"^([("\[]?)(\d+(?:\.\d+)?)(ns|us|µs|ms|s)?([,;:.)"\]]*)$"#).find(value) {
        let named = if key.is_empty() { before.trim_end_matches(['=', ':']) } else { &key[..key.len() - 1] };
        let apart = re!(r"(?i)^(ms|msec|millis|milliseconds|s|sec|seconds)[,;.)]*$").find(after).map(|a| if a.at(1).to_lowercase().starts_with('m') { "ms" } else { "s" });
        let (own, unit) = (m.at(3), m.get(3).or(apart));
        let hint = re!(r"(?i)^(ms|took|after|elapsed|duration|latency|dur|(took|elapsed|duration|latency|response|time)_?(ms|time|s|sec|seconds))$").is_match(named);
        let seconds = unit == Some("s") || (unit.is_none() && hint && re!(r"(?i)_?(s|sec|seconds)$").is_match(named) && !named.to_lowercase().ends_with("ms"));
        let group = if seconds {
            format!(r"(?<seconds>[\d.]+){own}")
        } else if own.is_empty() || own == "ms" {
            format!(r"(?<ms>[\d.]+){own}")
        } else {
            format!(r"(?<ms>[\d.]+{own})")
        };
        let pattern = format!("{}{group}{}", escape(&format!("{key}{}", m.at(1))), escape(m.at(4)));
        return Piece { text: format!("{key}#{own}"), any: format!(r"{}\S+", escape(key)), word: false, time: (unit.is_some() || hint).then_some(Time { hint, unit: unit.is_some(), pattern }) };
    }
    if value.bytes().any(|b| b.is_ascii_digit()) || re!("(?i)^[0-9a-f-]{8,}$").is_match(value) {
        return Piece { text: format!("{key}#"), any: format!(r"{}\S+", escape(key)), word: false, time: None };
    }
    Piece { text: word.into(), any: escape(word), word: true, time: None }
}

fn joined<'a>(all: impl Iterator<Item = &'a str>) -> String {
    all.collect::<Vec<_>>().join(" ")
}

/// Lines -> kinds of lines, most frequent first.
pub fn sorts<'a>(lines: &[&'a Line]) -> Vec<Sort<'a>> {
    let (mut out, mut at): (Vec<Sort>, HashMap<String, usize>) = (vec![], HashMap::new());
    for line in lines {
        let words: Vec<&str> = line.text.split_whitespace().take(60).collect();
        let near = |i: usize| words.get(i).copied().unwrap_or("");
        let pieces: Vec<Piece> = words.iter().enumerate().map(|(i, w)| piece(w, if i > 0 { near(i - 1) } else { "" }, near(i + 1))).collect();
        let pattern = joined(pieces.iter().map(|p| p.text.as_str()));
        let i = *at.entry(pattern.clone()).or_insert(out.len());
        if i == out.len() {
            out.push(Sort { pattern, pieces, lines: vec![] });
        }
        out[i].lines.push(line);
    }
    out.sort_by_key(|k| std::cmp::Reverse(k.lines.len()));
    out
}

fn real_word(p: &Piece) -> bool {
    p.word && re!("(?i)[a-z]{2}").is_match(&p.text)
}

/// "PAY captured ... after #" and "PAY declined ... after #" are one kind: they differ in one word.
fn merge(list: Vec<Sort>) -> Vec<Sort> {
    let (mut groups, mut at): (Vec<(String, usize, Vec<usize>)>, HashMap<String, usize>) = (vec![], HashMap::new());
    for (n, k) in list.iter().enumerate() {
        for (i, p) in k.pieces.iter().enumerate() {
            if !p.word || !k.pieces.iter().enumerate().any(|(j, q)| j != i && real_word(q)) {
                continue;
            }
            let pattern = joined(k.pieces.iter().enumerate().map(|(j, q)| if j == i { "*" } else { q.text.as_str() }));
            let g = *at.entry(pattern.clone()).or_insert(groups.len());
            if g == groups.len() {
                groups.push((pattern, i, vec![]));
            }
            groups[g].2.push(n);
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.2.len()));
    let (mut out, mut used) = (vec![], HashSet::new());
    for (pattern, i, from) in groups {
        let free: Vec<usize> = from.into_iter().filter(|n| !used.contains(n)).collect();
        if free.len() < 2 {
            continue;
        }
        let mut pieces = list[free[0]].pieces.clone();
        pieces[i] = Piece { text: "*".into(), any: r"\S+".into(), word: false, time: None };
        out.push(Sort { pattern, pieces, lines: free.iter().flat_map(|n| list[*n].lines.clone()).collect() });
        used.extend(free);
    }
    out.extend(list.into_iter().enumerate().filter(|(n, _)| !used.contains(n)).map(|(_, k)| k));
    out
}

struct Cause {
    method: String,
    path: String,
    matched: usize,
    seen: usize,
}

/// The call another service made whenever such a line was written. `hits`: (time, duration).
fn cause(hits: &[(f64, f64)], calls: &[(Fact, f64)]) -> Option<Cause> {
    let mut groups: Vec<(String, String, Vec<(f64, Option<f64>)>)> = vec![];
    for (c, t1) in calls {
        let (Some(method), Some(path)) = (&c.method, &c.path) else { continue };
        let path = shape(path);
        match groups.iter_mut().find(|g| g.0 == *method && g.1 == path) {
            Some(g) => g.2.push((*t1, c.ms)),
            None => groups.push((method.clone(), path, vec![(*t1, c.ms)])),
        }
    }
    let mut best: Option<Cause> = None;
    for (method, path, list) in groups {
        let from = list.iter().map(|c| c.0).fold(f64::INFINITY, f64::min) - NEAR_MS;
        let to = list.iter().map(|c| c.0).fold(0.0, f64::max) + NEAR_MS;
        let inside: Vec<_> = hits.iter().filter(|h| h.0 >= from && h.0 <= to).collect();
        let (total, mut free, mut gaps) = (list.len(), list, vec![]);
        for (ts, ms) in &inside {
            let far = |c: &(f64, Option<f64>)| (c.0 - ts).abs();
            let Some((i, near)) = free.iter().copied().enumerate().min_by(|a, b| far(&a.1).total_cmp(&far(&b.1))) else { continue };
            if far(&near) > NEAR_MS || near.1.is_some_and(|whole| *ms > whole + 50.0) {
                continue; // no part takes longer than the whole
            }
            free.remove(i);
            gaps.push(far(&near));
        }
        let n = gaps.len() as f64;
        if n < 3.0 || n < inside.len() as f64 * 0.8 || n < total as f64 * 0.5 || quantile(&gaps, 0.5).unwrap_or(0.0) > 150.0 {
            continue;
        }
        if best.as_ref().is_none_or(|b| gaps.len() > b.matched) {
            best = Some(Cause { method, path, matched: gaps.len(), seen: inside.len() });
        }
    }
    best
}

/// Rules for the lines of `service` that could not be read. `calls`: what others logged about calling it.
/// `known`: lines that are read already, which no new rule may touch.
pub fn learn(service: &str, unread: &[&Line], calls: &[(Fact, f64)], known: &[&Line]) -> Vec<Learned> {
    let plain: Vec<&Line> = unread.iter().copied().filter(|l| l.json.is_none()).collect();
    let timed = sorts(&plain).into_iter().filter(|k| k.pieces.iter().any(|p| p.time.is_some())).collect();
    let mut out = Vec::new();
    for k in merge(timed) {
        let times: Vec<(usize, &Time)> = k.pieces.iter().enumerate().filter_map(|(i, p)| Some((i, p.time.as_ref()?))).collect();
        let hinted: Vec<_> = times.iter().filter(|(_, t)| t.hint).collect();
        let (at, time) = match (&times[..], &hinted[..]) {
            ([one], _) => *one,
            (_, [one]) => **one,
            _ => continue,
        };
        if k.lines.len() < 3 || !k.pieces.iter().any(real_word) {
            continue;
        }
        let words: Vec<&str> = k.pieces.iter().enumerate().map(|(i, p)| if i == at { time.pattern.as_str() } else { p.any.as_str() }).collect();
        let Ok(pattern) = Regex::new(&format!(r"^\s*{}\s*$", words.join(r"\s+"))) else { continue };
        let read = |l: &&Line| {
            let m = pattern.find(&l.text)?;
            let ms = m.name("seconds").and_then(|s| s.parse::<f64>().ok()).map(|s| s * 1000.0).or_else(|| crate::understand::millis(m.name("ms")?, false))?;
            (ms <= 600_000.0).then_some((l.ts, ms))
        };
        // it must hold for every line, and only for these
        let Some(hits) = k.lines.iter().map(read).collect::<Option<Vec<_>>>() else { continue };
        if known.iter().any(|l| pattern.is_match(&l.text)) {
            continue;
        }
        let c = cause(&hits, calls);
        let (method, path) = (c.as_ref().map(|c| c.method.clone()), c.as_ref().map(|c| c.path.clone()));
        let fixed = [("method", &method), ("path", &path)].into_iter().filter_map(|(k, v)| Some((k.to_string(), v.clone()?))).collect();
        out.push(Learned {
            from: service.into(),
            pattern: k.pattern,
            assumed_ms: !time.unit && !pattern.source().contains("<seconds>"),
            rule: Rule { pattern, from: Some(service.into()), skip: false, fixed },
            method,
            path,
            sure: c.is_some(),
            lines: hits.len(),
            matched: c.as_ref().map_or(0, |c| c.matched),
            seen: c.as_ref().map_or(0, |c| c.seen),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::understand::tests::line;
    use crate::understand::understand;

    const T: f64 = 1.7e12;
    fn calls(n: usize, gap: f64, ms: Option<f64>) -> Vec<(Fact, f64)> {
        let f = understand(&line("POST http://payments/charges 200", "orders", T), &[]).unwrap();
        (0..n).map(|i| (Fact { ms, ..f.clone() }, T + i as f64 * gap)).collect()
    }
    fn learned(lines: &[Line], calls: &[(Fact, f64)], known: &[&Line]) -> Vec<Learned> {
        learn("payments", &lines.iter().collect::<Vec<_>>(), calls, known)
    }
    fn six(text: impl Fn(usize) -> String) -> Vec<Line> {
        (0..6).map(|i| line(&text(i), "payments", T + i as f64 * 7919.0)).collect()
    }

    #[test]
    fn an_unknown_format_that_fits_the_calls_of_others_becomes_a_rule() {
        let words = ["captured", "declined", "captured", "timeout", "captured", "declined"];
        let lines: Vec<Line> =
            words.iter().enumerate().map(|(i, w)| line(&format!("[2026-12-22T10:00:0{i}Z] PAY {w} order=A{i}F after {}", 200 + i), "payments", T + i as f64 * 5000.0 - 2.0)).collect();
        let all = learned(&lines, &calls(6, 5000.0, None), &[]);
        assert_eq!(all.len(), 1);
        let r = &all[0];
        assert_eq!((r.sure, r.method.as_deref(), r.path.as_deref(), r.lines, r.matched, r.assumed_ms), (true, Some("POST"), Some("/charges"), 6, 6, true));
        let f = understand(&lines[1], std::slice::from_ref(&r.rule)).unwrap();
        assert_eq!((f.name.as_str(), f.ms), ("POST /charges", Some(201.0)));
        assert!(understand(&Line { src: "other".into(), ..lines[1].clone() }, std::slice::from_ref(&r.rule)).is_none());
    }

    #[test]
    fn what_fits_no_call_stays_off_and_units_are_read() {
        let off = learned(&six(|i| format!("cleanup removed {i} files took 1{i}ms")), &calls(40, 700.0, None), &[]);
        assert!(!off[0].sure && off[0].path.is_none());
        for (text, ms) in [("done job x took 1.5s", 1500.0), ("done job x took 250us", 0.25), ("done job x took 12 ms", 12.0), ("done job x elapsed_seconds=2", 2000.0), ("done job x (12.5ms)", 12.5)]
        {
            let r = learned(&six(|_| text.into()), &[], &[]);
            assert_eq!(understand(&line(text, "payments", T), std::slice::from_ref(&r[0].rule)).unwrap().ms, Some(ms), "{text}");
        }
        assert!(learned(&six(|i| format!("user {i} signed in")), &[], &[]).is_empty()); // no time, no rule
        assert!(learned(&six(|i| format!("job x took {i}ms")), &[], &[&line("job x took 7ms", "payments", T)]).is_empty()); // never over lines that are read already
        assert!(!learned(&six(|i| format!("job x took 90{i}ms")), &calls(6, 7919.0, Some(20.0)), &[])[0].sure); // longer than the call it would belong to
    }
}
