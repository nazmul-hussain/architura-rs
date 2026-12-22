//! The database: plain files in one folder, written only at their end.
//!
//!   users.jsonl            one line for each change of a user; the last one of a name counts
//!   days/2026-12-22.log    the requests that began on that day (UTC): `<id> <begin> <JSON>`
//!
//! A request that changed later is written again, and the last line of an id counts. A line that was
//! cut off when the machine stopped is left out.

use crate::json::{Json, object};
use crate::secret::{hex, random, same, sha256, stretch, unhex};
use crate::time;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const ROUNDS: u32 = 600_000;
const DAY_MS: f64 = 86_400_000.0;
const MAX_DAY: u64 = 512 << 20;
pub const MIN_PASSWORD: usize = 8;

pub struct Db {
    dir: PathBuf,
    keep_days: u32,
    rounds: u32,
    full: Option<String>,
    /// day -> id -> what was saved last, so that logs that are read again are not saved again
    known: HashMap<String, HashMap<String, u64>>,
    /// it was there at the start: if it is gone, the system was removed, and it is not made again
    was_there: bool,
}

fn print_of(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(text.as_bytes());
    h.finish()
}

/// What `days` found: the newest requests of the range, oldest first, and how many there are in all.
#[derive(Debug, Default)]
pub struct Found {
    pub list: Vec<Json>,
    pub total: usize,
}

/// Opens a file to add to it. Others on this machine cannot read it.
fn append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true).read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // a line that was cut off must not swallow the next one
    if file.seek(SeekFrom::End(0))? > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            file.write_all(b"\n")?;
        }
    }
    Ok(file)
}

pub fn folder(path: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path)
}

fn day(ms: f64) -> String {
    time::iso(ms)[..10].to_string()
}

/// `2026-12-22` of a file in `days`.
fn day_of(path: &Path) -> Option<(String, f64)> {
    let name = path.file_name()?.to_str()?.strip_suffix(".log")?;
    Some((name.to_string(), time::parse(name).filter(|_| name.len() == 10)?))
}

impl Db {
    pub fn new(dir: impl Into<PathBuf>, keep_days: u32) -> Db {
        let dir = dir.into();
        Db { was_there: dir.is_dir(), dir, keep_days, rounds: ROUNDS, full: None, known: HashMap::new() }
    }

    // -- users --------------------------------------------------------------------------------------

    /// name -> its last record. An unreadable file is an error: it must not mean "no login needed".
    fn records(&self) -> io::Result<Vec<(String, Json)>> {
        let text = match fs::read_to_string(self.dir.join("users.jsonl")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            other => other?,
        };
        let mut out: Vec<(String, Json)> = vec![];
        for v in text.lines().filter_map(|l| Json::parse(l).ok()) {
            let Some(name) = v.get("user").and_then(Json::str).map(String::from) else { continue };
            out.retain(|(n, _)| *n != name);
            if v.get("removed").is_none() {
                out.push((name, v));
            }
        }
        Ok(out)
    }
    fn write_user(&self, v: &Json) -> io::Result<()> {
        folder(&self.dir)?;
        let mut file = append(&self.dir.join("users.jsonl"))?;
        file.write_all(format!("{v}\n").as_bytes())?;
        file.sync_all()
    }

    pub fn users(&self) -> io::Result<Vec<String>> {
        Ok(self.records()?.into_iter().map(|(n, _)| n).collect())
    }

    /// Adds a user, or gives one a new password.
    pub fn set_user(&self, name: &str, password: &str) -> Result<(), String> {
        let good = |c: char| c.is_alphanumeric() || "._-@".contains(c);
        if name.is_empty() || name.chars().count() > 60 || !name.chars().all(good) {
            return Err("a user name has 1 to 60 letters, digits or . _ - @".into());
        }
        if password.chars().count() < MIN_PASSWORD || password.len() > 1000 {
            return Err(format!("a password has at least {MIN_PASSWORD} characters"));
        }
        let salt = &random().map_err(|e| e.to_string())?[..16];
        let hash = stretch(password, salt, self.rounds);
        let v = object! { "user" => name, "salt" => hex(salt), "rounds" => self.rounds as usize, "hash" => hex(&hash), "at" => time::iso(time::now()) };
        self.write_user(&v).map_err(|e| e.to_string())
    }

    /// `false` when there is no such user.
    pub fn remove_user(&self, name: &str) -> io::Result<bool> {
        let known = self.users()?.iter().any(|n| n == name);
        if known {
            self.write_user(&object! { "user" => name, "removed" => true })?;
        }
        Ok(known)
    }

    /// Is this the password of the user? An unknown name takes as long as a known one. Slow on purpose.
    /// Gives a mark that changes with the password, so that old sessions can be ended.
    pub fn check(&self, name: &str, password: &str) -> Option<String> {
        let all = self.records().ok()?;
        let user = all.iter().find(|(n, _)| n == name).map(|(_, v)| v);
        let field = |k: &str| user.and_then(|v| v.get(k)).and_then(Json::str).and_then(unhex);
        let salt = field("salt").unwrap_or_else(|| vec![0; 16]);
        let rounds = user.and_then(|v| v.get("rounds")).and_then(Json::num).map_or(self.rounds, |r| r as u32);
        let hash = stretch(password.get(..1000).unwrap_or(password), &salt, rounds);
        field("hash").filter(|h| same(h, &hash)).map(|h| hex(&sha256(&h)))
    }
    /// The mark of a user now.
    pub fn mark(&self, name: &str) -> Option<String> {
        let all = self.records().ok()?;
        let hash = all.iter().find(|(n, _)| n == name)?.1.get("hash")?.str().and_then(unhex)?;
        Some(hex(&sha256(&hash)))
    }

    // -- past days ----------------------------------------------------------------------------------

    /// How many days are kept.
    pub fn keeps(&self) -> f64 {
        f64::from(self.keep_days)
    }
    /// Saves requests: (id, begin, request).
    pub fn save(&mut self, list: &[(String, f64, Json)]) -> io::Result<()> {
        if self.keep_days == 0 {
            return Ok(());
        }
        let oldest = time::now() - f64::from(self.keep_days) * DAY_MS;
        let mut days: HashMap<String, String> = HashMap::new();
        for (id, t0, v) in list.iter().filter(|(id, t0, _)| *t0 >= oldest && !id.contains([' ', '\n'])) {
            let (name, text) = (day(*t0), format!("{t0} {v}"));
            if !self.known.contains_key(&name) {
                self.learn(&name)?;
            }
            let new = print_of(&text);
            if self.known.get_mut(&name).and_then(|d| d.insert(id.clone(), new)) != Some(new) {
                days.entry(name).or_default().push_str(&format!("{id} {text}\n"));
            }
        }
        if days.is_empty() || (self.was_there && !self.dir.is_dir()) {
            return Ok(());
        }
        folder(&self.dir.join("days"))?;
        for (day, text) in days {
            let mut file = append(&self.dir.join("days").join(format!("{day}.log")))?;
            if file.metadata()?.len() + text.len() as u64 > MAX_DAY {
                if self.full.as_ref() != Some(&day) {
                    eprintln!("The requests of {day} fill {} MB. No more of that day are saved.", MAX_DAY >> 20);
                    self.full = Some(day);
                }
                continue;
            }
            file.write_all(text.as_bytes())?;
        }
        Ok(())
    }

    fn learn(&mut self, name: &str) -> io::Result<()> {
        if self.known.len() >= 3
            && let Some(first) = self.known.keys().min().cloned()
        {
            self.known.remove(&first);
        }
        let mut out = HashMap::new();
        match File::open(self.dir.join("days").join(format!("{name}.log"))) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            file => {
                for line in BufReader::new(file?).split(b'\n') {
                    if let Some((id, text)) = String::from_utf8_lossy(&line?).split_once(' ') {
                        out.insert(id.to_string(), print_of(text));
                    }
                }
            }
        }
        self.known.insert(name.into(), out);
        Ok(())
    }

    fn files(&self) -> Vec<(PathBuf, String, f64)> {
        let list = fs::read_dir(self.dir.join("days")).into_iter().flatten().flatten();
        let mut out: Vec<_> = list.filter_map(|e| day_of(&e.path()).map(|(name, at)| (e.path(), name, at))).collect();
        out.sort_by(|a, b| a.2.total_cmp(&b.2));
        out
    }
    /// The days that have something, oldest first.
    pub fn days(&self) -> Vec<String> {
        self.files().into_iter().map(|(_, name, _)| name).collect()
    }

    /// The requests that began in `from..to`, at most `max` of them: the newest.
    pub fn range(&self, from: f64, to: f64, max: usize) -> io::Result<Found> {
        // id -> (begin, file, place). The JSON is only read for what is shown
        let files: Vec<_> = self.files().into_iter().filter(|(_, _, at)| *at < to && at + DAY_MS > from).collect();
        let mut all: HashMap<String, (f64, usize, u64)> = HashMap::new();
        for (n, (path, ..)) in files.iter().enumerate() {
            let mut from_file = BufReader::new(File::open(path)?);
            let (mut line, mut at) = (Vec::new(), 0u64);
            loop {
                line.clear();
                let size = from_file.read_until(b'\n', &mut line)?;
                if size == 0 {
                    break;
                }
                let head = &line[..size.min(200)];
                let mut parts = head.splitn(3, |b| *b == b' ').filter_map(|p| std::str::from_utf8(p).ok());
                if (line.ends_with(b"}\n") || line.ends_with(b" null\n"))
                    && let (Some(id), Some(t0)) = (parts.next(), parts.next().and_then(|t| t.parse::<f64>().ok()))
                {
                    if line.ends_with(b" null\n") {
                        all.remove(id)
                    } else {
                        all.insert(id.to_string(), (t0, n, at))
                    };
                }
                at += size as u64;
            }
        }
        let mut list: Vec<_> = all.into_values().filter(|(t0, ..)| *t0 >= from && *t0 < to).collect();
        list.sort_by(|a, b| a.0.total_cmp(&b.0));
        let total = list.len();
        let mut out = Vec::new();
        let mut open: Option<(usize, BufReader<File>)> = None;
        for (_, n, at) in list.drain(total.saturating_sub(max)..) {
            let file = match &mut open {
                Some((o, f)) if *o == n => f,
                _ => &mut open.insert((n, BufReader::new(File::open(&files[n].0)?))).1,
            };
            file.seek(SeekFrom::Start(at))?;
            let mut line = String::new();
            file.read_line(&mut line)?;
            out.extend(line.splitn(3, ' ').nth(2).and_then(|j| Json::parse(j).ok()));
        }
        Ok(Found { list: out, total })
    }

    /// Deletes the days that are older than is kept. Only files that this program names itself.
    pub fn tidy(&self) {
        let oldest = time::now() - (f64::from(self.keep_days) + 1.0) * DAY_MS;
        for (path, _, at) in self.files() {
            if self.keep_days > 0 && at < oldest {
                let _ = fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn db(name: &str) -> (Temp, Db) {
            let dir = std::env::temp_dir().join(format!("architura-{name}-{}", crate::step::random_hex(6)));
            (Temp(dir.clone()), Db { rounds: 10, ..Db::new(dir, 30) })
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn users_and_passwords() {
        let (dir, db) = Temp::db("users");
        assert!(db.users().unwrap().is_empty());
        db.set_user("ana", "correct horse").unwrap();
        db.set_user("bo", "battery staple").unwrap();
        let first = db.check("ana", "correct horse").unwrap();
        assert_eq!(db.mark("ana"), Some(first.clone()));
        for (name, word) in [("ana", "battery staple"), ("ana", ""), ("eve", "correct horse"), ("", "")] {
            assert_eq!(db.check(name, word), None);
        }
        db.set_user("ana", "another one").unwrap();
        assert!(db.check("ana", "correct horse").is_none() && db.mark("ana") != Some(first));
        assert!(db.remove_user("ana").unwrap() && !db.remove_user("ana").unwrap());
        assert_eq!((db.users().unwrap(), db.check("ana", "another one")), (vec!["bo".to_string()], None));
        assert!(db.set_user("a b", "long enough").is_err() && db.set_user("a", "short").is_err());
        let text = fs::read_to_string(dir.0.join("users.jsonl")).unwrap();
        assert!(!text.contains("horse") && !text.contains("staple"));
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(dir.0.join("users.jsonl")).unwrap().permissions()) & 0o777, 0o600);
        // a file that cannot be read is no open door
        fs::write(dir.0.join("users.jsonl"), [0xff, 0xfe]).unwrap();
        assert!(db.users().is_err());
    }

    #[test]
    fn days_are_kept_found_and_deleted() {
        let (dir, mut db) = Temp::db("days");
        let noon = time::parse(&day(time::now())).unwrap() - DAY_MS / 2.0;
        let one = |id: &str, t0: f64, n: usize| (id.to_string(), t0, object! { "n" => n });
        db.save(&[one("a", noon, 1), one("b", noon + 5.0, 2), one("c", noon - 3.0 * DAY_MS, 3), one("old", noon - 40.0 * DAY_MS, 4)]).unwrap();
        db.save(&[one("a", noon, 9)]).unwrap(); // it changed
        let get = |db: &Db, from, to, max| {
            let f = db.range(from, to, max).unwrap();
            (f.list.iter().map(|v| v.get("n").unwrap().num().unwrap()).collect::<Vec<_>>(), f.total)
        };
        assert_eq!(get(&db, 0.0, 1e15, 10), (vec![3.0, 9.0, 2.0], 3));
        assert_eq!(get(&db, 0.0, 1e15, 1), (vec![2.0], 3));
        assert_eq!(get(&db, noon, noon + 5.0, 10), (vec![9.0], 1)); // the end is not part of it
        assert_eq!(get(&db, noon - 2.0 * DAY_MS, noon - DAY_MS, 10), (vec![], 0));
        assert_eq!(db.days().len(), 2);
        // cut off in the middle of a line
        let path = dir.0.join("days").join(format!("{}.log", day(noon)));
        append(&path).unwrap().write_all(format!("d {noon} {{\"n\":").as_bytes()).unwrap();
        db.save(&[one("e", noon + 9.0, 5)]).unwrap();
        assert_eq!(get(&db, noon, 1e15, 10).0.last(), Some(&5.0));
        // the same logs read again after a restart add nothing; a request that was none goes
        let size = fs::metadata(&path).unwrap().len();
        let mut later = Db::new(&dir.0, 30);
        later.save(&[one("a", noon, 9), one("b", noon + 5.0, 2)]).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), size);
        later.save(&[("b".into(), noon + 5.0, Json::Null)]).unwrap();
        assert_eq!(get(&later, noon, noon + 6.0, 10), (vec![9.0], 1));
        let other = dir.0.join("days").join("notes.txt");
        fs::write(&other, "mine").unwrap();
        fs::write(dir.0.join("days").join("2020-01-01.log"), "x 1 {}\n").unwrap();
        db.tidy();
        assert!(other.exists() && db.days().len() == 2);
    }
}
