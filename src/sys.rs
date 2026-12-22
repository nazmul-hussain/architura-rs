//! Other programs: running them, and ending them.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// What a program prints. An error is what it says went wrong.
pub fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("{program}: {e}"))?;
    let read = |from: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = from.map(|mut f| f.read_to_end(&mut out));
            String::from_utf8_lossy(&out).into_owned()
        })
    };
    let out = read(child.stdout.take().map(|s| Box::new(s) as _));
    let err = read(child.stderr.take().map(|s| Box::new(s) as _));
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} gave no answer"));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() { Ok(out) } else { Err(err.lines().next().unwrap_or(program).to_string()) }
}

/// A command line, run by the shell of this system.
#[cfg(not(windows))]
pub fn shell(line: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(line);
    c
}
/// The same. `cmd` has rules of its own for quotes, so it gets the line as it is.
#[cfg(windows)]
pub fn shell(line: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new("cmd");
    c.raw_arg(format!("/D /S /C \"{line}\""));
    c
}

/// Ends a program and, where it leads a group, what it started.
pub fn end(child: &mut Child, group: bool) {
    let id = child.id().to_string();
    if group && matches!(child.try_wait(), Ok(None)) {
        let _ = if cfg!(windows) { Command::new("taskkill").args(["/T", "/F", "/PID", &id]).output() } else { Command::new("kill").args(["-TERM", "--", &format!("-{id}")]).output() };
    }
    let _ = child.kill();
    let _ = child.wait();
}
