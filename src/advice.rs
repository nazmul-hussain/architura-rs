//! Numbers per block and suggestions for production. Rules only: each suggestion carries the evidence
//! it was drawn from, and one that the data does not support is not made.

use crate::json::{Json, object};
use crate::limits::{quantile, round, sec};
use crate::regex::re;
use crate::store::{Hop, Store};
use std::collections::{HashMap, HashSet};

/// A map that remembers the order in which keys came.
struct Groups<T> {
    list: Vec<(String, String, Vec<T>)>,
    at: HashMap<(String, String), usize>,
}
impl<T> Groups<T> {
    fn new() -> Self {
        Groups { list: vec![], at: HashMap::new() }
    }
    fn push(&mut self, h: &Hop, value: T) {
        let i = *self.at.entry((h.block.clone(), h.label.clone())).or_insert_with(|| {
            self.list.push((h.block.clone(), h.label.clone(), vec![]));
            self.list.len() - 1
        });
        self.list[i].2.push(value);
    }
}

pub struct Advice {
    pub block: String,
    pub level: &'static str,
    pub title: String,
    pub why: String,
    pub fix: &'static str,
}
impl Advice {
    pub fn json(&self) -> Json {
        object! { "block" => &self.block, "level" => self.level, "title" => &self.title, "why" => &self.why, "fix" => self.fix }
    }
}

pub fn stats(store: &Store) -> Json {
    #[derive(Default)]
    struct Block {
        ms: Vec<f64>,
        scores: Vec<f64>,
        errors: usize,
    }
    let mut blocks: Vec<(&str, Block)> = vec![];
    let mut at: HashMap<&str, usize> = HashMap::new();
    for t in &store.traces {
        for (i, h) in t.hops.iter().enumerate() {
            let Some(t1) = h.t1 else { continue };
            if h.kind == "hold" || h.status == "held" || (t1 == h.t0 && h.status != "error") {
                continue;
            }
            let n = *at.entry(&h.block).or_insert_with(|| {
                blocks.push((&h.block, Block::default()));
                blocks.len() - 1
            });
            let b = &mut blocks[n].1;
            b.ms.push(h.self_ms);
            let passed = h.status == "error" && t.hops.iter().any(|c| c.parent == Some(i) && c.status == "error"); // it failed further on
            b.scores.extend(h.score.filter(|_| !passed));
            b.errors += usize::from(h.status == "error" && !passed);
        }
    }
    let of = |b: &Block| {
        let mean = (!b.scores.is_empty()).then(|| round(b.scores.iter().sum::<f64>() / b.scores.len() as f64));
        object! { "count" => b.ms.len(), "p50" => quantile(&b.ms, 0.5), "p95" => quantile(&b.ms, 0.95), "errors" => b.errors, "score" => mean }
    };
    Json::Obj(blocks.iter().map(|(k, b)| (k.to_string(), of(b))).collect())
}

fn faster(kind: &str) -> &'static str {
    match kind {
        "db" => "Look at the query plan, add the missing index, and read only the columns you need.",
        "cache" => "Keep connections open, and check the size of the values.",
        "ai" => "Stream the answer, shorten the prompt and turn on prompt caching. Set a deadline with a fallback model.",
        "http" => "Set a timeout, keep connections open, and cache answers that rarely change.",
        "queue" => "Add workers, and alert on the age of the oldest message.",
        _ => "Profile this step. Move work that the caller does not need to a background job.",
    }
}

pub fn advice(store: &Store) -> Vec<Advice> {
    let mut out = Vec::new();
    let mut add = |block: &str, level, title: String, why: String, fix| out.push(Advice { block: block.into(), level, title, why, fix });
    let mut groups: Groups<(&Hop, bool)> = Groups::new();
    let (mut repeats, mut chains) = (Groups::<usize>::new(), Groups::<(f64, String)>::new());
    for t in store.traces.iter().filter(|t| t.t1.is_some()) {
        // blame the step where it stopped
        let passed: HashSet<usize> = t.hops.iter().filter(|h| h.status == "error").filter_map(|h| h.parent).collect();
        for (i, h) in t.hops.iter().enumerate().filter(|(_, h)| h.t1.is_some() && h.status != "held") {
            groups.push(h, (h, passed.contains(&i)));
        }
        if t.shared {
            continue; // some of its steps may belong to another request
        }
        let mut seen: Groups<&Hop> = Groups::new();
        for h in t.hops.iter().filter(|h| h.from != h.block) {
            seen.push(h, h);
        }
        for (.., l) in seen.list.iter().filter(|(.., l)| l.len() >= 5) {
            repeats.push(l[0], l.len());
        }
        let mut under: HashMap<usize, Vec<&Hop>> = HashMap::new();
        for h in &t.hops {
            if let Some(p) = h.parent
                && h.block != t.hops[p].block
                && h.status == "ok"
                && h.kind != "default"
                && h.t1.unwrap_or(h.t0) - h.t0 >= 50.0
            {
                under.entry(p).or_default().push(h);
            }
        }
        for (p, h) in t.hops.iter().enumerate() {
            let Some(mut kids) = under.remove(&p).filter(|k| k.len() > 1) else { continue };
            kids.sort_by(|a, b| a.t0.total_cmp(&b.t0));
            if kids.windows(2).any(|w| w[1].t0 < w[0].t1.unwrap_or(w[0].t0)) {
                continue;
            }
            let times: Vec<f64> = kids.iter().map(|k| k.t1.unwrap_or(k.t0) - k.t0).collect();
            let saved = times.iter().sum::<f64>() - times.iter().copied().fold(0.0, f64::max);
            if saved > 0.3 * (h.t1.unwrap_or(h.t0) - h.t0) {
                let names: Vec<_> = kids.iter().take(4).map(|k| k.label.as_str()).collect();
                chains.push(h, (saved, names.join(", ")));
            }
        }
    }
    for (block, label, list) in &groups.list {
        let first = list[0].0;
        let goal = store.limits.of(&first.block, &first.kind);
        let bad: Vec<&Hop> = list.iter().filter(|(h, passed)| h.status == "error" && !passed).map(|(h, _)| *h).collect();
        let (refused, broken): (Vec<&Hop>, Vec<&Hop>) = bad.into_iter().partition(|h| re!(r"\bHTTP 4(?!08|29)\d\d").is_match(&h.detail));
        let own: Vec<f64> = list.iter().filter(|(h, _)| h.status == "ok").map(|(h, _)| h.self_ms).collect();
        if let Some(last) = broken.last() {
            let level = if broken.len() * 10 > list.len() { "high" } else { "medium" };
            let why = if last.detail.is_empty() { String::new() } else { format!(" ({})", last.detail) };
            add(
                block,
                level,
                format!("{label} fails"),
                format!("{} of {} calls failed{why}.", broken.len(), list.len()),
                "Alert on this failure rate. Retry only what is safe to repeat, and give the user a clear next step.",
            );
        }
        if !refused.is_empty() {
            let mut codes: Vec<&str> = vec![];
            for h in &refused {
                if !codes.contains(&h.detail.as_str()) {
                    codes.push(&h.detail);
                }
            }
            codes.truncate(3);
            add(
                block,
                "low",
                format!("{label} refuses requests"),
                format!("{} of {} calls ({}).", refused.len(), list.len(), codes.join(", ")),
                "Normal when a person causes it, such as a declined card or a wrong password. If your own pages send these requests, check them before sending.",
            );
        }
        if let Some(p95) = quantile(&own, 0.95).filter(|p| own.len() >= 3 && *p > goal.good * 1.5) {
            let level = if p95 > goal.bad { "high" } else { "medium" };
            add(block, level, format!("{label} is slow"), format!("95th percentile {} over {} calls; the target is {}.", sec(p95), own.len(), sec(goal.good)), faster(&first.kind));
        }
    }
    for (block, label, l) in &repeats.list {
        let most = l.iter().max().unwrap_or(&0);
        let s = if l.len() > 1 { "s" } else { "" };
        add(
            block,
            "high",
            format!("{label} runs many times per request"),
            format!("Up to {most} times in one request, in {} request{s}.", l.len()),
            "Fetch everything in one call, or cache the result for the length of the request.",
        );
    }
    for (block, label, l) in chains.list.iter().filter(|(.., l)| l.len() >= 3) {
        let saved = quantile(&l.iter().map(|x| x.0).collect::<Vec<_>>(), 0.5).unwrap_or(0.0);
        let names = l.last().map_or("", |x| x.1.as_str());
        add(
            block,
            "medium",
            format!("{label} waits for one call after another"),
            format!("{names} ran one by one in {} requests. Side by side could save about {}.", l.len(), sec(saved)),
            "If they do not need each other's results, run them at the same time.",
        );
    }
    out.sort_by_key(|a| ["high", "medium", "low"].iter().position(|l| *l == a.level));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::step::Step;

    #[test]
    fn suggestions_carry_their_evidence() {
        let mut s = Store::default();
        for t in 0..4 {
            let key = format!("t{t}");
            s.add(Step::new(&*key, "web", "GET /").id("r").kind("server").at(0.0).ms(1000.0), 0.0);
            for i in 0..6 {
                s.add(Step::new(&*key, "database", "SELECT items").id(format!("{i}")).parent("r").kind("db").at(f64::from(i) * 100.0).ms(90.0), 0.0);
            }
        }
        let titles: Vec<_> = advice(&s).into_iter().map(|a| a.title).collect();
        assert_eq!(titles, ["SELECT items runs many times per request", "GET / is slow", "SELECT items is slow", "GET / waits for one call after another"]);
        assert_eq!(stats(&s).get("database").unwrap().get("p50"), Some(&Json::Num(90.0)));
    }
}
