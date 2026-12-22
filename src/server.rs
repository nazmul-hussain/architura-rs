//! The web server: the first page with all systems, a page for each, the login, and the intake.
//! It listens on this machine only.
//!
//! ```text
//!   /                      the systems; create one, choose one
//!   /s/<system>/           its map, live or for a range of time
//!   /s/<system>/steps ...  where its programs and log tools send to
//! ```

use crate::adapter::lock;
use crate::config::{Config, Source};
use crate::connect::{self, Detected, config_text, logs_text};
use crate::db::Db;
use crate::http::{self, Head, answer};
use crate::json::{Json, object};
use crate::secret::{hex, random, sha256};
use crate::step::{self, Step};
use crate::system::System;
use crate::text::shipped;
use crate::{inflate, otlp, sources, time};
use std::collections::HashMap;
use std::io::{self, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const MAX_BODY: usize = 8 << 20;
const MAX_CONNECTIONS: usize = 500;
const SESSION: Duration = Duration::from_secs(12 * 3600);
const TRIES: u32 = 5;
const PAUSE: Duration = Duration::from_secs(30);
/// how often the folders of the systems are looked at
const WATCH: Duration = Duration::from_secs(1);

const FILES: [(&str, &str, &str); 8] = [
    ("home.html", "text/html", include_str!("../public/home.html")),
    ("home.js", "text/javascript", include_str!("../public/home.js")),
    ("login.js", "text/javascript", include_str!("../public/login.js")),
    ("index.html", "text/html", include_str!("../public/index.html")),
    ("app.js", "text/javascript", include_str!("../public/app.js")),
    ("layout.js", "text/javascript", include_str!("../public/layout.js")),
    ("player.js", "text/javascript", include_str!("../public/player.js")),
    ("style.css", "text/css", include_str!("../public/style.css")),
];

struct Entry {
    id: String,
    system: Result<Arc<System>, String>,
    /// the files of its config, and when they were changed
    files: Vec<(PathBuf, Option<SystemTime>)>,
    loaded: Instant,
}
fn changed(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}
struct Session {
    user: String,
    mark: String,
    until: Instant,
}
/// Where a home folder is used: accounts and saved systems.
struct Home {
    dir: PathBuf,
    users: Db,
    setup: String,
    sessions: Mutex<HashMap<String, Session>>,
    /// name -> wrong passwords, and since when
    wrong: Mutex<HashMap<String, (u32, Instant)>>,
    /// only one password is worked out at a time
    busy: Mutex<()>,
    /// only one change of the systems at a time
    changing: Mutex<()>,
}
struct Web {
    port: u16,
    home: Option<Home>,
    systems: Mutex<Vec<Entry>>,
    stop: AtomicBool,
    connections: AtomicUsize,
}

/// Who asks?
#[derive(PartialEq)]
enum Who {
    /// a known user, or nobody has to log in here
    Known(Option<String>),
    /// nobody yet: there is no account
    First,
    Stranger,
}

/// A running Architura.
///
/// ```no_run
/// let server = architura::Server::start(4780, None)?;
/// let shop = server.add("shop", architura::Config::default())?;
/// shop.add(architura::Step::new("request-1", "api", "GET /").ms(12.0));
/// println!("open {}", server.url());
/// # Ok::<(), String>(())
/// ```
pub struct Server(Arc<Web>);

/// A name as it stands in an address and as a folder: `My shop` -> `my-shop`
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.chars().take(40).collect();
    let out = out.trim_end_matches('-');
    if out.is_empty() { "system".into() } else { out.into() }
}

impl Server {
    /// Opens `port` on this machine; 0 takes a free one. With a `home` folder the systems in it are
    /// started, past days are kept, and the page needs an account.
    pub fn start(port: u16, home: Option<&Path>) -> Result<Server, String> {
        let door = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| if e.kind() == io::ErrorKind::AddrInUse { format!("Port {port} is in use. Choose another one with --port.") } else { format!("port {port}: {e}") })?;
        let port = door.local_addr().map_err(|e| e.to_string())?.port();
        let home = match home {
            None => None,
            Some(dir) => {
                let users = Db::new(dir, 0);
                users.users().map_err(|e| format!("{}: {e}", dir.display()))?;
                let setup = hex(&random().map_err(|e| e.to_string())?[..8]);
                Some(Home { dir: dir.into(), users, setup, sessions: Mutex::default(), wrong: Mutex::default(), busy: Mutex::default(), changing: Mutex::default() })
            }
        };
        let web = Arc::new(Web { port, home, systems: Mutex::default(), stop: AtomicBool::new(false), connections: AtomicUsize::new(0) });
        if let Some(h) = &web.home {
            for id in saved(&h.dir) {
                web.load(&id);
            }
            let me = web.clone();
            std::thread::spawn(move || {
                while !me.stop.load(Ordering::Relaxed) {
                    std::thread::sleep(WATCH);
                    me.look_for_changes();
                }
            });
        }
        let me = web.clone();
        std::thread::spawn(move || {
            for stream in door.incoming() {
                if me.stop.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(stream) = stream else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                if me.connections.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
                    me.connections.fetch_sub(1, Ordering::Relaxed);
                    continue;
                }
                let web = me.clone();
                std::thread::spawn(move || {
                    let _ = web.serve(&stream);
                    http::close(&stream);
                    web.connections.fetch_sub(1, Ordering::Relaxed);
                });
            }
        });
        Ok(Server(web))
    }

    /// The address of the first page.
    pub fn url(&self) -> String {
        format!("http://localhost:{}", self.0.port)
    }
    /// While there is no account: the address where the first one is made.
    pub fn setup_url(&self) -> Option<String> {
        let h = self.0.home.as_ref()?;
        h.users.users().is_ok_and(|u| u.is_empty()).then(|| format!("{}/#setup={}", self.url(), h.setup))
    }
    /// Starts a system that is not in the home folder. What it saves is up to [`Config::folder`].
    pub fn add(&self, name: &str, config: Config) -> Result<Arc<System>, String> {
        let id = self.0.free_id(name);
        let system = System::start(&id, Config { name: config.name.clone().or_else(|| Some(name.into())), ..config })?;
        lock(&self.0.systems).push(Entry { id, system: Ok(system.clone()), files: vec![], loaded: Instant::now() });
        Ok(system)
    }
    /// A running system by its id.
    pub fn system(&self, id: &str) -> Option<Arc<System>> {
        self.0.find(id)
    }
    /// The ids of all systems, and what keeps one from running.
    pub fn systems(&self) -> Vec<(String, Option<String>)> {
        lock(&self.0.systems).iter().map(|e| (e.id.clone(), e.system.as_ref().err().cloned())).collect()
    }
    /// Stops all systems, and saves what is not saved yet.
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.0.port)); // wakes the door
        for e in std::mem::take(&mut *lock(&self.0.systems)) {
            if let Ok(s) = e.system {
                s.stop();
            }
        }
    }
}

/// An answer that is not 200.
struct No(u16, String);
impl<T: Into<String>> std::convert::From<T> for No {
    fn from(text: T) -> No {
        No(400, text.into())
    }
}

fn text(v: &Json, key: &str) -> String {
    v.get(key).and_then(Json::str).unwrap_or("").trim().to_string()
}
fn read(body: &[u8]) -> Result<Json, String> {
    Json::parse(std::str::from_utf8(body).map_err(|_| "not UTF-8")?)
}

impl Web {
    fn find(&self, id: &str) -> Option<Arc<System>> {
        lock(&self.systems).iter().find(|e| e.id == id).and_then(|e| e.system.as_ref().ok().cloned())
    }
    /// The system for what was sent without naming one: the only one there is.
    fn only(&self) -> Option<Arc<System>> {
        let all = lock(&self.systems);
        if let [one] = &all[..] { one.system.as_ref().ok().cloned() } else { None }
    }
    fn free_id(&self, name: &str) -> String {
        let (base, all) = (slug(name), lock(&self.systems));
        let taken = |id: &str| all.iter().any(|e| e.id == id) || self.home.as_ref().is_some_and(|h| h.dir.join("systems").join(id).exists());
        (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|id| !taken(id)).unwrap_or(base)
    }
    /// Starts a system from its folder, in place of the one that runs.
    fn load(&self, id: &str) {
        let Some(h) = &self.home else { return };
        let old = {
            let mut all = lock(&self.systems);
            all.iter().position(|e| e.id == id).map(|i| all.remove(i))
        };
        let before = match old {
            Some(Entry { system: Ok(s), .. }) => {
                s.stop();
                None
            }
            Some(Entry { system: Err(e), .. }) => Some(e),
            None => None,
        };
        let path = h.dir.join("systems").join(id).join("architura.toml");
        let first = changed(&path);
        let config = Config::load(&path);
        let files = config.as_ref().map_or_else(|_| vec![path.clone()], |c| c.files.clone());
        let files = files.into_iter().enumerate().map(|(i, f)| (if i == 0 { first } else { changed(&f) }, f)).map(|(t, f)| (f, t)).collect();
        let system = config.and_then(|c| System::start(id, c));
        if let Err(e) = &system
            && before.as_ref() != Some(e)
        {
            eprintln!("{e}");
        }
        let mut all = lock(&self.systems);
        all.push(Entry { id: id.into(), system, files, loaded: Instant::now() });
        all.sort_by(|a, b| a.id.cmp(&b.id));
    }

    // -- accounts -------------------------------------------------------------------------------------

    fn cookie(&self) -> String {
        format!("architura-{}", self.port) // cookies do not know ports
    }
    fn token<'a>(&self, head: &'a Head) -> Option<&'a str> {
        let name = self.cookie();
        head.get("cookie")?.split(';').find_map(|c| c.trim().split_once('=').filter(|(k, _)| *k == name)).map(|(_, v)| v)
    }
    fn who(&self, head: &Head) -> Result<Who, No> {
        let Some(h) = &self.home else { return Ok(Who::Known(None)) };
        let users = h.users.users().map_err(|e| No(500, format!("the accounts cannot be read: {e}")))?;
        if users.is_empty() {
            return Ok(Who::First);
        }
        let Some(token) = self.token(head) else { return Ok(Who::Stranger) };
        let mut all = lock(&h.sessions);
        all.retain(|_, s| s.until > Instant::now());
        // only a hash of the token is kept; and a new password ends the sessions of the old one
        let session = all.get(&hex(&sha256(token.as_bytes()))).filter(|s| h.users.mark(&s.user).as_ref() == Some(&s.mark));
        Ok(session.map_or(Who::Stranger, |s| Who::Known(Some(s.user.clone()))))
    }
    fn open_session(&self, h: &Home, user: &str, mark: String) -> Result<String, No> {
        let token = hex(&random().map_err(|e| No(500, e.to_string()))?);
        lock(&h.sessions).insert(hex(&sha256(token.as_bytes())), Session { user: user.into(), mark, until: Instant::now() + SESSION });
        Ok(format!("set-cookie: {}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}\r\n", self.cookie(), SESSION.as_secs()))
    }
    /// Counts tries for a name. Too many, and it has to wait.
    fn may_try(h: &Home, name: &str) -> Result<(), No> {
        let mut all = lock(&h.wrong);
        all.retain(|_, (_, at)| at.elapsed() < PAUSE);
        if all.len() > 1000 || all.get(name).is_some_and(|(n, _)| *n >= TRIES) {
            return Err(No(429, "Too many tries. Wait half a minute.".into()));
        }
        let e = all.entry(name.into()).or_insert((0, Instant::now()));
        *e = (e.0 + 1, Instant::now());
        Ok(())
    }
    /// Gives the header that sets the session.
    fn login(&self, v: &Json, first: bool) -> Result<String, No> {
        let h = self.home.as_ref().ok_or("there are no accounts here")?;
        let (user, password) = (text(v, "user"), v.get("password").and_then(Json::str).unwrap_or(""));
        let _one = lock(&h.busy);
        Web::may_try(h, if first { "" } else { &user })?;
        if first {
            if !h.users.users().map_err(|e| No(500, e.to_string()))?.is_empty() {
                return Err(No(403, "There is an account already. Log in.".into()));
            }
            if !crate::secret::same(text(v, "code").as_bytes(), h.setup.as_bytes()) {
                return Err(No(403, "Open the address that Architura printed when it started.".into()));
            }
            h.users.set_user(&user, password)?;
        }
        let mark = h.users.check(&user, password).ok_or_else(|| No(401, "That name and password do not fit.".into()))?;
        lock(&h.wrong).remove(if first { "" } else { &user });
        self.open_session(h, &user, mark)
    }

    // -- systems --------------------------------------------------------------------------------------

    /// What a page may name. A command could do anything on this machine, so that takes a terminal.
    fn sources(list: &[Json]) -> Result<Vec<Source>, No> {
        let mut out = vec![];
        for s in list {
            let from = text(s, "from");
            if from.is_empty() {
                continue;
            }
            if from.starts_with("run:") {
                return Err("A command can only be set in the config or with: architura add".into());
            }
            let named = Some(text(s, "as")).filter(|n| !n.is_empty());
            if !from.contains(':') && !Path::new(&from).is_absolute() {
                return Err(format!("{from}: write the whole path of the file, from the root").into());
            }
            let mut one = Source::parse(&from, Path::new("/"))?;
            one.name = named.or(one.name);
            out.push(one);
        }
        Ok(out)
    }
    fn create(&self, v: &Json) -> Result<Json, No> {
        let h = self.home.as_ref().ok_or("systems cannot be saved here: Architura was started for one look only")?;
        let name = text(v, "name");
        if name.is_empty() || name.chars().count() > 60 {
            return Err("Give it a name of up to 60 characters".into());
        }
        let logs = Web::sources(v.get("logs").map_or(&[][..], Json::arr))?;
        let _one = lock(&h.changing);
        let id = self.free_id(&name);
        let report = create(&h.dir, &id, &name, logs)?;
        self.load(&id);
        Ok(object! { "id" => id, "report" => report })
    }
    fn folder(&self, v: &Json) -> Result<(String, &Home, PathBuf), No> {
        let id = text(v, "id");
        let h = self.home.as_ref().ok_or("this system is not saved")?;
        let known = lock(&self.systems).iter().any(|e| e.id == id);
        let dir = h.dir.join("systems").join(&id);
        if known && dir.is_dir() { Ok((id, h, dir)) } else { Err(No(404, "no such system".into())) }
    }
    fn add_logs(&self, v: &Json) -> Result<Json, No> {
        let (id, h, dir) = self.folder(v)?;
        let logs = Web::sources(v.get("logs").map_or(&[][..], Json::arr))?;
        let _one = lock(&h.changing);
        let path = dir.join("architura.toml");
        let mut all = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        for l in &logs {
            all += &format!("\n{}", logs_text(l));
        }
        Config::parse(&all, &dir)?; // never replaced by one that does not work
        std::fs::write(&path, all).map_err(|e| e.to_string())?;
        self.load(&id);
        Ok(object! { "id" => id })
    }
    /// Stops it and puts its folder aside. Nothing is deleted.
    fn remove(&self, v: &Json) -> Result<Json, No> {
        let (id, h, dir) = self.folder(v)?;
        let _one = lock(&h.changing);
        let entry = {
            let mut all = lock(&self.systems);
            all.iter().position(|e| e.id == id).map(|i| all.remove(i))
        };
        if let Some(Entry { system: Ok(s), .. }) = entry {
            s.stop();
        }
        Ok(object! { "kept" => put_aside(&h.dir, &id, &dir)? })
    }
    /// Systems that were added or removed in the terminal meanwhile, and configs that were changed:
    /// a change is in effect within a second, without a restart.
    fn look_for_changes(&self) {
        let Some(h) = &self.home else { return };
        let Ok(_one) = h.changing.try_lock() else { return };
        let ids = saved(&h.dir);
        let gone: Vec<Entry> = {
            let mut all = lock(&self.systems);
            let (gone, kept) = std::mem::take(&mut *all).into_iter().partition(|e| !e.files.is_empty() && !ids.contains(&e.id)); // not those added by the program itself
            *all = kept;
            gone
        };
        for e in gone {
            if let Ok(s) = e.system {
                s.stop();
            }
        }
        for id in ids {
            let due = match lock(&self.systems).iter().find(|e| e.id == id) {
                None => true,
                Some(e) => e.files.iter().any(|(f, t)| changed(f) != *t) || (e.system.is_err() && e.loaded.elapsed() > 3 * WATCH),
            };
            if due {
                self.load(&id);
            }
        }
    }
    fn list(&self) -> Json {
        self.look_for_changes();
        let all = lock(&self.systems);
        let one = |e: &Entry| match &e.system {
            Ok(s) => s.brief(),
            Err(why) => object! { "id" => &e.id, "name" => &e.id, "error" => why },
        };
        object! { "systems" => all.iter().map(one).collect::<Vec<_>>(), "home" => self.home.is_some() }
    }

    // -- requests -------------------------------------------------------------------------------------

    fn serve(&self, stream: &TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        stream.set_nodelay(true)?;
        let (mut from, mut to) = (BufReader::new(stream), stream);
        while !self.stop.load(Ordering::Relaxed) {
            let Some(head) = Head::read(&mut from)? else { return Ok(()) };
            // only this machine and its containers: a web page elsewhere cannot reach it by a DNS trick
            let host = head.get("host").unwrap_or("");
            let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
            if !["localhost", "127.0.0.1", "[::1]", "host.docker.internal"].contains(&host) {
                return answer(&mut to, 403, "text/plain", "", b"", false);
            }
            let keep = head.first[2] == "HTTP/1.1" && !head.get("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
            if head.get("expect").is_some() {
                to.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            }
            let body = match http::body(&head, &mut from, MAX_BODY) {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::FileTooLarge => return answer(&mut to, 413, "application/json", "", b"{\"error\":\"too large\"}", false),
                Err(e) => return Err(e),
            };
            let path = head.first[1].split('?').next().unwrap_or("").to_string();
            if head.first[0] == "GET"
                && let Some(id) = path.strip_prefix("/s/").and_then(|p| p.strip_suffix("/api/events"))
                && let Some(system) = self.find(id)
                && matches!(self.who(&head), Ok(Who::Known(_)))
            {
                return self.events(&head, &system, to);
            }
            let (code, kind, more, data) = self.respond(&head, &path, body);
            answer(&mut to, code, kind, &more, &data, keep)?;
            if !keep {
                break;
            }
        }
        Ok(())
    }

    /// Keeps the answer open and sends what happens.
    fn events(&self, head: &Head, system: &System, mut to: &TcpStream) -> io::Result<()> {
        to.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-store\r\nconnection: close\r\n\r\n")?;
        let (news, mut checked) = (system.subscribe(), Instant::now());
        loop {
            match news.recv_timeout(Duration::from_secs(6)) {
                Ok(text) => to.write_all(text.as_bytes())?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            // a login that ended ends this too
            if checked.elapsed() > Duration::from_secs(5) {
                checked = Instant::now();
                if !matches!(self.who(head), Ok(Who::Known(_))) {
                    return Ok(());
                }
                to.write_all(format!("event: ping\ndata: {}\n\n", time::now()).as_bytes())?;
            }
        }
    }

    fn respond(&self, head: &Head, path: &str, body: Vec<u8>) -> (u16, &'static str, String, Vec<u8>) {
        const JSON: &str = "application/json";
        let error = |No(code, why): No| (code, JSON, String::new(), object! { "error" => why }.to_string().into_bytes());
        let is_post = match head.first[0].as_str() {
            "GET" => false,
            "POST" => true,
            _ => return error(No(404, "not found".into())),
        };
        let (system, rest) = match path.strip_prefix("/s/") {
            Some(p) => {
                let Some((id, rest)) = p.split_once('/') else {
                    return (302, "text/plain", format!("location: {path}/\r\n").replace("//", "/"), vec![]);
                };
                (Some(id), rest)
            }
            None => (None, path.trim_start_matches('/')),
        };
        if !is_post {
            let file = match (rest, system) {
                ("", None) => "home.html",
                ("", Some(_)) => "index.html",
                (r, _) => r,
            };
            if let Some((_, kind, text)) = FILES.iter().find(|(n, ..)| *n == file) {
                let safe = "content-security-policy: default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'\r\nreferrer-policy: no-referrer\r\n";
                let kind = match *kind {
                    "text/html" => "text/html; charset=utf-8",
                    "text/css" => "text/css; charset=utf-8",
                    _ => "text/javascript; charset=utf-8",
                };
                return (200, kind, safe.into(), text.as_bytes().to_vec());
            }
        }
        let kind = head.get("content-type").unwrap_or("");
        // these types make a browser ask first, so no web page can post here
        if is_post && !["json", "x-protobuf", "x-ndjson", "x-json-stream"].iter().any(|t| kind.strip_prefix("application/").is_some_and(|k| k.split(';').next().unwrap_or("").trim() == *t)) {
            return error(No(415, "send application/json".into()));
        }
        let body = if head.get("content-encoding") == Some("gzip") {
            match inflate::gunzip(&body, 4 * MAX_BODY) {
                Some(b) => b,
                None => return error("not gzip, or too large".into()),
            }
        } else {
            body
        };
        let mut cookie = String::new();
        let done = match system {
            None if is_post && ["api/login", "api/setup", "api/logout"].contains(&rest) => match rest {
                "api/logout" => {
                    if let (Some(h), Some(t)) = (&self.home, self.token(head)) {
                        lock(&h.sessions).remove(&hex(&sha256(t.as_bytes())));
                    }
                    cookie = format!("set-cookie: {}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0\r\n", self.cookie());
                    Ok(object! { "ok" => true })
                }
                _ => read(&body).map_err(No::from).and_then(|v| self.login(&v, rest == "api/setup")).map(|c| {
                    cookie = c;
                    object! { "ok" => true }
                }),
            },
            None if !is_post && rest == "api/session" => self.who(head).map(|w| match w {
                Who::Known(user) => object! { "in" => true, "user" => user },
                Who::First => object! { "in" => false, "first" => true },
                Who::Stranger => object! { "in" => false },
            }),
            _ => self.answer(head, system, rest, is_post, &body, kind),
        };
        match done {
            Ok(v) => (200, JSON, cookie, v.to_string().into_bytes()),
            Err(no) => error(no),
        }
    }

    fn answer(&self, head: &Head, system: Option<&str>, rest: &str, is_post: bool, body: &[u8], kind: &str) -> Result<Json, No> {
        let intake = is_post && ["steps", "logs", "v1/traces", "v1/logs", "api/v2/spans", "loki/api/v1/push"].contains(&rest);
        // the clients ask how long to hold; they and the log tools have no account
        if intake || (!is_post && rest == "api/brake") {
            let s = match system {
                Some(id) => self.find(id).ok_or_else(|| No(404, "no such system".into()))?,
                None => self.only().ok_or_else(|| No(404, "Say which system: /s/<system>/steps. The first page shows the address of each.".into()))?,
            };
            return if intake { Ok(take_in(&s, rest, body, kind.contains("json"))?) } else { Ok(s.hold()) };
        }
        if !matches!(self.who(head)?, Who::Known(_)) {
            return Err(No(401, "log in first".into()));
        }
        let lost = || No(404, "not found".into());
        match (system, is_post) {
            (None, false) if rest == "api/systems" => Ok(self.list()),
            (None, true) => {
                let v = read(body)?;
                match rest {
                    "api/systems" => self.create(&v),
                    "api/systems/logs" => self.add_logs(&v),
                    "api/systems/remove" => self.remove(&v),
                    _ => Err(lost()),
                }
            }
            (Some(id), _) => {
                let s = self.find(id).ok_or_else(|| {
                    let why = lock(&self.systems).iter().find(|e| e.id == id).and_then(|e| e.system.as_ref().err().cloned());
                    No(404, why.unwrap_or_else(|| "no such system".into()))
                })?;
                match (rest, is_post) {
                    ("api/state", false) => {
                        let number = |k: &str| http::query(&head.first[1], k).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite());
                        let range = match (number("from"), number("to")) {
                            (Some(a), Some(b)) if b > a => Some((a, b)),
                            (None, None) => None,
                            _ => return Err("from and to are milliseconds since 1970, and to is later".into()),
                        };
                        Ok(s.state(range)?)
                    }
                    ("api/brake", true) => Ok(s.set_hold(&read(body)?)?),
                    ("api/look", true) => Ok(s.set_look(&read(body)?)?),
                    _ => Err(lost()),
                }
            }
            _ => Err(lost()),
        }
    }
}

/// Steps, spans and lines that programs and log tools send.
fn take_in(s: &System, what: &str, body: &[u8], is_json: bool) -> Result<Json, String> {
    let empty = Json::Obj(vec![]);
    match what {
        "steps" => {
            let v = read(body)?;
            let list = if let Json::Arr(a) = &v { &a[..] } else { std::slice::from_ref(&v) };
            let (mut accepted, mut rejected) = (0usize, vec![]);
            for (index, e) in list.iter().enumerate() {
                // the standard format is checked; the clients send more than it has
                let checked = e.get("architura").or_else(|| e.get("v").map(|_| e));
                let mut errors = checked.map_or(vec![], step::validate);
                let mut one = Step::from_json(checked.unwrap_or(e));
                if checked.is_some() {
                    if one.block.is_empty() && one.event != step::Event::End {
                        errors.push("\"block\" is missing".into());
                    }
                    one = one.complete(None);
                }
                if errors.is_empty() && s.add(one) {
                    accepted += 1;
                } else if rejected.len() < 20 {
                    if errors.is_empty() {
                        errors.push("trace, step and block are needed".into());
                    }
                    rejected.push(object! { "index" => index, "errors" => errors });
                }
            }
            let mut out = vec![("accepted".to_string(), Json::from(accepted))];
            if !rejected.is_empty() {
                out.push(("rejected".into(), rejected.into()));
            }
            Ok(Json::Obj(out))
        }
        "v1/traces" => {
            otlp::traces(body, is_json)?.into_iter().for_each(|x| {
                s.add(x);
            });
            Ok(empty)
        }
        "v1/logs" => {
            otlp::logs(body, is_json)?.into_iter().for_each(|l| s.push(l));
            Ok(empty)
        }
        "api/v2/spans" => {
            otlp::zipkin(body)?.into_iter().for_each(|x| {
                s.add(x);
            });
            Ok(empty)
        }
        "loki/api/v1/push" => {
            let (v, mut lines) = (read(body)?, vec![]);
            v.get("streams").map_or(&[][..], Json::arr).iter().for_each(|r| sources::loki_stream(r, "logs", &mut lines));
            lines.into_iter().for_each(|l| s.push(l));
            Ok(empty)
        }
        _ => {
            // one JSON object, a list, one object per line, or plain text
            let all = String::from_utf8_lossy(body);
            let list = match Json::parse(all.trim()) {
                Ok(Json::Arr(a)) => a,
                Ok(one) => vec![one],
                Err(_) => all.lines().filter(|l| !l.trim().is_empty()).map(|l| Json::parse(l).unwrap_or_else(|_| l.into())).collect(),
            };
            for l in &list {
                s.push(if let Some(t) = l.str() { shipped(None, Some(t), None, None) } else { shipped(None, None, Some(l), None) });
            }
            Ok(object! { "accepted" => list.len() })
        }
    }
}

/// The ids of the systems in a home folder.
pub(crate) fn saved(home: &Path) -> Vec<String> {
    let mut all: Vec<String> = std::fs::read_dir(home.join("systems"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("architura.toml").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| slug(n) == *n)
        .collect();
    all.sort();
    all
}
/// Looks at the logs and writes the folder of a new system. Gives what it found, in words.
pub(crate) fn create(home: &Path, id: &str, name: &str, logs: Vec<Source>) -> Result<String, String> {
    let found = Detected::of(logs);
    let study = (!found.logs.is_empty()).then(|| connect::study(&found));
    let text = config_text(name, &found.logs, study.as_ref());
    write_system(home, id, &text)?;
    Ok(study.filter(|s| !s.is_empty()).map_or_else(String::new, |s| s.report()))
}
/// Writes a config into a new folder. It is never written over another one.
pub(crate) fn write_system(home: &Path, id: &str, text: &str) -> Result<PathBuf, String> {
    let dir = home.join("systems").join(id);
    Config::parse(text, &dir)?;
    crate::db::folder(&home.join("systems")).map_err(|e| e.to_string())?;
    std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("architura.toml");
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}
/// A free name for a new system in a home folder.
pub(crate) fn new_id(home: &Path, name: &str) -> String {
    let base = slug(name);
    (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|id| !home.join("systems").join(id).exists()).unwrap_or(base)
}
pub(crate) fn put_aside(home: &Path, id: &str, dir: &Path) -> Result<String, String> {
    crate::db::folder(&home.join("removed")).map_err(|e| e.to_string())?;
    let to = home.join("removed").join(format!("{id}-{}", time::now() as u64));
    std::fs::rename(dir, &to).map_err(|e| e.to_string())?;
    Ok(to.display().to_string())
}
