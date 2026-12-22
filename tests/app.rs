//! The program as people use it: started as a process, asked over HTTP.

use architura::json::Json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_architura");

struct App {
    child: Child,
    port: u16,
    out: BufReader<std::process::ChildStdout>,
    cookie: String,
}
impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl App {
    fn start(args: &[&str]) -> App {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut child = Command::new(BIN).args(args).args(["--port", &port.to_string()]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut first = String::new();
        out.read_line(&mut first).unwrap();
        assert!(first.starts_with("Architura: http://localhost:"), "{first}");
        App { child, port, out, cookie: String::new() }
    }
    /// Reads what it printed up to a line with `what`.
    fn printed(&mut self, what: &str) -> String {
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "it never said {what}");
            if line.contains(what) {
                return line.trim().into();
            }
        }
    }
    fn raw(&self, method: &str, path: &str, body: &str) -> (u16, String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nhost: localhost\r\ncookie: {}\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", self.cookie, body.len())
            .unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap();
        (head[9..12].parse().unwrap(), head.into(), body.into())
    }
    fn get(&self, path: &str) -> (u16, Json) {
        let (code, _, body) = self.raw("GET", path, "");
        (code, Json::parse(&body).unwrap())
    }
    fn post(&mut self, path: &str, body: &str) -> (u16, Json) {
        let (code, head, body) = self.raw("POST", path, body);
        if let Some(c) = head.split("set-cookie: ").nth(1) {
            self.cookie = c.split(';').next().unwrap().into();
        }
        (code, Json::parse(&body).unwrap())
    }
    fn requests(&self, path: &str) -> usize {
        self.get(path).1.get("traces").map_or(0, |t| t.arr().len())
    }
}
fn wait(what: &str, test: impl Fn() -> bool) {
    let start = Instant::now();
    while !test() {
        assert!(start.elapsed() < Duration::from_secs(15), "{what} took too long");
        std::thread::sleep(Duration::from_millis(30));
    }
}
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("architura-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64() * 1000.0
}
fn line(at: f64, n: usize) -> String {
    format!("{{\"time\":{at:.0},\"method\":\"GET\",\"path\":\"/items/{n}\",\"status\":200,\"duration_ms\":{}}}\n", 20 + n)
}
fn append(path: &Path, text: &str) {
    std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

#[test]
fn accounts_systems_live_and_past_days() {
    let dir = folder("home");
    let (home, log) = (dir.join("home"), dir.join("api.log"));
    let (home, day) = (home.to_str().unwrap(), 86_400_000.0);
    let old: String = (0..12).map(|n| line(now() - 2.0 * day + n as f64 * 1000.0, n)).collect();
    let new: String = (0..5).map(|n| line(now() - 60_000.0 + n as f64 * 1000.0, n)).collect();
    append(&log, &(old + &new));

    let mut app = App::start(&["--home", home]);
    let code = app.printed("#setup=").rsplit('=').next().unwrap().to_string();
    assert_eq!(app.get("/api/systems").0, 401);
    assert_eq!(app.post("/api/setup", r#"{"user":"a","password":"long enough","code":"guess"}"#).0, 403);
    assert_eq!(app.post("/api/setup", &format!(r#"{{"user":"a","password":"short","code":"{code}"}}"#)).0, 400);
    assert_eq!(app.post("/api/setup", &format!(r#"{{"user":"a","password":"long enough","code":"{code}"}}"#)).0, 200);
    assert_eq!(app.post("/api/systems", r#"{"name":"x","logs":[{"from":"run:id"}]}"#).0, 400);
    let made = app.post("/api/systems", &format!(r#"{{"name":"My API!","logs":[{{"from":{}}}]}}"#, Json::from(log.to_str().unwrap())));
    assert_eq!((made.0, made.1.get("id").and_then(Json::str)), (200, Some("my-api")), "{}", made.1);
    assert_eq!(app.post("/api/systems", r#"{"name":"My API?","logs":[]}"#).1.get("id").and_then(Json::str), Some("my-api-2"));

    // live
    wait("reading", || app.requests("/s/my-api/api/state") == 17);
    append(&log, &line(now(), 40));
    wait("a new line", || app.requests("/s/my-api/api/state") == 18);
    // a day before Architura was there
    let past = format!("/s/my-api/api/state?from={:.0}&to={:.0}", now() - 2.5 * day, now() - 1.5 * day);
    wait("saving", || app.requests(&past) == 12);
    // what is sent goes to the system it names; that needs no login, but looking does
    let cookie = std::mem::take(&mut app.cookie);
    assert_eq!(app.post("/s/my-api-2/steps", r#"{"trace":"1","step":"1","block":"web","name":"GET /","ms":5}"#).0, 200);
    assert_eq!((app.get("/s/my-api-2/api/state").0, app.post("/api/systems/remove", r#"{"id":"my-api"}"#).0), (401, 401));
    assert_eq!(app.post("/api/login", r#"{"user":"a","password":"wrong"}"#).0, 401);
    app.cookie = cookie;
    assert_eq!((app.requests("/s/my-api-2/api/state"), app.requests("/s/my-api/api/state")), (1, 18));
    wait("saving", || app.requests(&format!("/s/my-api/api/state?from=0&to={:.0}", now() + day)) == 18);
    drop(app);

    // it was off for a while, and starts again: nothing is lost, nothing is there twice
    append(&log, &line(now(), 41));
    let mut app = App::start(&["--home", home]);
    assert_eq!(app.get("/api/systems").0, 401);
    assert_eq!(app.post("/api/login", r#"{"user":"a","password":"long enough"}"#).0, 200);
    wait("reading again", || app.requests(&format!("/s/my-api/api/state?from=0&to={:.0}", now() + day)) == 19);
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(app.requests(&format!("/s/my-api/api/state?from=0&to={:.0}", now() + day)), 19);
    assert_eq!(app.post("/api/systems/remove", r#"{"id":"my-api"}"#).0, 200);
    assert!(app.get("/s/my-api/api/state").0 == 404 && log.is_file());
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn piped_lines_and_the_program_that_names_its_steps() {
    let mut app = App::start(&["-"]);
    let mut stdin = app.child.stdin.take().unwrap();
    stdin.write_all(line(now(), 1).as_bytes()).unwrap();
    let state = "/s/quick-look/api/state";
    wait("a piped line", || app.requests(state) == 1);

    let example = Path::new(BIN).with_file_name("examples").join(format!("shop{}", std::env::consts::EXE_SUFFIX));
    let run = |url: Option<String>| {
        let mut c = Command::new(&example);
        c.env_remove("ARCHITURA_URL").envs(url.map(|u| ("ARCHITURA_URL", u)));
        String::from_utf8(c.output().unwrap().stdout).unwrap()
    };
    // the same result with, without and with a dead Architura
    let plain = run(None);
    assert_eq!(plain.lines().count(), 5);
    assert_eq!(run(Some("http://127.0.0.1:9".into())), plain);
    assert_eq!(run(Some(format!("http://localhost:{}/s/quick-look", app.port))), plain);
    wait("the steps", || app.requests(state) == 6);
    let (_, v) = app.get(state);
    let last = v.get("traces").unwrap().arr().last().unwrap().clone();
    assert_eq!((last.get("title").and_then(Json::str), last.get("status").and_then(Json::str), last.get("hops").unwrap().arr().len()), (Some("POST /orders"), Some("failed"), 3), "{last}");
}

#[test]
fn an_adapter_program_reads_a_format_of_its_own() {
    if !Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success()) {
        return;
    }
    let dir = folder("adapter");
    let home = dir.join("home/systems/pay");
    std::fs::create_dir_all(&home).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/adapter.py");
    std::fs::write(dir.join("pay.log"), "[pay-17] charge took 82ms ok\n[pay-18] charge took 1900ms refused\n").unwrap();
    std::fs::write(home.join("architura.toml"), format!("name = 'Pay'\nadapter = 'python3 -u \"{}\"'\n[[logs]]\nfrom = '{}'\n", script.display(), dir.join("pay.log").display())).unwrap();
    let mut app = App::start(&["--home", dir.join("home").to_str().unwrap()]);
    let code = app.printed("#setup=").rsplit('=').next().unwrap().to_string();
    app.post("/api/setup", &format!(r#"{{"user":"a","password":"long enough","code":"{code}"}}"#));
    wait("the adapter", || app.requests("/s/pay/api/state") == 2);
    let (_, v) = app.get("/s/pay/api/state");
    let status: Vec<&str> = v.get("traces").unwrap().arr().iter().filter_map(|t| t.get("status")?.str()).collect();
    assert!(status.contains(&"failed"), "{status:?}");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn commands_say_what_is_wrong() {
    let dir = folder("cli");
    let run = |args: &[&str]| {
        let out = Command::new(BIN).args(args).current_dir(&dir).env("ARCHITURA_HOME", dir.join("home")).stdin(Stdio::null()).output().unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap())
    };
    assert!(run(&["help"]).1.contains("architura connect"));
    assert!(!run(&["nothing.log"]).0 && !run(&["--nope"]).0 && !run(&["user", "add"]).0);
    std::fs::write(dir.join("app.log"), (0..9).map(|n| line(now() - 9000.0 + n as f64 * 1000.0, n)).collect::<String>()).unwrap();
    let (ok, text) = run(&["connect", "--yes", "--name", "Cli shop"]);
    assert!(ok && text.contains("9 requests") && text.contains("Wrote"), "{text}");
    assert!(run(&["list"]).1.starts_with("cli-shop"));
    assert!(run(&["remove", "cli-shop"]).0 && run(&["list"]).1.is_empty());
    std::fs::write(dir.join("steps.log"), "{\"v\":1,\"trace\":\"1\",\"step\":\"1\",\"block\":\"a\",\"name\":\"b\"}\n{\"v\":1,\"step\":3}\n").unwrap();
    println!("{}", run(&["check", "steps.log"]).1);
    assert!(!run(&["check", "steps.log"]).0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_project_keeps_its_config_and_a_change_is_in_effect_at_once() {
    let dir = folder("project");
    let (home, project) = (dir.join("home"), dir.join("shop"));
    std::fs::create_dir_all(&project).unwrap();
    append(&project.join("api.log"), &(0..5).map(|n| line(now() - 60_000.0 + n as f64 * 1000.0, n)).collect::<String>());
    let own = project.join("architura.toml");
    std::fs::write(&own, "name = 'Shop'\n[[logs]]\nfrom = 'api.log'\nas = 'api'\n").unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(BIN).args(args).arg("--home").arg(&home).current_dir(&dir).stdin(Stdio::null()).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    let (ok, said) = run(&["add", "Shop", "shop/architura.toml"]);
    assert!(ok && said.contains("Added \"Shop\""), "{said}");
    assert!(std::fs::read_to_string(home.join("systems/shop/architura.toml")).unwrap().contains("use = "));
    let (ok, said) = run(&["try", "shop"]);
    assert!(ok && said.starts_with("5 requests"), "{said}");
    assert!(said.contains("api  GET /items/:id"), "{said}");
    let (_, said) = run(&["try", "shop", "--json"]);
    let found = Json::parse(&said).unwrap();
    assert_eq!(found.get("requests").and_then(Json::num), Some(5.0));
    assert_eq!(found.get("shown").unwrap().arr()[0].get("logs").unwrap().arr().len(), 1, "the lines it was made of");
    let (ok, said) = run(&["guide"]);
    assert!(ok && said.contains("**Rules**") && said.contains("architura try") && !said.contains("<!--"), "{said}");

    let mut app = App::start(&["--home", home.to_str().unwrap()]);
    let code = app.printed("#setup=").rsplit('=').next().unwrap().to_string();
    assert_eq!(app.post("/api/setup", &format!(r#"{{"user":"a","password":"long enough","code":"{code}"}}"#)).0, 200);
    wait("reading", || app.requests("/s/shop/api/state") == 5);
    // the project changes its config: in effect without a restart
    std::thread::sleep(Duration::from_millis(1100)); // a file system that keeps whole seconds
    std::fs::write(&own, "name = 'Shop'\n[[logs]]\nfrom = 'api.log'\nas = 'api'\n[[rules]]\nmatch = '/items/3'\nskip = true\n").unwrap();
    wait("the new rule", || app.requests("/s/shop/api/state") == 4);
    // systems added and removed in the terminal while it runs
    let names = |app: &App| app.get("/api/systems").1.get("systems").unwrap().arr().iter().filter_map(|s| s.get("id").and_then(Json::str).map(String::from)).collect::<Vec<_>>();
    assert!(run(&["add", "other", "shop/api.log"]).0);
    wait("the new system", || names(&app) == ["other", "shop"]);
    assert!(run(&["remove", "other"]).0);
    wait("the removed system", || names(&app) == ["shop"]);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
