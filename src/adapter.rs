//! Formats that no rule can describe: lines go to code of yours, and steps come back.

use crate::json::Json;
use crate::json::object;
use crate::step::{Step, validate};
use crate::sys;
use crate::text::Line;
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The steps of a line: `None` for a line it does not know, and an empty list for one that says
/// nothing worth showing.
pub type Answer = Option<Vec<Step>>;

/// Turns lines into steps.
pub enum Adapter {
    /// A function of the program that starts Architura.
    Code(Box<dyn FnMut(&Line) -> Answer + Send>),
    /// Any program. It gets one JSON object per line, `{"ts":...,"src":"...","text":"...","json":...}`,
    /// and prints one line for each: `null`, `[]`, a step or a list of steps.
    Program {
        /// what the shell runs
        command: String,
        /// where it runs
        dir: PathBuf,
    },
}

impl Adapter {
    /// A Rust function as adapter. `None` leaves the line to Architura.
    pub fn code(f: impl FnMut(&Line) -> Answer + Send + 'static) -> Adapter {
        Adapter::Code(Box::new(f))
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One answer of the program.
fn read(text: &str) -> Result<Answer, String> {
    let v = Json::parse(text)?;
    let list = match &v {
        Json::Null => return Ok(None),
        Json::Arr(a) => &a[..],
        one => std::slice::from_ref(one),
    };
    let mut out = vec![];
    for s in list {
        if let Some(e) = validate(s).first() {
            return Err(e.clone());
        }
        out.push(Step::from_json(s));
    }
    Ok(Some(out))
}

const QUIET: Duration = Duration::from_secs(10);
type Out = Arc<dyn Fn(Line, Answer) + Send + Sync>;

#[derive(Default)]
struct State {
    child: Option<Child>,
    round: usize,
    started: Option<Instant>,
    moved: Option<Instant>,
    pending: VecDeque<Line>,
    said: HashSet<String>,
    over: bool,
}
impl State {
    fn say(&mut self, what: String) {
        if self.said.len() < 50 && self.said.insert(what.clone()) {
            eprintln!("The adapter {what}");
        }
    }
}

/// The program, kept running. Lines are answered in the order in which they were sent.
pub struct Program {
    command: String,
    dir: PathBuf,
    to: Mutex<Option<ChildStdin>>,
    state: Mutex<State>,
    moved: Condvar,
    out: Out,
}

impl Program {
    pub fn new(command: String, dir: PathBuf, out: Out) -> Arc<Program> {
        let p = Arc::new(Program { command, dir, to: Mutex::new(None), state: Mutex::default(), moved: Condvar::new(), out });
        let weak = Arc::downgrade(&p);
        // one that keeps a line for itself would stop everything
        std::thread::spawn(move || {
            while let Some(p) = weak.upgrade() {
                let mut s = lock(&p.state);
                if s.over {
                    return;
                }
                if !s.pending.is_empty() && s.moved.is_some_and(|m| m.elapsed() > QUIET) {
                    s.say("gave no answer for 10 seconds. It must print one line for each line it gets, and flush".into());
                    if let Some(c) = &mut s.child {
                        let _ = c.kill();
                    }
                }
                drop(s);
                drop(p);
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        p
    }

    fn start(self: &Arc<Self>, s: &mut State) -> bool {
        if s.over || s.started.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            return false;
        }
        s.started = Some(Instant::now());
        s.moved = s.started;
        let dir = if self.dir.as_os_str().is_empty() { ".".into() } else { self.dir.clone() };
        match sys::shell(&self.command).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn() {
            Err(e) => {
                s.say(format!("could not be started: {e}"));
                false
            }
            Ok(mut child) => {
                s.round += 1;
                *lock(&self.to) = child.stdin.take();
                let (from, me, round) = (child.stdout.take(), self.clone(), s.round);
                s.child = Some(child);
                std::thread::spawn(move || me.listen(from.map(BufReader::new), round));
                true
            }
        }
    }

    fn listen(self: Arc<Self>, from: Option<impl BufRead>, round: usize) {
        for text in from.into_iter().flat_map(|f| f.split(b'\n')).map_while(Result::ok) {
            let mut s = lock(&self.state);
            s.moved = Some(Instant::now());
            let Some(line) = s.pending.pop_front() else {
                s.say("printed more lines than it got. Print messages to stderr".into());
                continue;
            };
            let answer = read(&String::from_utf8_lossy(&text)).unwrap_or_else(|e| {
                s.say(format!("gave a wrong answer: {e}"));
                Some(vec![])
            });
            drop(s);
            (self.out)(line, answer);
            self.moved.notify_all();
        }
        let mut s = lock(&self.state);
        if s.round != round {
            return;
        }
        if let Some(mut c) = s.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if !s.over {
            s.say("ended. It is started again; until then lines are read without it".into());
        }
        let left = std::mem::take(&mut s.pending);
        drop(s);
        for line in left {
            (self.out)(line, None);
        }
        self.moved.notify_all();
    }

    pub fn send(self: &Arc<Self>, line: Line) {
        let mut s = lock(&self.state);
        while s.pending.len() >= 500 && s.child.is_some() {
            s = self.moved.wait_timeout(s, Duration::from_secs(1)).unwrap_or_else(PoisonError::into_inner).0;
        }
        if s.child.is_none() && !self.start(&mut s) {
            drop(s);
            return (self.out)(line, None);
        }
        let text = object! { "ts" => line.ts, "src" => &line.src, "text" => &line.text, "json" => line.json.clone().unwrap_or_default() };
        if s.pending.is_empty() {
            s.moved = Some(Instant::now());
        }
        s.pending.push_back(line);
        drop(s);
        if let Some(to) = lock(&self.to).as_mut() {
            let _ = to.write_all(format!("{text}\n").as_bytes()); // when it is gone, `listen` cleans up
        }
    }

    /// Waits until every line is answered.
    pub fn settle(&self) {
        let mut s = lock(&self.state);
        while !s.pending.is_empty() {
            s = self.moved.wait_timeout(s, Duration::from_secs(1)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    pub fn stop(&self) {
        let mut s = lock(&self.state);
        s.over = true;
        if let Some(c) = &mut s.child {
            let _ = c.kill();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn answers(command: &str, lines: usize) -> Vec<(String, Answer)> {
        let got = Arc::new(Mutex::new(vec![]));
        let list = got.clone();
        let p = Program::new(command.into(), PathBuf::new(), Arc::new(move |l: Line, a| lock(&list).push((l.text, a))));
        for i in 0..lines {
            p.send(Line { ts: 1000.0, src: "a".into(), text: i.to_string(), json: None });
        }
        p.settle();
        p.stop();
        std::mem::take(&mut *lock(&got))
    }

    #[test]
    fn a_program_in_any_language() {
        let all = answers(r#"while read -r l; do echo '{"trace":"t","name":"n","ms":3,"origin":"cron"}'; done"#, 1200);
        assert_eq!(all.len(), 1200);
        assert!(all.iter().enumerate().all(|(i, (t, _))| *t == i.to_string()));
        let step = &all[0].1.as_ref().unwrap()[0];
        assert_eq!((step.ms, step.origin.as_deref()), (Some(3.0), Some("cron")));
    }

    #[test]
    fn one_that_fails_loses_no_line() {
        assert_eq!(answers("head -n 1 >/dev/null; echo null", 5).iter().filter(|(_, a)| a.is_none()).count(), 5);
        assert_eq!(answers("no-such-program-here 2>/dev/null", 5).len(), 5);
        assert_eq!(answers("while read -r l; do echo nonsense; done", 3), (0..3).map(|i| (i.to_string(), Some(vec![]))).collect::<Vec<_>>());
    }
}
