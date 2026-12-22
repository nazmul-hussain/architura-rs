//! Times as milliseconds since 1970, and the time zone of this machine.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Days since 1970 of a date.
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
/// Year, month and day of a number of days since 1970.
fn date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

/// `2026-12-22T10:00:00.123Z`
pub fn iso(ms: f64) -> String {
    let ms = ms.floor() as i64;
    let (day, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (y, m, d) = date(day);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}
/// `2026-12-22 10:00:00.123` in the zone of this machine.
pub fn local(ms: f64) -> String {
    let shifted = ms + offset((ms / 1000.0) as i64) as f64 * 1000.0;
    iso(shifted).replace('T', " ").trim_end_matches('Z').to_string()
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl Cursor<'_> {
    fn digits(&mut self, n: usize) -> Option<i64> {
        let part = self.bytes.get(self.at..self.at + n)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.at += n;
        Some(part.iter().fold(0, |v, b| v * 10 + i64::from(b - b'0')))
    }
    fn eat(&mut self, any: &[u8]) -> Option<u8> {
        let b = *self.bytes.get(self.at)?;
        any.contains(&b).then(|| {
            self.at += 1;
            b
        })
    }
    /// `Z`, `+02:00` or `+0200`, in seconds.
    fn zone(&mut self) -> Option<i64> {
        match self.eat(b"Zz+-")? {
            b'Z' | b'z' => Some(0),
            sign => {
                let h = self.digits(2)?;
                self.eat(b":");
                let s = h * 3600 + self.digits(2)? * 60;
                Some(if sign == b'-' { -s } else { s })
            }
        }
    }
}

fn valid(m: i64, d: i64, h: i64, min: i64, s: i64) -> bool {
    (1..=12).contains(&m) && (1..=31).contains(&d) && h < 24 && min < 60 && s < 61
}

/// A time at the start of `text`: `2026-12-22T10:00:00.5+02:00`, also with a space or a comma. Without a
/// zone it is that of this machine. Also gives how many bytes it took.
pub fn read(text: &str) -> Option<(f64, usize)> {
    let mut c = Cursor { bytes: text.as_bytes(), at: 0 };
    let y = c.digits(4)?;
    c.eat(b"-")?;
    let m = c.digits(2)?;
    c.eat(b"-")?;
    let d = c.digits(2)?;
    c.eat(b"T ")?;
    let h = c.digits(2)?;
    c.eat(b":")?;
    let min = c.digits(2)?;
    let mut s = 0;
    let mut fraction = 0.0;
    if c.eat(b":").is_some() {
        s = c.digits(2)?;
        let back = c.at;
        if c.eat(b".,").is_some() {
            let (mut n, mut scale) = (0.0, 1.0);
            while let Some(d) = c.digits(1) {
                n = n * 10.0 + d as f64;
                scale *= 10.0;
            }
            if scale == 1.0 { c.at = back } else { fraction = n / scale }
        }
    }
    if !valid(m, d, h, min, s) {
        return None;
    }
    let wall = days(y, m, d) * 86_400 + h * 3600 + min * 60 + s;
    let back = c.at;
    c.eat(b" ");
    let zone = c.zone().unwrap_or_else(|| {
        c.at = back;
        offset(wall - offset(wall - offset(wall)))
    });
    Some(((wall - zone) as f64 * 1000.0 + fraction * 1000.0, c.at))
}

/// A whole text that is a time, or a date alone.
pub fn parse(text: &str) -> Option<f64> {
    let text = text.trim();
    if let Some((ms, used)) = read(text) {
        return (used == text.len()).then_some(ms);
    }
    read(&format!("{text}T00:00:00Z")).filter(|_| text.len() == 10).map(|(ms, _)| ms)
}

/// The time of a web server: `22/Dec/2026:12:00:00 +0200`
pub fn web(text: &str) -> Option<f64> {
    let mut c = Cursor { bytes: text.as_bytes(), at: 0 };
    let d = c.digits(2)?;
    c.eat(b"/")?;
    let name = text.get(3..6)?;
    let m = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|n| *n == name)? as i64 + 1;
    c.at = 6;
    c.eat(b"/")?;
    let y = c.digits(4)?;
    c.eat(b":")?;
    let h = c.digits(2)?;
    c.eat(b":")?;
    let min = c.digits(2)?;
    c.eat(b":")?;
    let s = c.digits(2)?;
    c.eat(b" ")?;
    let zone = c.zone()?;
    valid(m, d, h, min, s).then(|| ((days(y, m, d) * 86_400 + h * 3600 + min * 60 + s - zone) * 1000) as f64)
}

// -- the zone of this machine ------------------------------------------------------------------------

/// One change of the clock in a rule such as `M3.5.0/2`: month, week, day of the week, second of the day.
#[derive(Clone, Debug, PartialEq)]
struct Change {
    m: i64,
    w: i64,
    d: i64,
    at: i64,
}
#[derive(Clone, Debug, Default)]
struct Zone {
    /// (second since 1970, offset from then on)
    changes: Vec<(i64, i64)>,
    first: i64,
    /// after the last change: offset, and in summer
    rule: Option<(i64, Option<(i64, Change, Change)>)>,
}

static ZONE: OnceLock<Zone> = OnceLock::new();

/// Seconds that this machine's clock is ahead of UTC at a time.
fn offset(at: i64) -> i64 {
    ZONE.get_or_init(machine_zone).at(at)
}

/// `ARCHITURA_UTC_OFFSET=+02:00` says it where the system does not, such as on Windows.
fn machine_zone() -> Zone {
    if let Ok(text) = std::env::var("ARCHITURA_UTC_OFFSET") {
        let mut c = Cursor { bytes: text.as_bytes(), at: 0 };
        match c.zone().filter(|_| c.at == text.len()) {
            Some(first) => return Zone { first, ..Zone::default() },
            None => eprintln!("ARCHITURA_UTC_OFFSET wants an offset such as +02:00"),
        }
    }
    let name = std::env::var("TZ").unwrap_or_default();
    let name = name.trim_start_matches(':');
    let paths = if name.starts_with('/') {
        vec![name.to_string()]
    } else if name.is_empty() {
        vec!["/etc/localtime".to_string()]
    } else {
        vec![format!("/usr/share/zoneinfo/{name}")]
    };
    paths.iter().find_map(|p| std::fs::read(p).ok()).and_then(|b| Zone::read(&b)).or_else(|| Some(Zone { rule: Some(posix(name)?), ..Zone::default() })).unwrap_or_default()
}

impl Zone {
    /// The binary format of /usr/share/zoneinfo, version 2 and later.
    fn read(bytes: &[u8]) -> Option<Zone> {
        let int = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        let head = |at: usize| -> Option<[usize; 6]> {
            if bytes.get(at..at + 4)? != b"TZif" {
                return None;
            }
            let mut out = [0; 6];
            for (i, n) in out.iter_mut().enumerate() {
                *n = int(at + 20 + 4 * i)? as usize;
            }
            Some(out)
        };
        let [utc, std, leap, times, types, chars] = head(0)?;
        let start = 44 + times * 5 + types * 6 + chars + leap * 8 + std + utc;
        let [utc, std, leap, times, types, chars] = head(start)?;
        let (t, i) = (start + 44, start + 44 + times * 8);
        let kinds = i + times;
        let shift = |k: usize| int(kinds + 6 * k).map(|v| i64::from(v as i32));
        let mut changes = Vec::new();
        for n in 0..times {
            let at = i64::from_be_bytes(bytes.get(t + 8 * n..t + 8 * n + 8)?.try_into().ok()?);
            changes.push((at, shift(*bytes.get(i + n)? as usize)?));
        }
        let footer = kinds + types * 6 + chars + leap * 12 + std + utc;
        let rule = bytes.get(footer..).and_then(|b| std::str::from_utf8(b).ok()).and_then(|s| posix(s.trim()));
        Some(Zone { changes, first: shift(0)?, rule })
    }
    fn at(&self, at: i64) -> i64 {
        let n = self.changes.partition_point(|(t, _)| *t <= at);
        match &self.rule {
            Some((std, summer)) if n == self.changes.len() => match summer {
                Some((dst, from, to)) => {
                    let year = date((at + std).div_euclid(86_400)).0;
                    let (a, b) = (from.second(year) - std, to.second(year) - dst);
                    let summer = if a < b { at >= a && at < b } else { at >= a || at < b };
                    if summer { *dst } else { *std }
                }
                None => *std,
            },
            _ if n == 0 => self.first,
            _ => self.changes[n - 1].1,
        }
    }
}

impl Change {
    /// When it happens in a year, on the clock of the wall.
    fn second(&self, year: i64) -> i64 {
        let first = days(year, self.m, 1);
        let mut day = first + (self.d - (first + 4)).rem_euclid(7) + (self.w - 1) * 7;
        let next = if self.m == 12 { days(year + 1, 1, 1) } else { days(year, self.m + 1, 1) };
        while day >= next {
            day -= 7;
        }
        day * 86_400 + self.at
    }
}

/// `CET-1CEST,M3.5.0,M10.5.0/3`
fn posix(text: &str) -> Option<(i64, Option<(i64, Change, Change)>)> {
    fn name(s: &str) -> Option<&str> {
        if let Some(rest) = s.strip_prefix('<') {
            return rest.split_once('>').map(|(_, r)| r);
        }
        let n = s.bytes().take_while(u8::is_ascii_alphabetic).count();
        (n >= 3).then(|| &s[n..])
    }
    fn clock(s: &str) -> Option<(i64, &str)> {
        let (sign, s) = if let Some(r) = s.strip_prefix('-') { (-1, r) } else { (1, s.strip_prefix('+').unwrap_or(s)) };
        let n = s.bytes().take_while(|b| b.is_ascii_digit() || *b == b':').count();
        let mut total = 0;
        for (part, unit) in s[..n].split(':').zip([3600, 60, 1]) {
            total += part.parse::<i64>().ok()? * unit;
        }
        Some((sign * total, &s[n..]))
    }
    fn change(s: &str) -> Option<Change> {
        let (day, at) = s.split_once('/').map_or((s, 7200), |(d, t)| (d, clock(t).map_or(7200, |c| c.0)));
        let mut n = day.strip_prefix('M')?.split('.').map(|p| p.parse::<i64>().ok());
        let out = Change { m: n.next()??, w: n.next()??, d: n.next()??, at };
        ((1..=12).contains(&out.m) && (1..=5).contains(&out.w) && (0..=6).contains(&out.d)).then_some(out)
    }
    let (west, rest) = clock(name(text)?)?;
    if rest.is_empty() {
        return Some((-west, None));
    }
    let rest = name(rest)?;
    let (zone, rules) = rest.split_once(',')?;
    let dst = if zone.is_empty() { 3600 - west } else { -clock(zone)?.0 };
    let (from, to) = rules.split_once(',')?;
    Some((-west, Some((dst, change(from)?, change(to)?))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_and_written() {
        let t = 1_798_020_000_500.0;
        assert_eq!(iso(t), "2026-12-23T10:00:00.500Z");
        assert_eq!(parse(&iso(t)), Some(t));
        assert_eq!(parse("2026-12-23T12:00:00.5+02:00"), Some(t));
        assert_eq!(parse("2026-12-23 12:00:00,500 +0200"), Some(t));
        assert_eq!(web("23/Dec/2026:12:00:00 +0200] x"), Some(t - 500.0));
        assert_eq!(parse("1970-01-02"), Some(86_400_000.0));
        assert_eq!(parse("2024-02-29T00:00:00Z").map(iso).as_deref(), Some("2024-02-29T00:00:00.000Z"));
        for bad in ["yesterday", "2026-13-01T00:00:00Z", "2026-12-23T25:00:00Z", "2026-12-23T10:00:00Zx", "", "2026-é"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        assert_eq!(parse(&local(t).replace(' ', "T")), Some(t));
    }

    #[test]
    fn summer_time_follows_its_rule() {
        let zone = |s: &str| Zone { rule: Some(posix(s).unwrap()), ..Zone::default() };
        let hours = |z: &Zone, t: &str| z.at((parse(t).unwrap() / 1000.0) as i64) as f64 / 3600.0;
        let berlin = zone("CET-1CEST,M3.5.0,M10.5.0/3");
        assert_eq!(hours(&berlin, "2026-03-29T00:59:59Z"), 1.0);
        assert_eq!(hours(&berlin, "2026-03-29T01:00:00Z"), 2.0);
        assert_eq!(hours(&berlin, "2026-10-25T00:59:59Z"), 2.0);
        assert_eq!(hours(&berlin, "2026-10-25T01:00:00Z"), 1.0);
        let sydney = zone("AEST-10AEDT,M10.1.0,M4.1.0/3");
        assert_eq!((hours(&sydney, "2026-01-01T00:00:00Z"), hours(&sydney, "2026-07-01T00:00:00Z")), (11.0, 10.0));
        assert_eq!(hours(&zone("<+06>-6"), "2026-01-01T00:00:00Z"), 6.0);
        assert_eq!(hours(&zone("<-0330>3:30"), "2026-01-01T00:00:00Z"), -3.5);
    }
}
