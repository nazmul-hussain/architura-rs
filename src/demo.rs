//! Two systems to look at without one of your own.
//!
//! The cloud replays a public sample of real OpenStack logs as if it ran now: the lines, their order and
//! the time between them stay as they were, only the clock is moved. The sample is downloaded when the
//! demo starts and is not part of Architura. It comes from Loghub, <https://github.com/logpai/loghub>,
//! free for research and academic work: Zhu, He, He, Liu, Lyu, "Loghub: A Large Collection of System Log
//! Datasets for AI-driven Log Analytics", ISSRE 2023.

use crate::adapter::Answer;
use crate::config::Config;
use crate::regex::{Regex, re};
use crate::server::Server;
use crate::step::{Event, Step};
use crate::system::System;
use crate::text::Line;
use crate::time;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const SAMPLE: &str = "https://raw.githubusercontent.com/logpai/loghub/master/OpenStack/OpenStack_2k.log";
const PAST_MS: f64 = 600_000.0; // this much of the sample is there when the page opens

// -- the shop ------------------------------------------------------------------------------------------

const SHOP: &str = "
[nodes]
user = { name = 'Visitors', role = 'in a browser' }
shop = { name = 'Shop', role = 'takes orders' }
payments = { name = 'Payments', role = 'charges the card' }
stock = { name = 'Stock', role = 'what is left' }
database = { name = 'Database', role = 'orders, products' }
";

/// The steps of one visit: (id, parent, block, name, kind, begin, how long, error).
type Part = (&'static str, &'static str, &'static str, &'static str, &'static str, f64, f64, Option<&'static str>);
fn visit(n: usize) -> Vec<Part> {
    // the same every time, but not all alike
    let vary = |ms: f64, salt: usize| ms * (0.7 + ((n * 7919 + salt * 104_729) % 61) as f64 / 100.0);
    if n.is_multiple_of(3) {
        let read = vary(25.0, 1);
        return vec![("1", "", "shop", "GET /products", "server", 0.0, read + 6.0, None), ("2", "1", "database", "Read products", "db", 3.0, read, None)];
    }
    let (reserve, charge) = (vary(12.0, 1), vary(220.0, 2));
    let at = 4.0 + reserve + 2.0;
    let mut out = vec![("2", "1", "stock", "Reserve items", "cache", 4.0, reserve, None)];
    if n % 14 == 5 {
        out.push(("3", "1", "payments", "POST /charge", "server", at, charge, Some("HTTP 503")));
        out.insert(0, ("1", "", "shop", "POST /orders", "server", 0.0, at + charge + 3.0, Some("HTTP 502")));
        return out;
    }
    let save = vary(if n % 5 == 1 { 700.0 } else { 40.0 }, 3);
    out.push(("3", "1", "payments", "POST /charge", "server", at, charge, None));
    out.push(("4", "1", "database", "Save order", "db", at + charge + 2.0, save, None));
    out.insert(0, ("1", "", "shop", "POST /orders", "server", 0.0, at + charge + save + 5.0, None));
    out
}
fn step(n: usize, p: &Part) -> Step {
    let s = Step { trace: format!("visit-{n}"), step: Some(p.0.into()), ..Step::default() }.kind(p.4);
    Step { block: p.2.into(), name: p.3.into(), parent: Some(p.1.to_string()).filter(|x| !x.is_empty()), error: p.7.map(String::from), ..s }
}

/// A small shop with visitors, now and on the two days before.
pub fn shop(server: &Server, folder: &Path) -> Result<Arc<System>, String> {
    let system = server.add("Demo shop", Config { hours: 0.0, keep_days: 3, ..Config::parse(SHOP, folder)? })?;
    let (now, every) = (time::now(), 2500.0);
    let first = (now / every) as usize; // so that the past is the same when the demo starts again
    for back in (1..=600).rev() {
        let n = (first / 120 - back) * 120 + back % 5;
        for p in visit(n) {
            system.add(step(n, &p).at(n as f64 * every + p.5).ms(p.6));
        }
    }
    let me = Arc::downgrade(&system);
    std::thread::spawn(move || {
        for n in first.. {
            let start = time::now();
            let mut all: Vec<(f64, Step)> =
                visit(n).iter().flat_map(|p| [(p.5, Step { event: Event::Start, error: None, ..step(n, p) }), (p.5 + p.6, Step { event: Event::End, ..step(n, p) })]).collect();
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (at, s) in all {
                std::thread::sleep(Duration::from_secs_f64(((start + at - time::now()) / 1000.0).max(0.0)));
                let Some(system) = me.upgrade() else { return };
                system.add(s.at(start + at));
            }
            std::thread::sleep(Duration::from_secs_f64(((start + every - time::now()) / 1000.0).max(0.0)));
        }
    });
    Ok(system)
}

// -- the cloud -----------------------------------------------------------------------------------------

const CLOUD: &str = "
[nodes]
user = { name = 'Client', role = 'asks for VMs', at = [0, 150] }
nova-api = { name = 'Nova API', role = 'takes requests', at = [250, 150] }
nova-compute = { name = 'Nova Compute', role = 'builds and ends VMs', at = [500, 150] }
libvirt = { name = 'Hypervisor', role = 'libvirt', at = [750, 70] }
neutron = { name = 'Neutron', role = 'network', at = [500, 300] }
nova-scheduler = { name = 'Scheduler', role = 'knows every host', at = [750, 230] }
vm = { name = 'New VM', role = 'starting up', at = [0, 300] }
metadata = { name = 'Metadata API', role = 'tells a VM who it is', at = [250, 300] }
timer = { name = 'Timer', role = 'every minute', at = [500, 0] }

# a VM takes seconds, not milliseconds
[limits]
request = { good = 25_000, bad = 60_000 }
job = { good = 10_000, bad = 60_000 }
http = { good = 5_000, bad = 30_000 }
";

#[derive(Default)]
struct Vm {
    req: String,
    creating: Option<f64>,
    paused: Option<f64>,
    claim: Option<f64>,
    ending: Option<f64>,
}

/// Nova never says which block a step belongs to, and most lines carry no duration. What it does have is a
/// request id that travels from nova-api to nova-compute, and an instance id on every line about a VM.
fn nova() -> impl FnMut(&Line) -> Answer + Send {
    let line = Regex::new(r"^\S+ \S+ \d+ [A-Z]+ (?<module>\S+) \[(?<req>req-[\w-]+|-)[^\]]*\] (?<rest>.*)$").expect("a pattern");
    let mut vms: HashMap<String, Vm> = HashMap::new(); // VM -> the request that builds it
    let mut reasons: HashMap<String, String> = HashMap::new(); // request -> why it was refused, logged one line before the answer
    let mut audit = None;
    move |l: &Line| {
        let m = line.find(&l.text)?; // not Nova's format: let Architura try
        let (module, req, rest) = (m.at(1), m.at(2), m.at(3));
        let step = |id: &str, block: &str, name: &str| Step { line: Some(rest.into()), ..Step::new(req, block, name).id(id) };
        if vms.len() > 500 || reasons.len() > 500 {
            (vms, reasons) = Default::default();
        }

        // -- nova-api: one line for each request it answered
        if let Some(h) = re!(r#"^(?<ip>[\d.]+)\S* "(?<method>[A-Z]+) (?<path>\S+) HTTP/[\d.]+" status: (?<status>\d+) .*?time: (?<s>[\d.]+)"#).find(rest) {
            let ms = h.at(5).parse::<f64>().unwrap_or(0.0) * 1000.0;
            let (path, status) = (h.at(3), h.at(4));
            if module.starts_with("nova.metadata") {
                // a new VM asks who it is; one address is one VM
                let mut s = step(&l.ts.to_string(), "metadata", &format!("GET {path}")).kind("server").origin("vm").ms(ms);
                s.trace = format!("boot-{}", h.at(1));
                s.error = status.starts_with('5').then(|| format!("HTTP {status}"));
                return Some(vec![s.detail(if status == "404" { "nothing set for this VM" } else { "" })]);
            }
            let path = re!(r"^/v2/\w+").replace(path.split('?').next().unwrap_or(""), |_| String::new());
            let path = re!(r"[0-9a-f-]{36}").replace(&path, |_| ":id".into());
            if path == "/servers/detail" {
                return Some(vec![]); // a client polls this twice a second: understood, left out
            }
            let call = format!("{} {path}", h.at(2));
            let name = match call.as_str() {
                "POST /servers" => "Create a VM",
                "DELETE /servers/:id" => "Delete a VM",
                "POST /os-server-external-events" => "Network is ready",
                other => other,
            };
            let why = reasons.remove(req);
            let mut s = step("api", "nova-api", name).kind("server").ms(ms).detail(format!("HTTP {status}"));
            s.error = (status >= "400").then(|| why.unwrap_or_else(|| format!("HTTP {status}")));
            s.origin = (path == "/os-server-external-events").then(|| "neutron".into());
            return Some(vec![s]);
        }
        if let Some(why) = rest.strip_prefix("HTTP exception thrown: ") {
            reasons.insert(req.into(), why.into());
            return Some(vec![]);
        }

        // -- Neutron tells nova-api that the network of a VM is up; the build was waiting for that
        if let Some(p) = re!(r"^Creating event network-vif-plugged:\S+ for instance (\S+)").find(rest) {
            let vm = vms.entry(p.at(1).into()).or_default();
            let Some(paused) = vm.paused.filter(|_| !vm.req.is_empty()) else { return Some(vec![]) };
            return Some(vec![Step { trace: vm.req.clone(), ..step("network", "neutron", "Wait for the network") }.parent("build").kind("http").at(paused).ms(l.ts - paused)]);
        }

        // -- nova-compute: the life of one VM
        if let Some(v) = re!(r"^\[instance: ([\w-]+)\] (.*)$").find(rest) {
            let (id, t) = (v.at(1), v.at(2));
            let took = re!(r"^Took ([\d.]+) seconds").find(t).and_then(|m| m.at(1).parse::<f64>().ok()).unwrap_or(0.0) * 1000.0;
            let vm = vms.entry(id.into()).or_default();
            let since = |t: f64| l.ts - t;
            if t.starts_with("Attempting claim") {
                (vm.req, vm.claim) = (req.into(), Some(l.ts));
            } else if t == "Claim successful"
                && let Some(c) = vm.claim
            {
                return Some(vec![step("claim", "nova-compute", "Reserve memory, disk and CPU").parent("build").kind("job").at(c).ms(since(c))]);
            } else if t == "Creating image" {
                vm.creating = Some(l.ts);
            } else if t.starts_with("VM Started")
                && let Some(c) = vm.creating
            {
                return Some(vec![Step { trace: vm.req.clone(), ..step("boot", "libvirt", "Create the disk and start the VM") }.parent("build").kind("job").at(c).ms(since(c))]);
            } else if t.starts_with("VM Paused") {
                vm.paused = Some(l.ts);
            } else if t.ends_with("to build instance.") {
                vms.remove(id);
                return Some(vec![step("build", "nova-compute", "Build the VM").parent("api").kind("job").ms(took)]);
            } else if t == "Terminating instance" {
                vm.ending = Some(l.ts);
            } else if t.contains("to destroy the instance") {
                return Some(vec![step("destroy", "libvirt", "Destroy the VM").parent("end").kind("job").ms(took)]);
            } else if t.contains("to deallocate network") {
                let began = vm.ending.unwrap_or(l.ts - took);
                vms.remove(id);
                return Some(vec![
                    step("release", "neutron", "Release the network").parent("end").kind("http").ms(took),
                    step("end", "nova-compute", "Terminate the VM").parent("api").kind("job").at(began).ms(since(began)),
                ]);
            }
            return Some(vec![]); // the other lines about a VM say nothing about time
        }

        // -- work nobody asked for
        if rest.starts_with("Auditing locally") {
            audit = Some(l.ts);
        } else if rest.starts_with("Compute_service record updated")
            && let Some(a) = audit
        {
            return Some(vec![Step { trace: format!("audit-{a}"), ..step("audit", "nova-compute", "Count free resources") }.origin("timer").kind("job").at(a).ms(l.ts - a)]);
        } else if re!("instance sync for host|synced instances from host").is_match(rest) {
            let detail = if rest.contains("did not match") { "did not match, made again" } else { "" };
            return Some(vec![step("sync", "nova-scheduler", "Compare the list of VMs").origin("nova-compute").kind("job").ms(0.0).detail(detail)]);
        }
        Some(vec![])
    }
}

/// The sample: (milliseconds from its first line, service, the rest of the line).
fn sample(text: &str) -> Result<Vec<(f64, String, String)>, String> {
    let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let one = |l: &&str| {
        let m = re!(r"^(nova-[a-z]+)\.log\S* (\S+) (\S+) (.*)$").find(l)?;
        Some((time::parse(&format!("{}T{}Z", m.at(2), m.at(3)))?, m.at(1).to_string(), m.at(4).to_string()))
    };
    let mut lines: Vec<_> = all.iter().filter_map(one).collect();
    if lines.is_empty() || lines.len() * 10 < all.len() * 9 {
        return Err("this is not the log of OpenStack Nova".into());
    }
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));
    let first = lines[0].0;
    lines.iter_mut().for_each(|l| l.0 -= first);
    Ok(lines)
}
/// Each round gets ids of its own, or its requests would join those of the last.
fn tagged(rest: &str, round: usize) -> String {
    let out = re!(r"\b([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{8})[0-9a-f]{4}\b").replace(rest, |m| format!("{}{:04}", m.at(1), round % 10_000));
    re!(r"\b10\.11\.21\.(\d+)").replace(&out, |m| format!("10.11.{}.{}", 21 + round % 200, m.at(1)))
}

/// Real logs of an OpenStack cloud. `file`: a copy of the sample, instead of the download.
pub fn openstack(server: &Server, file: Option<&Path>) -> Result<Arc<System>, String> {
    let text = match file {
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?,
        None => match crate::http::ask(SAMPLE, &[], None, Duration::from_secs(20), 8 << 20)? {
            (200, body) => String::from_utf8_lossy(&body).into_owned(),
            (code, _) => return Err(format!("{SAMPLE}: HTTP {code}")),
        },
    };
    let lines = sample(&text)?;
    let config = Config { adapter: Some(crate::Adapter::code(nova())), folder: None, ..Config::parse(CLOUD, Path::new(""))? };
    let system = server.add("OpenStack cloud", config)?;
    let length = lines.last().map_or(0.0, |l| l.0) + 2000.0;
    let me = Arc::downgrade(&system);
    let start = time::now() - PAST_MS.min(length / 2.0);
    std::thread::spawn(move || {
        for round in 0.. {
            for (at, service, rest) in &lines {
                let ts = start + round as f64 * length + at;
                std::thread::sleep(Duration::from_secs_f64(((ts - time::now()) / 1000.0).max(0.0)));
                let Some(system) = me.upgrade() else { return };
                system.line(&format!("{} {}", time::local(ts), tagged(rest, round)), service);
            }
        }
    });
    Ok(system)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_adapter_makes_one_request_of_a_build() {
        let mut read = nova();
        let api = "2026-12-22 10:00:00.000 1 INFO nova.osapi_compute.wsgi.server [req-1 u p - - -]";
        let vm = "2026-12-22 10:00:00.000 2 INFO nova.compute.manager [req-1 u p - - -] [instance: v1]";
        let mut at = |ms: f64, text: String| read(&Line { ts: 1e12 + ms, src: "nova".into(), text, json: None });
        let api_step = at(500.0, format!(r#"{api} 10.1.1.1 "POST /v2/abc/servers HTTP/1.1" status: 202 len: 1 time: 0.5000"#)).unwrap().remove(0);
        assert_eq!((api_step.name.as_str(), api_step.ms, api_step.error), ("Create a VM", Some(500.0), None));
        at(600.0, format!("{vm} Attempting claim: memory 1 MB"));
        assert_eq!(at(640.0, format!("{vm} Claim successful")).unwrap()[0].ms, Some(40.0));
        at(700.0, format!("{vm} Creating image"));
        assert_eq!(at(9700.0, format!("{vm} VM Started (Lifecycle Event)")).unwrap()[0].trace, "req-1");
        assert_eq!(at(9900.0, format!("{vm} Took 9.30 seconds to build instance.")).unwrap()[0].parent.as_deref(), Some("api"));
        at(9950.0, format!("{api} HTTP exception thrown: No instances found for any event"));
        let refused = at(9960.0, format!(r#"{api} 10.1.1.1 "POST /v2/abc/os-server-external-events HTTP/1.1" status: 404 len: 1 time: 0.0900"#)).unwrap().remove(0);
        assert_eq!((refused.error.as_deref(), refused.origin.as_deref()), (Some("No instances found for any event"), Some("neutron")));
        assert_eq!(at(1.0, format!(r#"{api} 10.1.1.1 "GET /v2/abc/servers/detail HTTP/1.1" status: 200 len: 1 time: 0.2"#)), Some(vec![]));
        assert_eq!(at(1.0, "something else".into()), None);
    }
}
