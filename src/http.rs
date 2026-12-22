//! HTTP/1.1, as much as is needed: reading requests, writing answers, and a client.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::time::Duration;

const MAX_HEAD: u64 = 64 << 10;

/// The first line and the headers of a request or an answer.
#[derive(Debug, Default, Clone)]
pub struct Head {
    /// The first line, in its three parts.
    pub first: [String; 3],
    pub headers: Vec<(String, String)>,
}

impl Head {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn chunked(&self) -> bool {
        self.get("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    }
    /// Reads up to the empty line. `None` when the other side is gone or has nothing more to ask.
    pub fn read(from: &mut impl BufRead) -> io::Result<Option<Head>> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "not HTTP");
        let mut from = from.take(MAX_HEAD);
        let mut line = String::new();
        if from.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let mut parts = line.trim_end().splitn(3, ' ').map(String::from);
        let first = [parts.next().ok_or_else(bad)?, parts.next().ok_or_else(bad)?, parts.next().unwrap_or_default()];
        let mut headers = Vec::new();
        loop {
            line.clear();
            from.read_line(&mut line)?;
            if !line.ends_with('\n') {
                return Err(bad());
            }
            let text = line.trim_end();
            if text.is_empty() {
                return Ok(Some(Head { first, headers }));
            }
            let (k, v) = text.split_once(':').ok_or_else(bad)?;
            headers.push((k.to_string(), v.trim().to_string()));
        }
    }
}

/// Reads a body of known length or in chunks. Too much is an error of kind `FileTooLarge`.
pub fn body(head: &Head, from: &mut impl BufRead, max: usize) -> io::Result<Vec<u8>> {
    let big = || io::Error::new(io::ErrorKind::FileTooLarge, "too large");
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "a bad body");
    let mut out = Vec::new();
    if head.chunked() {
        loop {
            let mut line = String::new();
            from.take(1024).read_line(&mut line)?;
            let size = line.trim().split(';').next().unwrap_or("");
            let n = usize::from_str_radix(size, 16).map_err(|_| bad())?;
            if n > max || out.len() + n > max {
                return Err(big());
            }
            let start = out.len();
            out.resize(start + n, 0);
            from.read_exact(&mut out[start..])?;
            line.clear();
            from.take(1024).read_line(&mut line)?; // the end of the chunk; after the last one also of the body
            if n == 0 {
                while !line.trim().is_empty() {
                    line.clear();
                    from.take(1024).read_line(&mut line)?;
                }
                return Ok(out);
            }
        }
    }
    let n: usize = head.get("content-length").map_or(Ok(0), str::parse).map_err(|_| bad())?;
    if n > max {
        return Err(big());
    }
    from.take(n as u64).read_to_end(&mut out)?;
    if out.len() < n { Err(bad()) } else { Ok(out) }
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        302 => "Found",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "",
    }
}

/// Writes a whole answer. `more`: further header lines, each with its line end.
pub fn answer(to: &mut impl Write, code: u16, kind: &str, more: &str, body: &[u8], keep: bool) -> io::Result<()> {
    let mut out = format!(
        "HTTP/1.1 {code} {}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\ncache-control: no-store\r\nx-content-type-options: nosniff\r\nconnection: {}\r\n{more}\r\n",
        reason(code),
        body.len(),
        if keep { "keep-alive" } else { "close" }
    )
    .into_bytes();
    out.extend_from_slice(body);
    to.write_all(&out)?;
    to.flush()
}

/// The parts of `http://host:port/path`.
#[derive(Debug, Clone, PartialEq)]
pub struct Url {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Url {
    pub fn parse(text: &str) -> Option<Url> {
        let (secure, rest) = if let Some(r) = text.strip_prefix("https://") { (true, r) } else { (false, text.strip_prefix("http://")?) };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (place, path) = rest.split_at(end);
        let place = place.rsplit_once('@').map_or(place, |(_, p)| p);
        let (host, port) = match place.rsplit_once(':').filter(|(_, p)| !p.contains(']')) {
            Some((h, p)) => (h, if p.is_empty() { None } else { Some(p.parse().ok()?) }),
            None => (place, None),
        };
        let inner = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        let good = match inner {
            Some(h) => h.bytes().all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.')),
            None => !host.is_empty() && host.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')),
        };
        let path = path.split('#').next().unwrap_or("");
        let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
        good.then(|| Url { secure, host: host.to_ascii_lowercase(), port: port.unwrap_or(if secure { 443 } else { 80 }), path })
    }
    /// `host` or `host:port`, as it stands in a `Host` header.
    pub fn place(&self) -> String {
        if self.port == if self.secure { 443 } else { 80 } { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

pub fn connect(url: &Url, timeout: Duration) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no such host");
    for at in (url.host.trim_matches(['[', ']']), url.port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&at, timeout) {
            Ok(s) => {
                s.set_read_timeout(Some(timeout))?;
                s.set_write_timeout(Some(timeout))?;
                s.set_nodelay(true)?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Asks for an address: `(code, body)`. The standard library has no TLS, so `https` goes through the `curl`
/// program, which every macOS, Windows 10 and most Linux machines have.
pub fn ask(url: &str, headers: &[(String, String)], post: Option<&str>, timeout: Duration, max: usize) -> Result<(u16, Vec<u8>), String> {
    let at = Url::parse(url).ok_or_else(|| format!("\"{url}\" is not an address"))?;
    if at.secure {
        return curl(url, headers, post, timeout, max);
    }
    let go = || -> io::Result<(u16, Vec<u8>)> {
        let mut to = connect(&at, timeout)?;
        let mut out = format!("{} {} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\naccept: */*\r\n", if post.is_some() { "POST" } else { "GET" }, at.path, at.place());
        for (k, v) in headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(b) = post {
            out.push_str(&format!("content-length: {}\r\n", b.len()));
        }
        to.write_all(format!("{out}\r\n{}", post.unwrap_or("")).as_bytes())?;
        let mut from = BufReader::new(to);
        let head = Head::read(&mut from)?.ok_or(io::ErrorKind::UnexpectedEof)?;
        let code = head.first[1].parse().map_err(|_| io::ErrorKind::InvalidData)?;
        if head.chunked() || head.get("content-length").is_some() {
            return Ok((code, body(&head, &mut from, max)?));
        }
        let mut all = Vec::new();
        from.take(max as u64).read_to_end(&mut all)?;
        Ok((code, all))
    };
    go().map_err(|e| e.to_string())
}

/// Options go in by stdin, so that no key shows in the list of running programs.
fn curl(url: &str, headers: &[(String, String)], post: Option<&str>, timeout: Duration, max: usize) -> Result<(u16, Vec<u8>), String> {
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r"));
    let mut options =
        format!("url = {}\nsilent\nshow-error\nlocation\nproto-redir = \"=https\"\nmax-time = {}\nmax-filesize = {max}\nwrite-out = \"\\n%{{http_code}}\"\n", q(url), timeout.as_secs().max(1));
    for (k, v) in headers {
        options.push_str(&format!("header = {}\n", q(&format!("{k}: {v}"))));
    }
    if let Some(b) = post {
        options.push_str(&format!("data-raw = {}\n", q(b)));
    }
    let mut child = Command::new("curl")
        .args(["-q", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "an https address needs the program curl, which was not found".to_string())?;
    if let Some(mut to) = child.stdin.take() {
        to.write_all(options.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let cut = out.stdout.iter().rposition(|b| *b == b'\n').ok_or("curl gave no answer")?;
    let code = String::from_utf8_lossy(&out.stdout[cut + 1..]).trim().parse().map_err(|_| "curl gave no answer")?;
    Ok((code, out.stdout[..cut].to_vec()))
}

/// A value of a query: `from` of `/x?from=1&to=2`.
pub fn query<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    path.split_once('?')?.1.split('&').find_map(|p| p.split_once('=').filter(|(k, _)| *k == name)).map(|(_, v)| v)
}

/// Text for a query of an address.
pub fn encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Closes a connection after the last answer. What the other side still sends is read and dropped:
/// closing on it would reset the connection, and the answer could be lost with it.
pub fn close(stream: &TcpStream) {
    let start = std::time::Instant::now();
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let (mut from, mut part) = (stream, [0; 16 << 10]);
    while start.elapsed() < Duration::from_secs(2) && from.read(&mut part).is_ok_and(|n| n > 0) {}
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let u = Url::parse("http://me:pw@Stock:8080/a?b#c").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str(), u.place()), ("stock", 8080, "/a?b", "stock:8080".into()));
        assert_eq!(Url::parse("https://x").unwrap().place(), "x");
        assert_eq!(Url::parse("http://[::1]:80/").unwrap().place(), "[::1]");
        for bad in ["ftp://x", "http://", "http://a b/", "http://x:99999", "x"] {
            assert_eq!(Url::parse(bad), None, "{bad}");
        }
        assert_eq!(encode("{a=\"é\"}"), "%7Ba%3D%22%C3%A9%22%7D");
    }

    #[test]
    fn heads_and_bodies() {
        let read = |text: &str, max| {
            let mut from = text.as_bytes();
            let head = Head::read(&mut from)?.unwrap();
            body(&head, &mut from, max)
        };
        assert_eq!(read("POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\nabc", 9).unwrap(), b"ab");
        assert_eq!(read("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2;x\r\nab\r\n1\r\nc\r\n0\r\n\r\n", 9).unwrap(), b"abc");
        for bad in [
            "POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nabc",
            "POST / HTTP/1.1\r\nContent-Length: 99\r\n\r\n",
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n",
            "GET / HTTP/1.1\r\nno colon\r\n\r\n",
            "GET / HTTP/1.1\r\na: b",
        ] {
            assert!(read(bad, 9).is_err(), "{bad}");
        }
        assert!(Head::read(&mut "".as_bytes()).unwrap().is_none());
    }
}
