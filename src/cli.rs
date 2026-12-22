//! The `architura` command.

use crate::config::{Config, Proxy, Source};
use crate::connect::{self, Detected, config_text};
use crate::db::Db;
use crate::json::{Json, object};
use crate::server::{Server, new_id, put_aside, saved, write_system};
use crate::{demo, step};
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const HELP: &str = "Architura: a live view of any system's architecture, drawn from its logs.

  architura                          open your systems on http://localhost:4780
  architura connect                  look at the system in this folder and add it
  architura add <name> <logs>...     add a system by saying where its logs are
  architura add <name> <file.toml>   add a system whose config the project keeps
  architura list                     your systems
  architura remove <id>              stop reading a system; its folder is put aside
  architura user add <name>          an account for the page (also: user list, user remove <name>)

  architura <logs>...                a quick look; nothing is saved
  some-program | architura -         a quick look at piped lines
  architura try <id or file.toml>    read the logs once and print the requests found, to check
  architura check <file>             is this log in the standard format? (- for piped lines)
  architura guide                    how to connect a system, for people and AI tools
  architura demo                     a small shop to look at
  architura demo openstack           the shop, and real logs of a cloud (downloads 0.6 MB)

Where logs are:
  /var/log/app.log                   a file
  docker:api   compose:my-shop       a container, or a whole Docker Compose project
  k8s:deploy/shop   k8s:prod:deploy/shop
  journal:nginx                      a systemd unit
  ssh:user@server:/var/log/app.log   a file on another machine
  loki:http://localhost:3100   elastic:http://localhost:9200
  \"run:any command that keeps printing lines\"

  --port 4780    --home ~/.architura (or ARCHITURA_HOME)    --hours 24 (how far to read back; quick look)
  --name <name>  --yes (do not ask)  --json (findings as JSON)    with connect and add
  --proxy 8080=http://localhost:3000                              a quick look at a service without logs
  --file <copy of the sample>                                     with demo openstack
";

#[derive(Default)]
struct Options {
    words: Vec<String>,
    port: Option<u16>,
    home: Option<PathBuf>,
    hours: Option<f64>,
    name: Option<String>,
    file: Option<PathBuf>,
    proxies: Vec<Proxy>,
    yes: bool,
    json: bool,
    help: bool,
    version: bool,
}

fn options(args: Vec<String>) -> Result<Options, String> {
    let mut out = Options::default();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        let (key, own) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut value = || own.clone().or_else(|| args.next()).ok_or_else(|| format!("{key} wants a value"));
        match key.as_str() {
            "--port" => out.port = Some(value()?.parse().map_err(|_| "--port wants a number")?),
            "--home" => out.home = Some(value()?.into()),
            "--hours" => out.hours = Some(value()?.parse().ok().filter(|h| *h >= 0.0).ok_or("--hours wants a number")?),
            "--name" => out.name = Some(value()?),
            "--file" => out.file = Some(value()?.into()),
            "--proxy" => out.proxies.push(Proxy::parse(&value()?)?),
            "--yes" | "-y" => out.yes = true,
            "--json" => out.json = true,
            "--help" | "-h" => out.help = true,
            "--version" | "-V" => out.version = true,
            k if k.starts_with('-') && k != "-" => return Err(format!("{k} is not known. See: architura help")),
            _ => out.words.push(a),
        }
    }
    Ok(out)
}

fn here() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|e| e.to_string())
}
fn home(o: &Options) -> Result<PathBuf, String> {
    let dir = o
        .home
        .clone()
        .or_else(|| std::env::var_os("ARCHITURA_HOME").map(PathBuf::from))
        .or_else(|| Some(std::env::home_dir()?.join(".architura")))
        .ok_or("Where should systems be kept? Say it with --home <folder>")?;
    Ok(here()?.join(dir))
}
fn places(words: &[String]) -> Result<Vec<Source>, String> {
    let dir = here()?;
    words.iter().map(|w| Source::parse(w, &dir)).collect()
}
fn line() -> String {
    let mut text = String::new();
    let _ = std::io::stdin().lock().read_line(&mut text);
    text.trim_end_matches(['\n', '\r']).to_string()
}
fn question(text: &str) -> String {
    print!("{text}");
    let _ = std::io::stdout().flush();
    line()
}
/// Reads a password without showing it.
fn password(text: &str) -> String {
    let echo = |on: bool| Command::new("stty").arg(if on { "echo" } else { "-echo" }).stdin(Stdio::inherit()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if !std::io::stdin().is_terminal() {
        return line();
    }
    let hidden = echo(false);
    let out = question(text);
    if hidden {
        echo(true);
        println!();
    }
    out
}

/// Runs the command line. The words after the name of the program go in.
pub fn run(args: Vec<String>) -> ExitCode {
    match options(args).and_then(command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn command(o: Options) -> Result<ExitCode, String> {
    if o.version {
        println!("architura {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }
    if o.help {
        print!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let words: Vec<&str> = o.words.iter().map(String::as_str).collect();
    match &words[..] {
        ["help"] => print!("{HELP}"),
        ["version"] => println!("architura {}", env!("CARGO_PKG_VERSION")),
        [] if o.proxies.is_empty() => return serve(&o),
        ["connect"] => return connect(&o),
        ["add", name, file] if file.ends_with(".toml") => return keep(&o, Some(name), Path::new(file)),
        ["add", name, ..] => {
            let logs = places(&o.words[2..])?;
            return save(&o, name, Detected::of(logs), true);
        }
        ["add"] => return Err("What is it called, and where are its logs? architura add my-shop /var/log/shop.log".into()),
        ["list"] => {
            let home = home(&o)?;
            for id in saved(&home) {
                let c = Config::load(&home.join("systems").join(&id).join("architura.toml"));
                let about = c.map_or_else(|e| e, |c| format!("{}  {}", c.name.unwrap_or_default(), c.logs.iter().map(|l| l.from.as_str()).collect::<Vec<_>>().join(", ")));
                println!("{id:24}{about}");
            }
        }
        ["remove", id] => {
            let home = home(&o)?;
            if !saved(&home).iter().any(|s| s == id) {
                return Err(unknown(&home, id));
            }
            println!("Its folder is now {}", put_aside(&home, id, &home.join("systems").join(id))?);
        }
        ["user", rest @ ..] => return user(&o, rest),
        ["check", from] => return check(from, o.json),
        ["try", what] => return try_it(&o, what),
        ["try"] => return Err("Which system? architura try my-shop, or: architura try architura.toml".into()),
        ["guide"] => print!("{}", guide()),
        ["check"] => return Err("Which log? architura check app.log, or: my-app | architura check -".into()),
        ["demo"] => return look(&o, Some(false)),
        ["demo", "openstack"] => return look(&o, Some(true)),
        ["demo", other] => return Err(format!("There is no demo {other}. There is \"demo\" and \"demo openstack\".")),
        _ => return look(&o, None),
    }
    Ok(ExitCode::SUCCESS)
}

fn user(o: &Options, words: &[&str]) -> Result<ExitCode, String> {
    let db = Db::new(home(o)?, 0);
    let all = db.users().map_err(|e| e.to_string())?;
    match words {
        ["list"] => all.iter().for_each(|u| println!("{u}")),
        ["add", name] => {
            let known = all.iter().any(|u| u == name);
            let one = password(&format!("{} for {name}: ", if known { "New password" } else { "Password" }));
            if std::io::stdin().is_terminal() && password("Once more: ") != one {
                return Err("These are not the same.".into());
            }
            db.set_user(name, &one)?;
            println!("{}", if known { format!("{name} has a new password. Old logins end.") } else { format!("{name} can log in.") });
        }
        ["remove", name] => {
            if all.len() == 1 && all[0] == *name && !o.yes {
                return Err("This is the last account. Without one, whoever has the address printed at the start can make a new one. To do it: --yes".into());
            }
            if !db.remove_user(name).map_err(|e| e.to_string())? {
                return Err(format!("There is no user {name}."));
            }
            println!("{name} is removed.");
        }
        _ => return Err("architura user add <name>, user list, or user remove <name>".into()),
    }
    Ok(ExitCode::SUCCESS)
}

fn check(from: &str, json: bool) -> Result<ExitCode, String> {
    let mut bytes = vec![];
    if from == "-" { std::io::stdin().read_to_end(&mut bytes).map(|_| ()) } else { std::fs::read(from).map(|b| bytes = b) }.map_err(|e| format!("{from}: {e}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let src = if from == "-" { "app".into() } else { Path::new(from).file_stem().map_or("app".into(), |s| s.to_string_lossy().into_owned()) };
    let r = step::inspect(text.lines(), &src);
    let good = r.errors.is_empty() && r.steps > 0;
    if json {
        let errors: Vec<Json> = r.errors.iter().map(|(n, e)| object! { "line" => *n, "errors" => e.clone() }).collect();
        println!("{}", object! { "lines" => r.lines, "steps" => r.steps, "traces" => r.traces, "blocks" => r.blocks, "errors" => errors, "warnings" => r.warnings }.pretty());
    } else {
        let blocks = if r.blocks.is_empty() { String::new() } else { format!(", blocks: {}", r.blocks[..r.blocks.len().min(20)].join(", ")) };
        println!("{} lines, {} correct steps in {} traces{blocks}", r.lines, r.steps, r.traces);
        for (n, e) in r.errors.iter().take(20) {
            println!("  line {n}: {}", e.join("; "));
        }
        if r.errors.len() > 20 {
            println!("  and {} more lines with errors", r.errors.len() - 20);
        }
        for w in &r.warnings {
            println!("  note: {w}");
        }
        println!(
            "{}",
            if !r.errors.is_empty() {
                format!("Not right yet: {} lines with errors.", r.errors.len())
            } else if good {
                "Follows the standard format.".into()
            } else {
                "No line in the standard format was found. FORMAT.md shows how to write one.".into()
            }
        );
    }
    Ok(if good { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Looks around in this folder and adds what it finds.
fn connect(o: &Options) -> Result<ExitCode, String> {
    let dir = here()?;
    if dir.join("architura.toml").is_file() {
        return keep(o, None, &dir.join("architura.toml"));
    }
    let mut found = connect::detect(&dir);
    let nothing = found.logs.is_empty();
    if nothing && !found.projects.is_empty() {
        let list = |f: &Detected| f.projects.iter().enumerate().map(|(i, (n, c))| format!("  {}  {n} ({c} containers)", i + 1)).collect::<Vec<_>>().join("\n");
        if o.json || !std::io::stdin().is_terminal() {
            return Err(format!("Nothing was found in this folder. These Docker Compose projects are running:\n{}\nAdd one: architura add <name> compose:<project>", list(&found)));
        }
        println!("Running systems:\n{}", list(&found));
        let n: usize = question("Which one? ").trim().parse().unwrap_or(0);
        let (name, _) = found.projects.get(n.wrapping_sub(1)).ok_or("No system chosen.")?.clone();
        found = Detected::of(vec![Source::parse(&format!("compose:{name}"), &dir)?]);
        return save(o, &name, found, false);
    }
    if nothing {
        return Err(format!(
            "No logs were found from {}.\nStart the system first, or say where its logs are:\n  architura add my-shop /var/log/shop.log\n  architura add my-shop k8s:deploy/shop\nFor a system without logs: architura --proxy 8080=http://localhost:3000",
            dir.display()
        ));
    }
    let name = dir.file_name().map_or("system".into(), |n| n.to_string_lossy().into_owned());
    save(o, &name, found, false)
}

/// Studies the logs, says what it found and writes the system.
fn save(o: &Options, name: &str, found: Detected, sure: bool) -> Result<ExitCode, String> {
    let (home, name) = (home(o)?, o.name.as_deref().unwrap_or(name));
    if !o.json && !found.logs.is_empty() {
        println!("Reading a sample of {} ...\n", found.logs.iter().map(|l| l.from.as_str()).collect::<Vec<_>>().join(", "));
    }
    let study = connect::study(&found);
    let text = config_text(name, &found.logs, Some(&study));
    let tty = std::io::stdin().is_terminal() && !o.json;
    if !o.json && !study.is_empty() {
        println!("{}\n", study.report());
    } else if !o.json && !found.logs.is_empty() {
        println!("Nothing is there yet. It is read as soon as something is.\n");
    }
    let go = o.yes || (sure && !o.json) || (tty && !question(&format!("Add this as \"{name}\"? [Y/n] ")).trim().to_lowercase().starts_with('n'));
    let path = if go { Some(write_system(&home, &new_id(&home, name), &text)?) } else { None };
    if o.json {
        let mut all = vec![("sources".to_string(), Json::from(found.logs.iter().map(|l| l.from.clone()).collect::<Vec<_>>()))];
        all.extend(study.json().obj().iter().cloned());
        all.extend([("config".into(), text.into()), ("saved".into(), path.map(|p| p.display().to_string()).into())]);
        println!("{}", Json::Obj(all).pretty());
    } else if let Some(p) = path {
        println!("Wrote {}\nTo see it: architura", p.display());
    } else if !tty {
        println!("Nothing was saved. Add --yes to save it.");
    }
    Ok(ExitCode::SUCCESS)
}

fn port(o: &Options) -> Result<u16, String> {
    match (o.port, std::env::var("ARCHITURA_PORT")) {
        (Some(p), _) => Ok(p),
        (None, Ok(p)) => p.parse().map_err(|_| "ARCHITURA_PORT is not a number".into()),
        _ => Ok(4780),
    }
}
fn wait() -> ! {
    loop {
        std::thread::park();
    }
}

fn serve(o: &Options) -> Result<ExitCode, String> {
    let home = home(o)?;
    let server = Server::start(port(o)?, Some(&home))?;
    println!("Architura: {}\nKept in {}", server.url(), home.display());
    match server.systems().len() {
        0 => println!("There is no system yet. Create one on the page, or with: architura connect"),
        n => println!("{n} system{}", if n == 1 { "" } else { "s" }),
    }
    if let Some(url) = server.setup_url() {
        println!("\nCreate the first account here. Keep this address to yourself:\n  {url}");
    }
    wait()
}

/// Without a home folder: a demo, or logs that are named here.
fn look(o: &Options, which: Option<bool>) -> Result<ExitCode, String> {
    let piped = o.words == ["-"];
    let logs = if piped || which.is_some() { vec![] } else { places(&o.words)? };
    for l in &logs {
        if let crate::Place::File(p) = &l.place
            && !p.is_file()
        {
            return Err(format!("{} is not there. For what can be named here, see: architura help", p.display()));
        }
    }
    let server = Server::start(port(o)?, None)?;
    match which {
        Some(cloud) => {
            let folder = std::env::temp_dir().join("architura-demo");
            crate::db::folder(&folder).map_err(|e| e.to_string())?;
            demo::shop(&server, &folder)?;
            if cloud {
                demo::openstack(&server, o.file.as_deref()).map_err(|e| format!("Could not get the sample logs: {e}"))?;
            }
            println!("Architura: {}", server.url());
        }
        None => {
            let name = o.name.clone().unwrap_or_else(|| o.words.first().filter(|_| !piped).map_or("Quick look".into(), |w| w.rsplit(['/', ':']).next().unwrap_or(w).to_string()));
            let system = server.add(&name, Config { logs, proxies: o.proxies.clone(), hours: o.hours.unwrap_or(24.0), ..Config::default() })?;
            println!("Architura: {}/s/{}/", server.url(), system.id);
            for p in &o.proxies {
                println!("http://localhost:{} -> {}", p.listen, p.to);
            }
            if piped {
                for l in std::io::stdin().lock().split(b'\n').map_while(Result::ok) {
                    system.line(&String::from_utf8_lossy(&l), "app");
                }
            }
        }
    }
    wait()
}

/// The part of the README for whoever connects a system: the same words, for the version that is installed.
fn guide() -> String {
    let readme = include_str!("../README.md");
    let part = readme.split_once("<!-- guide -->").and_then(|(_, rest)| rest.split_once("<!-- /guide -->")).map_or(readme, |(part, _)| part);
    format!("{}\n\n(Architura {}. The same guide: https://github.com/nazmul-hussain/architura-rs#for-ai-tools)\n", part.trim(), env!("CARGO_PKG_VERSION"))
}

/// Adds a system whose config stays in the project, beside its code and adapter. A change to it is in effect at once.
fn keep(o: &Options, name: Option<&str>, file: &Path) -> Result<ExitCode, String> {
    let file = std::fs::canonicalize(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let config = Config::load(&file)?;
    let folder = file.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
    let name = o.name.as_deref().or(name).map(String::from).or(config.name.clone()).or(folder).unwrap_or_else(|| "system".into());
    let home = home(o)?;
    if o.json && !o.yes {
        let logs: Vec<&str> = config.logs.iter().map(|l| l.from.as_str()).collect();
        println!("{}", object! { "name" => &name, "uses" => file.display().to_string(), "sources" => logs, "saved" => Json::Null }.pretty());
        return Ok(ExitCode::SUCCESS);
    }
    let text = format!(
        "# The config is kept by the project: {}\n# Change it there; Architura applies a change within a second.\nname = {}\nuse = {}\n",
        file.display(),
        crate::toml::quote(&name),
        crate::toml::quote(&file.to_string_lossy())
    );
    let path = write_system(&home, &new_id(&home, &name), &text)?;
    let logs: Vec<&str> = config.logs.iter().map(|l| l.from.as_str()).collect();
    if o.json {
        println!("{}", object! { "saved" => path.display().to_string(), "uses" => file.display().to_string(), "sources" => logs }.pretty());
    } else {
        println!(
            "Added \"{name}\". It uses {}\nIts logs: {}\nWrote {}\nTo check it: architura try {}\nTo see it: architura",
            file.display(),
            if logs.is_empty() { "none yet".into() } else { logs.join(", ") },
            path.display(),
            path.parent().and_then(Path::file_name).map_or(String::new(), |n| n.to_string_lossy().into_owned())
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Reads the logs of a system once, in the terminal, and prints what became of them. Nothing is saved.
fn try_it(o: &Options, what: &str) -> Result<ExitCode, String> {
    let file = if what.ends_with(".toml") { PathBuf::from(what) } else { home(o)?.join("systems").join(what).join("architura.toml") };
    if !file.is_file() {
        if what.ends_with(".toml") {
            return Err(format!("There is no {}.", file.display()));
        }
        return Err(unknown(&home(o)?, what));
    }
    let mut config = Config::load(&file)?;
    config.folder = None; // nothing is saved, and nothing of the running one is touched
    config.proxies.clear();
    if let Some(h) = o.hours {
        config.hours = h;
    }
    let hours = config.hours;
    let system = crate::system::System::start(what, config)?;
    let begun = std::time::Instant::now();
    while !system.ready() && begun.elapsed() < std::time::Duration::from_secs(120) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(1500)); // the last lines, and the answers of an adapter
    let brief = system.brief();
    let all = system.requests();
    system.stop();
    let problems: Vec<String> = brief.get("problems").map_or(vec![], |p| p.arr().iter().map(Json::text).collect());
    if o.json {
        let list: Vec<Json> = all.iter().rev().take(500).cloned().collect();
        println!("{}", object! { "hours" => hours, "requests" => all.len(), "problems" => problems, "shown" => list }.pretty());
        return Ok(if all.is_empty() { ExitCode::FAILURE } else { ExitCode::SUCCESS });
    }
    let failed: Vec<&Json> = all.iter().filter(|t| t.get("status").and_then(Json::str) == Some("failed")).collect();
    println!("{} requests in the last {hours} hours of the logs, {} failed.", all.len(), failed.len());
    for p in &problems {
        println!("Problem: {p}");
    }
    let took = |t: &Json| t.get("t1").and_then(Json::num).zip(t.get("t0").and_then(Json::num)).map_or(0.0, |(a, b)| a - b);
    let mut slow: Vec<&Json> = all.iter().collect();
    slow.sort_by(|a, b| took(b).total_cmp(&took(a)));
    for (title, list) in [("Latest", all.iter().rev().take(3).collect::<Vec<_>>()), ("Slowest", slow.into_iter().take(3).collect()), ("Failed", failed.into_iter().rev().take(3).collect())] {
        if !list.is_empty() {
            println!("\n{title}:");
            list.into_iter().for_each(|t| print!("{}", request_text(t)));
        }
    }
    if all.is_empty() {
        println!("Nothing was understood. See: architura guide");
    } else {
        println!("\nEvery request, with the log lines it was made of: architura try {what} --json");
    }
    Ok(if all.is_empty() { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

/// A request and its steps, one per line, indented under the step that caused them.
fn request_text(t: &Json) -> String {
    let hops = t.get("hops").map_or(&[][..], Json::arr);
    let field = |h: &Json, k: &str| h.get(k).and_then(Json::str).unwrap_or("").to_string();
    let ms = |h: &Json| h.get("t0").and_then(Json::num).zip(h.get("t1").and_then(Json::num)).map(|(a, b)| b - a);
    fn depth<'a>(hops: &'a [Json], mut h: &'a Json) -> usize {
        let mut n = 0;
        while let Some(p) = h.get("parent").and_then(Json::str) {
            match hops.iter().find(|x| x.get("id").and_then(Json::str) == Some(p)) {
                Some(up) if n < 20 => (h, n) = (up, n + 1),
                _ => break,
            }
        }
        n
    }
    let when = t.get("t0").and_then(Json::num).map_or(String::new(), crate::time::local);
    let mut out = format!("  {}  {}  {}{}\n", when, field(t, "title"), field(t, "status"), t.get("reason").and_then(Json::str).map_or(String::new(), |r| format!(": {r}")));
    // the same step done again and again, one after the other: one line
    let mut lines: Vec<(String, String, usize, f64)> = vec![];
    for h in hops {
        let from = field(h, "from");
        let arrow = if from.is_empty() || from == field(h, "block") { field(h, "block") } else { format!("{from} -> {}", field(h, "block")) };
        let about = if field(h, "status") == "ok" { String::new() } else { format!("  {}", field(h, "status")) };
        let guess = if h.get("estimated").and_then(Json::bool) == Some(true) { "  (about)" } else { "" };
        let head = format!("  {}{arrow}  {}", "    ".repeat(depth(hops, h) + 1), field(h, "label"));
        let (tail, took) = (format!("{about}{guess}"), ms(h));
        match (lines.last_mut(), took) {
            (Some(last), Some(t)) if last.0 == head && last.1 == tail => (last.2, last.3) = (last.2 + 1, last.3 + t),
            _ => lines.push((head, tail, 1, took.unwrap_or(f64::NAN))),
        }
    }
    for (head, tail, n, ms) in lines {
        let took = match (n, ms.is_nan()) {
            (_, true) => "not ended".into(),
            (1, _) => format!("{ms:.0} ms"),
            _ => format!("{n} times, {ms:.0} ms in all"),
        };
        out += &format!("{head}  {took}{tail}\n");
    }
    out
}

/// Says that there is no such system, and which ones there are.
fn unknown(home: &Path, id: &str) -> String {
    let all = saved(home);
    let like: Vec<&String> = all.iter().filter(|s| s.starts_with(id) || id.starts_with(s.as_str())).collect();
    match (like.as_slice(), all.is_empty()) {
        ([one], _) => format!("There is no system {id}. Did you mean {one}?"),
        (_, true) => format!("There is no system {id}, nor any other yet. Add one: architura connect"),
        _ => format!("There is no system {id}. There are: {}", all.join(", ")),
    }
}
