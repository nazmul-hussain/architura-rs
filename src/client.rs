//! Names the steps of a Rust program, for exact times.
//!
//! ```
//! use architura::client;
//!
//! let answer = client::request("shop", "POST /orders", None).run(|| {
//!     client::step("database", "Save order").kind("db").run(|| "saved")
//! });
//! assert_eq!(answer, "saved");
//! ```
//!
//! Where to send is said in the environment, with the address of the system on the first page:
//! `ARCHITURA_URL=http://localhost:4780/s/shop`. Without it nothing is sent, and the program does not
//! get slower. It never fails because of Architura: when that is not running, steps are dropped.

use crate::adapter::lock;
use crate::http::ask;
use crate::json::{Json, object};
use crate::step::{random_hex, traceparent};
use crate::time::now;
use std::cell::RefCell;
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

const MOST: usize = 5000;

#[derive(Clone, Debug)]
struct Here {
    trace: String,
    step: String,
    block: String,
}
thread_local! {
    static HERE: RefCell<Option<Here>> = const { RefCell::new(None) };
}

struct Sender {
    url: String,
    queue: Mutex<Vec<Json>>,
    /// how long the page wants each block to be held, and when that was asked
    hold: Mutex<(Option<Instant>, Json)>,
    sending: Mutex<()>,
}

/// `None` when nothing is to be sent.
fn sender() -> Option<&'static Sender> {
    static SENDER: OnceLock<Option<Sender>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let url = std::env::var("ARCHITURA_URL").ok().filter(|u| u.starts_with("http"))?;
            std::thread::Builder::new()
                .name("architura".into())
                .spawn(|| {
                    loop {
                        std::thread::sleep(Duration::from_millis(40));
                        if !flush() {
                            std::thread::sleep(Duration::from_secs(5)); // not running: leave it alone for a while
                        }
                    }
                })
                .ok()?;
            Some(Sender { url: url.trim_end_matches('/').into(), queue: Mutex::default(), hold: Mutex::default(), sending: Mutex::default() })
        })
        .as_ref()
}

/// Sends what is waiting. Call it before the program ends. `false`: Architura did not take it.
pub fn flush() -> bool {
    let Some(s) = sender() else { return true };
    let _one = lock(&s.sending);
    let list = std::mem::take(&mut *lock(&s.queue));
    let headers = [("content-type".to_string(), "application/json".to_string())];
    list.is_empty() || ask(&format!("{}/steps", s.url), &headers, Some(&Json::Arr(list).to_string()), Duration::from_secs(2), 1 << 20).is_ok_and(|(code, _)| code == 200)
}

fn report(s: &Sender, v: Json) {
    let mut queue = lock(&s.queue);
    if queue.len() < MOST {
        queue.push(v);
    }
}

/// Waits as long as the brake on the page says.
fn brake(s: &Sender, from: &Here, block: &str) {
    let ms = {
        let mut hold = lock(&s.hold);
        if hold.0.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            let got = ask(&format!("{}/api/brake", s.url), &[], None, Duration::from_millis(300), 1 << 16);
            let v = got.ok().and_then(|(_, b)| Json::parse(&String::from_utf8_lossy(&b)).ok()).and_then(|v| v.get("holdMs").cloned()).unwrap_or_default();
            *hold = (Some(Instant::now()), v);
        }
        hold.1.get(block).or_else(|| hold.1.get("all")).and_then(Json::num).unwrap_or(0.0).clamp(0.0, 5000.0)
    };
    if ms > 0.0 {
        let id = random_hex(8);
        report(
            s,
            object! { "trace" => &from.trace, "step" => &id, "parent" => &from.step, "block" => &from.block, "name" => "Held by the brake", "detail" => format!("before {block}"), "kind" => "hold", "event" => "start", "at" => now(), "brake" => true },
        );
        std::thread::sleep(Duration::from_millis(ms as u64));
        report(s, object! { "trace" => &from.trace, "step" => &id, "event" => "end", "status" => "held", "at" => now() });
    }
}

/// Work that is about to begin. It is reported when it runs.
#[must_use = "a step is reported when it runs: .run(|| ...)"]
pub struct Work {
    block: String,
    name: String,
    kind: String,
    detail: String,
    outside: Option<Option<(String, String)>>,
}

/// A piece of work of the current request, done in `block`.
pub fn step(block: impl Into<String>, name: impl Into<String>) -> Work {
    Work { block: block.into(), name: name.into(), kind: "default".into(), detail: String::new(), outside: None }
}

/// A request that this program answers. `header` is its `traceparent`, if it has one: then it continues
/// the request of the program that called.
pub fn request(service: impl Into<String>, name: impl Into<String>, header: Option<&str>) -> Work {
    Work { kind: "server".into(), outside: Some(header.and_then(traceparent)), ..step(service, name) }
}

/// The value of the `traceparent` header to send along when calling another service.
pub fn header() -> Option<String> {
    HERE.with_borrow(|h| h.as_ref().map(|h| format!("00-{}-{}-01", h.trace, h.step)))
}

impl Work {
    /// server, http, db, cache, queue, job or ai
    pub fn kind(mut self, kind: impl Into<String>) -> Work {
        self.kind = kind.into();
        self
    }
    /// One more fact.
    pub fn detail(mut self, detail: impl Into<String>) -> Work {
        self.detail = detail.into();
        self
    }

    fn begin(self, may_wait: bool) -> Option<Running> {
        let s = sender()?;
        let up = HERE.with_borrow(Clone::clone);
        if let Some(up) = up.as_ref().filter(|_| may_wait && self.outside.is_none()) {
            brake(s, up, &self.block);
        }
        let (trace, parent) = match self.outside {
            Some(Some((trace, parent))) => (trace, Some(parent)),
            Some(None) => (random_hex(16), None),
            None => up.map_or_else(|| (random_hex(16), None), |u| (u.trace, Some(u.step))),
        };
        let here = Here { trace, step: random_hex(8), block: self.block };
        report(
            s,
            object! {
                "trace" => &here.trace, "step" => &here.step, "parent" => parent, "block" => &here.block, "name" => self.name, "kind" => self.kind,
                "detail" => self.detail, "event" => "start", "at" => now(), "brake" => true,
            },
        );
        Some(Running { here, error: None, done: false })
    }

    /// Runs `work` as this step.
    pub fn run<T>(self, work: impl FnOnce() -> T) -> T {
        let running = self.begin(true);
        let _in = running.as_ref().map(|r| Inside::enter(&r.here));
        let out = work();
        if let Some(mut r) = running {
            r.done = true;
        }
        out
    }
    /// The same for work that can fail. An `Err` is shown as a failed step.
    pub fn try_run<T, E: Display>(self, work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let mut running = self.begin(true);
        let _in = running.as_ref().map(|r| Inside::enter(&r.here));
        let out = work();
        if let Some(r) = &mut running {
            r.done = true;
            r.error = out.as_ref().err().map(|e| crate::text::cut(&e.to_string(), 160).to_string());
        }
        out
    }
    /// The same for a future, with any async runtime. The brake does not work here: waiting would hold
    /// other work too.
    pub fn run_async<F: Future>(self, work: F) -> impl Future<Output = F::Output> {
        let running = self.begin(false);
        Tracked { work: Box::pin(work), running }
    }
}

/// A step that has begun. It ends when this is dropped, also when the program panics.
struct Running {
    here: Here,
    error: Option<String>,
    done: bool,
}
impl Drop for Running {
    fn drop(&mut self) {
        let Some(s) = sender() else { return };
        let panicked = !self.done && std::thread::panicking();
        let error = self.error.take().or_else(|| panicked.then(|| "panicked".to_string()));
        let status = if self.done || error.is_some() { None } else { Some("cancelled") };
        report(s, object! { "trace" => &self.here.trace, "step" => &self.here.step, "event" => "end", "at" => now(), "error" => error, "status" => status });
    }
}

/// While it lives, steps of this thread belong to this one.
struct Inside(Option<Here>);
impl Inside {
    fn enter(here: &Here) -> Inside {
        Inside(HERE.replace(Some(here.clone())))
    }
}
impl Drop for Inside {
    fn drop(&mut self) {
        HERE.set(self.0.take());
    }
}

struct Tracked<F> {
    work: Pin<Box<F>>,
    running: Option<Running>,
}
impl<F: Future> Future for Tracked<F> {
    type Output = F::Output;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let me = &mut *self;
        let _in = me.running.as_ref().map(|r| Inside::enter(&r.here));
        let out = me.work.as_mut().poll(cx);
        if out.is_ready()
            && let Some(mut r) = me.running.take()
        {
            r.done = true;
        }
        out
    }
}
