//! What to read and how to show it: `architura.toml`.

use crate::adapter::Adapter;
use crate::json::{Json, object};
use crate::limits::Limit;
use crate::regex::Regex;
use crate::understand::Rule;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Where logs are. The way to read them follows from the place; there is nothing to choose.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// A path. Checked for new lines five times a second.
    File(PathBuf),
    /// `docker:api`, one container
    Docker(String),
    /// `compose:shop`, every container of a Docker Compose project
    Compose(String),
    /// `run:...`, also what `k8s:`, `journal:` and `ssh:` stand for: a program that keeps printing lines
    Run(String),
    /// `loki:http://...`, asked once a second
    Loki(String),
    /// `elastic:http://...`, also OpenSearch, asked once a second
    Elastic(String),
}

/// One source of logs.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// As it was written, with the whole path of a file.
    pub from: String,
    /// Where the lines come from.
    pub place: Place,
    /// The name of the service that writes there.
    pub name: Option<String>,
    /// For Loki. Default: everything.
    pub query: Option<String>,
    /// For Elasticsearch. Default: `logs-*`.
    pub index: Option<String>,
    /// Sent along when a log store is asked.
    pub headers: Vec<(String, String)>,
}

/// One word for the shell of this machine, whatever is in it. It cannot become an option of the program.
fn quoted(text: &str) -> Result<String, String> {
    quoted_for(text, cfg!(windows))
}
fn quoted_for(text: &str, windows: bool) -> Result<String, String> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_./:@=+,".contains(c);
    if text.starts_with('-') || text.is_empty() {
        return Err(format!("\"{text}\" names no place"));
    }
    if text.chars().all(safe) {
        return Ok(text.into());
    }
    // cmd has no safe way to write these inside of quotes
    if text.contains(char::is_control) || windows && (text.contains(['"', '%']) || text.ends_with('\\')) {
        return Err(format!("\"{text}\" has characters that cannot be used here"));
    }
    Ok(if windows { format!("\"{text}\"") } else { format!("'{}'", text.replace('\'', r"'\''")) })
}

impl Source {
    /// `app.log`, `docker:api`, `compose:shop`, `k8s:deploy/shop`, `journal:nginx`, `ssh:host:/var/log/app.log`,
    /// `loki:http://host:3100`, `elastic:http://host:9200` or `run:command`. Paths are relative to `dir`.
    pub fn parse(text: &str, dir: &Path) -> Result<Source, String> {
        let (word, rest) = text.split_once(':').unwrap_or(("", text));
        let rest = rest.trim();
        let mut name = None;
        let mut named = |n: &str| name = Some(n.rsplit(['/', ':']).next().unwrap_or(n).to_string());
        let place = match word {
            "docker" => Place::Docker(rest.into()),
            "compose" => Place::Compose(rest.into()),
            "run" => {
                named(rest.split_whitespace().next().unwrap_or(""));
                Place::Run(rest.into())
            }
            "k8s" => {
                // k8s:namespace:deploy/shop
                let (space, what) = rest.split_once(':').map_or(("", rest), |(n, w)| (n, w));
                named(what);
                let space = if space.is_empty() { String::new() } else { format!(" -n {}", quoted(space)?) };
                Place::Run(format!("kubectl logs -f --tail=0 --all-containers --max-log-requests=50{space} {}", quoted(what)?))
            }
            "journal" => {
                named(rest.trim_end_matches(".service"));
                Place::Run(format!("journalctl -f -n 0 -o cat -u {}", quoted(rest)?))
            }
            "ssh" => {
                let (host, path) = rest.split_once(':').filter(|(h, p)| !h.is_empty() && !p.is_empty()).ok_or("ssh wants ssh:host:/path/to/app.log")?;
                named(path.trim_end_matches(".log"));
                Place::Run(format!("ssh -o BatchMode=yes {} {}", quoted(host)?, quoted(&format!("tail -n 0 -F {}", quoted_for(path, false)?))?))
            }
            "loki" | "elastic" => {
                if crate::http::Url::parse(rest).is_none() {
                    return Err(format!("{word} wants an address, such as {word}:http://localhost:3100"));
                }
                let url = rest.trim_end_matches('/').to_string();
                if word == "loki" { Place::Loki(url) } else { Place::Elastic(url) }
            }
            _ => Place::File(dir.join(text)),
        };
        if rest.is_empty() {
            return Err(format!("\"{text}\" names no place"));
        }
        let from = if let Place::File(p) = &place { p.display().to_string() } else { text.into() };
        Ok(Source { from, place, name, query: None, index: None, headers: vec![] })
    }
}

/// A small HTTP proxy in front of a service that logs nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct Proxy {
    /// The port to open on this machine.
    pub listen: u16,
    /// `http://host:port`
    pub to: String,
    /// The service behind it.
    pub name: Option<String>,
}

impl Proxy {
    /// `8080=http://localhost:3000`
    pub fn parse(text: &str) -> Result<Proxy, String> {
        let wrong = || format!("\"{text}\" is not <port>=<address>, such as 8080=http://localhost:3000");
        let (port, to) = text.split_once('=').ok_or_else(wrong)?;
        Proxy { listen: port.parse().map_err(|_| wrong())?, to: to.into(), name: None }.checked()
    }
    fn checked(self) -> Result<Proxy, String> {
        match crate::http::Url::parse(&self.to) {
            Some(u) if !u.secure => Ok(self),
            Some(_) => Err(format!("{}: a proxy can only pass requests on to http:// addresses", self.to)),
            None => Err(format!("\"{}\" is not an address", self.to)),
        }
    }
}

/// One system: everything that can be set. `Config::default()` reads nothing and takes what is sent.
pub struct Config {
    /// What the page calls the system.
    pub name: Option<String>,
    /// How much of the logs is read at the start.
    pub hours: f64,
    /// Where its logs are.
    pub logs: Vec<Source>,
    /// Proxies in front of services without logs.
    pub proxies: Vec<Proxy>,
    /// Turns lines into steps, for a format of your own.
    pub adapter: Option<Adapter>,
    /// Where past days and what was changed on the page are kept. Without a folder nothing is saved.
    pub folder: Option<PathBuf>,
    /// How many days are kept. 0 saves none.
    pub keep_days: u32,
    pub(crate) rules: Vec<Rule>,
    pub(crate) alias: HashMap<String, String>,
    pub(crate) routes: Vec<String>,
    pub(crate) nodes: Json,
    pub(crate) limits: HashMap<String, Limit>,
    /// The files it was read from: its own, and the one it names with `use`.
    pub(crate) files: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            name: None,
            hours: 24.0,
            logs: vec![],
            proxies: vec![],
            adapter: None,
            folder: None,
            keep_days: 30,
            rules: vec![],
            alias: HashMap::new(),
            routes: vec![],
            nodes: Json::Obj(vec![]),
            limits: HashMap::new(),
            files: vec![],
        }
    }
}

/// One table of the file. What nobody asked for is a mistake, and is said.
struct Table<'a> {
    at: String,
    list: Vec<(&'a str, &'a Json)>,
}
impl<'a> Table<'a> {
    fn new(at: impl Into<String>, v: &'a Json) -> Result<Table<'a>, String> {
        let at = at.into();
        match v {
            Json::Obj(l) => Ok(Table { at, list: l.iter().map(|(k, v)| (k.as_str(), v)).collect() }),
            _ => Err(format!("{at} is not a table")),
        }
    }
    fn take(&mut self, key: &str) -> Option<&'a Json> {
        let i = self.list.iter().position(|(k, _)| *k == key)?;
        Some(self.list.remove(i).1)
    }
    fn wrong(&self, key: &str, what: &str) -> String {
        format!("{}{key} {what}", if self.at.is_empty() { String::new() } else { format!("{}: ", self.at) })
    }
    /// A text. One that begins with `$` is taken from the environment.
    fn text(&mut self, key: &str) -> Result<Option<String>, String> {
        let Some(v) = self.take(key) else { return Ok(None) };
        let text = v.str().ok_or_else(|| self.wrong(key, "must be a text in quotes"))?;
        Ok(Some(text.into()))
    }
    fn number(&mut self, key: &str, from: f64, to: f64) -> Result<Option<f64>, String> {
        let Some(v) = self.take(key) else { return Ok(None) };
        v.num().filter(|n| (from..=to).contains(n)).map(Some).ok_or_else(|| self.wrong(key, &format!("must be a number from {from} to {to}")))
    }
    fn end(&self) -> Result<(), String> {
        self.list.first().map_or(Ok(()), |(k, _)| Err(self.wrong(k, "is not known")))
    }
}
/// `a/b/../c` is `a/c`, without asking the file system (which, on Windows, would give paths that not every program takes).
fn tidy(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}
fn from_env(text: String) -> Result<String, String> {
    match text.strip_prefix('$') {
        Some(name) => std::env::var(name).map_err(|_| format!("the environment has no {name}")),
        None => Ok(text),
    }
}
fn tables<'a>(v: Option<&'a Json>, name: &str) -> Result<Vec<Table<'a>>, String> {
    let list = v.map_or(&[][..], Json::arr);
    if v.is_some() && list.is_empty() && !matches!(v, Some(Json::Arr(_))) {
        return Err(format!("write [[{name}]], with two brackets"));
    }
    list.iter().enumerate().map(|(i, t)| Table::new(format!("{name} {}", i + 1), t)).collect()
}

impl Config {
    /// Reads this too: a file, `docker:api`, `loki:http://...` and so on, as on the command line.
    pub fn with_logs(mut self, from: &str) -> Result<Config, String> {
        let dir = std::env::current_dir().map_err(|e| e.to_string())?;
        self.logs.push(Source::parse(from, &dir)?);
        Ok(self)
    }
    /// Asks this for every line first.
    pub fn with_adapter(mut self, adapter: Adapter) -> Config {
        self.adapter = Some(adapter);
        self
    }
    /// Keeps past days in this folder.
    pub fn with_folder(mut self, folder: impl Into<PathBuf>) -> Config {
        self.folder = Some(folder.into());
        self
    }
    /// Reads a config file. Past days are kept beside it.
    pub fn load(path: &Path) -> Result<Config, String> {
        Config::read(path, false)
    }
    fn read(path: &Path, named: bool) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let mut c = Config::parse_in(&text, dir, named).map_err(|e| format!("{}: {e}", path.display()))?;
        c.files.insert(0, path.into());
        Ok(c)
    }

    /// Reads the text of a config. Paths in it are relative to `dir`.
    ///
    /// `use = '../shop/architura.toml'` takes everything from that file, such as the one a project keeps beside its code.
    /// Then only `name`, `hours`, `keep_days` and `[[logs]]` may be added here.
    pub fn parse(text: &str, dir: &Path) -> Result<Config, String> {
        Config::parse_in(text, dir, false)
    }
    fn parse_in(text: &str, dir: &Path, named: bool) -> Result<Config, String> {
        let all = crate::toml::parse(text)?;
        let mut top = Table::new("", &all)?;
        let other = top.text("use")?;
        if named && other.is_some() {
            return Err("a file named by use cannot use another one".into());
        }
        let mut out = match &other {
            Some(file) => Config { folder: Some(dir.into()), ..Config::read(&tidy(&dir.join(file)), true)? },
            None => Config { folder: Some(dir.into()), ..Config::default() },
        };
        if let Some(name) = top.text("name")? {
            out.name = Some(name);
        }
        if let Some(n) = top.number("hours", 0.0, 1e6)? {
            out.hours = n;
        }
        if let Some(n) = top.number("keep_days", 0.0, 36_500.0)? {
            out.keep_days = n as u32;
        }
        let adapter = top.text("adapter")?;
        out.adapter = adapter.map(|command| Adapter::Program { command, dir: dir.into() }).or(out.adapter);
        if let Some(r) = top.take("routes") {
            out.routes = r.arr().iter().filter_map(Json::str).map(String::from).collect();
        }
        for mut t in tables(top.take("logs"), "logs")? {
            let from = t.text("from")?.ok_or_else(|| t.wrong("from", "is missing. It says where the logs are"))?;
            let mut s = Source::parse(&from, dir).map_err(|e| format!("{}: {e}", t.at))?;
            s.name = t.text("as")?.or(s.name);
            s.query = t.text("query")?;
            s.index = t.text("index")?;
            if let Some(h) = t.take("headers") {
                for (k, v) in h.obj() {
                    s.headers.push((k.clone(), from_env(v.text())?));
                }
            }
            if let Some(key) = t.text("api_key")? {
                s.headers.push(("authorization".into(), format!("ApiKey {}", from_env(key)?)));
            }
            if s.headers.iter().any(|(k, v)| format!("{k}{v}").contains(['\r', '\n'])) {
                return Err(t.wrong("headers", "must not have line breaks"));
            }
            t.end()?;
            out.logs.push(s);
        }
        if let Some(file) = other {
            // what is about how lines are read belongs in one place
            return top.end().map(|_| out).map_err(|e| format!("{e} here, beside use. Put it in {file}"));
        }
        for mut t in tables(top.take("proxies"), "proxies")? {
            let listen = t.number("listen", 0.0, 65535.0)?.ok_or_else(|| t.wrong("listen", "is missing"))? as u16;
            let to = t.text("to")?.ok_or_else(|| t.wrong("to", "is missing"))?;
            out.proxies.push(Proxy { listen, to, name: t.text("as")? }.checked()?);
            t.end()?;
        }
        for mut t in tables(top.take("rules"), "rules")? {
            let source = t.text("match")?.ok_or_else(|| t.wrong("match", "is missing"))?;
            let pattern = Regex::new(&source).map_err(|e| format!("{}: {e}", t.at))?;
            let skip = t.take("skip").and_then(Json::bool).unwrap_or(false);
            let from = t.text("from")?;
            let mut fixed = vec![];
            for key in ["block", "to", "name", "kind", "method", "path", "type", "error"] {
                fixed.extend(t.text(key)?.map(|v| (key.to_string(), v)));
            }
            match t.take("status") {
                Some(Json::Num(n)) if (100.0..600.0).contains(n) => fixed.push(("status".into(), n.to_string())),
                Some(_) => return Err(t.wrong("status", "must be an HTTP status, such as 402. For a failure without one: error = 'why'")),
                None => {}
            }
            t.end()?;
            out.rules.push(Rule { pattern, from, skip, fixed });
        }
        let empty = Json::Obj(vec![]);
        for (k, v) in Table::new("alias", top.take("alias").unwrap_or(&empty))?.list {
            out.alias.insert(k.into(), v.text());
        }
        for (k, v) in Table::new("limits", top.take("limits").unwrap_or(&empty))?.list {
            let l = Limit::from_json(v).ok_or_else(|| format!("limits.{k} wants good and bad in milliseconds, with bad above good"))?;
            out.limits.insert(k.into(), l);
        }
        let mut nodes = vec![];
        for (k, v) in Table::new("nodes", top.take("nodes").unwrap_or(&empty))?.list {
            let mut t = Table::new(format!("nodes.{k}"), v)?;
            let mut node = vec![];
            for key in ["name", "role"] {
                node.extend(t.text(key)?.map(|v| (key.to_string(), Json::Str(v))));
            }
            if let Some(at) = t.take("at") {
                let [Json::Num(x), Json::Num(y)] = at.arr() else { return Err(t.wrong("at", "must be [x, y]")) };
                node.push(("box".into(), Json::Arr([*x, *y, 180.0, 96.0].map(Json::Num).to_vec())));
            }
            t.end()?;
            nodes.push((k.to_string(), Json::Obj(node)));
        }
        out.nodes = Json::Obj(nodes);
        top.end()?;
        Ok(out)
    }
    pub(crate) fn map(&self) -> Json {
        object! { "nodes" => self.nodes.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(text: &str) -> Place {
        Source::parse(text, Path::new("/d")).unwrap().place
    }

    #[test]
    fn a_place_is_all_it_takes() {
        assert_eq!(place("logs/app.log"), Place::File("/d/logs/app.log".into()));
        assert_eq!(place("/var/log/a.log"), Place::File("/var/log/a.log".into()));
        assert_eq!(place("docker:api"), Place::Docker("api".into()));
        assert_eq!(place("k8s:prod:deploy/shop"), Place::Run("kubectl logs -f --tail=0 --all-containers --max-log-requests=50 -n prod deploy/shop".into()));
        let remote = if cfg!(windows) { r#"ssh -o BatchMode=yes me@web "tail -n 0 -F '/var/log/my app.log'""# } else { r"ssh -o BatchMode=yes me@web 'tail -n 0 -F '\''/var/log/my app.log'\'''" };
        assert_eq!(place("ssh:me@web:/var/log/my app.log"), Place::Run(remote.into()));
        assert_eq!(quoted_for("a;rm -rf /", false).unwrap(), "'a;rm -rf /'");
        assert_eq!(quoted_for("a & del b", true).unwrap(), "\"a & del b\"");
        assert!(["a\" & b", "a %PATH%", "a b\\", "a\nb"].iter().all(|t| quoted_for(t, true).is_err()));
        assert_eq!(place("loki:http://l:3100/"), Place::Loki("http://l:3100".into()));
        assert_eq!(Source::parse("k8s:deploy/shop", Path::new("")).unwrap().name.as_deref(), Some("shop"));
        for bad in ["docker:", "loki:l:3100", "ssh:web", "ssh:-oProxyCommand=x:/a", "k8s:--kubeconfig=x", "k8s:-x:pod", "journal:-x"] {
            assert!(Source::parse(bad, Path::new("")).is_err(), "{bad}");
        }
        assert!(Proxy::parse("8080=http://a:1").is_ok() && Proxy::parse("8080=https://a").is_err() && Proxy::parse("x=http://a").is_err());
    }

    #[test]
    fn a_project_keeps_its_own_file_and_a_rule_can_fix_the_status() {
        let dir = std::env::temp_dir().join(format!("architura-use-{}", std::process::id()));
        let (project, system) = (dir.join("shop"), dir.join("systems/shop"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&system).unwrap();
        let own = "name = 'Shop'\nadapter = 'python3 -u a.py'\n[[logs]]\nfrom = 'app.log'\n[[rules]]\nmatch = 'PAY declined'\nstatus = 402\nerror = 'declined'\n";
        std::fs::write(project.join("architura.toml"), own).unwrap();
        let pointer = system.join("architura.toml");
        std::fs::write(&pointer, "name = 'My shop'\nuse = '../../shop/architura.toml'\n[[logs]]\nfrom = 'docker:db'\n").unwrap();
        let c = Config::load(&pointer).unwrap();
        assert_eq!((c.name.as_deref(), c.logs.len(), c.folder.as_deref()), (Some("My shop"), 2, Some(system.as_path())));
        assert_eq!(c.logs[0].place, Place::File(project.join("app.log")));
        assert!(matches!(&c.adapter, Some(Adapter::Program { dir, .. }) if *dir == project));
        assert_eq!(c.files, [pointer.clone(), project.join("architura.toml")]);
        assert_eq!(c.rules[0].fixed, [("error".to_string(), "declined".to_string()), ("status".into(), "402".into())]);
        std::fs::write(&pointer, "use = '../../shop/architura.toml'\n[alias]\na = 'b'\n").unwrap();
        assert!(Config::load(&pointer).err().unwrap().contains("Put it in ../../shop/architura.toml"));
        std::fs::write(project.join("architura.toml"), "use = 'x.toml'\n").unwrap();
        std::fs::write(&pointer, "use = '../../shop/architura.toml'\n").unwrap();
        assert!(Config::load(&pointer).err().unwrap().contains("cannot use another"));
        assert!(Config::parse("[[rules]]\nmatch = 'x'\nstatus = 'error'", Path::new("")).err().unwrap().contains("error = 'why'"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_whole_file_and_its_mistakes() {
        let c = Config::parse(
            "name = 'S'\n[[logs]]\nfrom = 'a.log'\nas = 'a'\n[[rules]]\nmatch = 'PAY (?<ms>\\d+)'\nblock = 'pay'\n[alias]\n'localhost:1' = 'x'\n[limits.a]\ngood = 1\nbad = 2\n[nodes.a]\nname = 'A'\nat = [1, 2]\n",
            Path::new("/d"),
        )
        .unwrap();
        assert_eq!((c.logs[0].name.as_deref(), c.rules.len(), c.limits["a"].bad, c.folder), (Some("a"), 1, 2.0, Some("/d".into())));
        assert_eq!(c.nodes.to_string(), r#"{"a":{"name":"A","box":[1,2,180,96]}}"#);
        for (text, about) in [
            ("nmae = 'x'", "nmae"),
            ("[[logs]]\nfile = 'x'", "from"),
            ("[logs]\nfrom = 'x'", "[[logs]]"),
            ("[[rules]]\nmatch = '('", "rules 1"),
            ("[limits.a]\ngood = 5\nbad = 1", "limits.a"),
            ("hours = 'x'", "hours"),
            ("[[logs]]\nfrom='elastic:http://e'\napi_key='$NO_SUCH_KEY_HERE'", "NO_SUCH"),
        ] {
            let e = Config::parse(text, Path::new("")).err().unwrap();
            assert!(e.contains(about), "{text}: {e}");
        }
    }
}
