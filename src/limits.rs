//! Scores. Every step has two times: up to `good` it is green, beyond `bad` it is red.

use crate::json::{Json, object};
use std::collections::HashMap;

/// Two times in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limit {
    /// Green up to here.
    pub good: f64,
    /// Red from here.
    pub bad: f64,
}

impl Limit {
    pub(crate) fn from_json(v: &Json) -> Option<Limit> {
        let l = Limit { good: v.get("good")?.num()?, bad: v.get("bad")?.num()? };
        (l.good > 0.0 && l.bad > l.good && l.bad.is_finite()).then_some(l)
    }
    pub(crate) fn json(self) -> Json {
        object! { "good" => self.good, "bad" => self.bad }
    }
}

/// By kind of step, used until a system sets its own.
pub const DEFAULTS: [(&str, Limit); 8] = [
    ("default", Limit { good: 200.0, bad: 1500.0 }),
    ("server", Limit { good: 300.0, bad: 2000.0 }),
    ("http", Limit { good: 300.0, bad: 2000.0 }),
    ("db", Limit { good: 50.0, bad: 500.0 }),
    ("cache", Limit { good: 10.0, bad: 100.0 }),
    ("queue", Limit { good: 100.0, bad: 1000.0 }),
    ("job", Limit { good: 1000.0, bad: 15000.0 }),
    ("ai", Limit { good: 1500.0, bad: 6000.0 }),
];

/// All limits that are set: on the page, and in the config by block or by kind.
#[derive(Clone, Debug, Default)]
pub struct Limits {
    pub page: HashMap<String, Limit>,
    pub config: HashMap<String, Limit>,
}

impl Limits {
    fn kind(&self, kind: &str) -> Option<Limit> {
        self.config.get(kind).copied().or_else(|| DEFAULTS.iter().find(|(k, _)| *k == kind).map(|(_, l)| *l))
    }
    /// The limits of a step: set on the page, then by block, then by kind. A block that is named like a kind goes by its kind.
    pub fn of(&self, block: &str, kind: &str) -> Limit {
        let named = DEFAULTS.iter().any(|(k, _)| *k == block);
        self.page.get(block).or_else(|| self.config.get(block).filter(|_| !named)).copied().or_else(|| self.kind(kind)).or_else(|| self.kind("default")).unwrap_or(DEFAULTS[0].1)
    }
    /// Those of a whole request.
    pub fn request(&self) -> Limit {
        self.config.get("request").copied().or_else(|| self.kind("server")).unwrap_or(DEFAULTS[1].1)
    }
}

pub fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// 0 to 100. Within `good`: 80 to 100; at `bad`: 30; three times `bad` and beyond: 0.
pub fn score(ms: f64, l: Limit) -> f64 {
    if ms <= l.good {
        round(100.0 - 20.0 * (ms.max(0.0) / l.good))
    } else if ms <= l.bad {
        round(80.0 - 50.0 * ((ms / l.good).ln() / (l.bad / l.good).ln()))
    } else {
        round(30.0 - 30.0 * ((ms / l.bad).ln() / 3f64.ln())).max(0.0)
    }
}

pub fn quantile(list: &[f64], q: f64) -> Option<f64> {
    let mut s = list.to_vec();
    s.sort_by(f64::total_cmp);
    s.get(((q * s.len() as f64) as usize).min(s.len().saturating_sub(1))).copied()
}
pub fn sec(ms: f64) -> String {
    if ms >= 1000.0 { format!("{:.1} s", ms / 1000.0) } else { format!("{} ms", round(ms)) }
}

/// Time covered by the pieces inside `t0..t1`; pieces that overlap count once.
pub fn covered(t0: f64, t1: f64, pieces: impl Iterator<Item = (f64, f64)>) -> f64 {
    let mut all: Vec<_> = pieces.map(|(a, b)| (a.max(t0), b.min(t1))).collect();
    all.sort_by(|x, y| x.0.total_cmp(&y.0));
    let (mut sum, mut end) = (0.0, t0);
    for (a, b) in all {
        if b <= end || b <= a {
            continue; // also a piece that began after t1: work that was handed over
        }
        sum += b - a.max(end);
        end = b;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_and_overlap() {
        let l = Limit { good: 200.0, bad: 1000.0 };
        assert_eq!([0.0, 200.0, 1000.0, 3000.0, 1e9].map(|ms| score(ms, l)), [100.0, 80.0, 30.0, 0.0, 0.0]);
        assert_eq!(covered(0.0, 10.0, [(1.0, 5.0), (3.0, 6.0), (9.0, 20.0)].into_iter()), 6.0);
        assert_eq!(covered(0.0, 500.0, [(100.0, 300.0), (900.0, 20_000.0)].into_iter()), 200.0);
        assert_eq!((quantile(&[3.0, 1.0, 2.0], 0.5), quantile(&[], 0.5)), (Some(2.0), None));
    }

    #[test]
    fn the_page_wins_over_the_block_and_the_block_over_its_kind() {
        let l = |good| Limit { good, bad: 9000.0 };
        let mut all = Limits { config: HashMap::from([("api".into(), l(5.0)), ("server".into(), l(1.0)), ("cache".into(), l(7.0))]), ..Limits::default() };
        assert_eq!([all.of("api", "server"), all.of("web", "server")].map(|l| l.good), [5.0, 1.0]);
        assert_eq!([all.of("cache", "db"), all.of("x", "unknown")].map(|l| l.good), [50.0, 200.0]);
        all.page.insert("api".into(), l(2.0));
        assert_eq!(all.of("api", "server").good, 2.0);
    }
}
