//! For a system that logs nothing: a small HTTP proxy in front of a service. It passes everything on
//! unchanged and reports one step per request. Bodies are never looked at.

use crate::config::Proxy;
use crate::http::{Head, Url, answer, close, connect};
use crate::step::{Event, Step, random_hex, traceparent};
use crate::understand::shape;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

pub type Out = Arc<dyn Fn(Step) + Send + Sync>;

/// Opens the port. Gives its number, which matters when 0 was asked for.
pub fn open(p: &Proxy, out: Out, stop: Arc<AtomicBool>) -> Result<u16, String> {
    let url = Url::parse(&p.to).ok_or("a proxy needs an address")?;
    let name = p.name.clone().unwrap_or_else(|| url.place());
    let door = TcpListener::bind(("127.0.0.1", p.listen)).map_err(|e| format!("port {}: {e}", p.listen))?;
    let port = door.local_addr().map_err(|e| e.to_string())?.port();
    door.set_nonblocking(true).map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok((client, _)) = door.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let (url, name, out) = (url.clone(), name.clone(), out.clone());
            std::thread::spawn(move || {
                if client.set_nonblocking(false).is_ok() {
                    let _ = pass(client, &url, &name, &out);
                }
            });
        }
    });
    Ok(port)
}

/// Copies what comes as it comes. `most`: how many bytes, `None` for all.
fn copy(from: &mut impl BufRead, to: &mut impl Write, most: Option<u64>) -> io::Result<()> {
    let mut left = most.unwrap_or(u64::MAX);
    while left > 0 {
        let part = from.fill_buf()?;
        if part.is_empty() {
            return if most.is_some() { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(()) };
        }
        let n = part.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        to.write_all(&part[..n])?;
        to.flush()?;
        from.consume(n);
        left -= n as u64;
    }
    Ok(())
}

/// The body of an answer, passed on in its own form.
fn copy_body(head: &Head, code: u16, method: &str, from: &mut impl BufRead, to: &mut impl Write) -> io::Result<()> {
    if method == "HEAD" || code == 204 || code == 304 {
        return Ok(());
    }
    if head.chunked() {
        loop {
            let mut line = String::new();
            if from.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            to.write_all(line.as_bytes())?;
            let n = u64::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16).map_err(|_| io::ErrorKind::InvalidData)?;
            if n == 0 {
                loop {
                    line.clear();
                    let end = from.read_line(&mut line)? == 0 || line.trim().is_empty();
                    to.write_all(line.as_bytes())?;
                    if end {
                        return to.flush();
                    }
                }
            }
            copy(from, to, Some(n.saturating_add(2)))?;
        }
    }
    copy(from, to, head.get("content-length").and_then(|n| n.parse().ok()))
}

fn text(head: &Head, skip: &[&str], more: &str) -> String {
    let kept = head.headers.iter().filter(|(k, _)| !skip.iter().any(|s| k.eq_ignore_ascii_case(s)));
    let lines: String = kept.map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    format!("{}\r\n{lines}{more}\r\n", head.first.join(" ").trim_end())
}

fn why(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => "connection refused".into(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "no answer in time".into(),
        _ => e.to_string(),
    }
}

fn pass(client: TcpStream, url: &Url, name: &str, out: &Out) -> io::Result<()> {
    client.set_nodelay(true)?;
    let mut from = BufReader::new(client.try_clone()?);
    let mut to = client.try_clone()?;
    let Some(head) = Head::read(&mut from)? else { return Ok(()) };
    let (method, path) = (head.first[0].clone(), head.first[1].clone());
    let (trace, parent) = head.get("traceparent").and_then(traceparent).map_or_else(|| (random_hex(16), None), |(t, p)| (t, Some(p)));
    let id = random_hex(8);
    let upgrade = head.get("upgrade").is_some();
    let step = Step { parent, ..Step::new(&*trace, name, format!("{} {}", if upgrade { "WebSocket" } else { &method }, shape(&path))).id(&*id).kind("server") };
    let start = crate::time::now();
    out(Step { event: Event::Start, ..step.clone() }.at(start));
    let end = |more: Step| out(Step { event: Event::End, ..more }.at(crate::time::now()));

    let up = match connect(url, Duration::from_secs(10)) {
        Ok(up) => up,
        Err(e) => {
            end(step.error(why(&e)));
            answer(&mut to, 502, "text/plain", "", b"The service behind this proxy cannot be reached.\n", false)?;
            close(&client);
            return Ok(());
        }
    };
    up.set_read_timeout(None)?;
    up.set_write_timeout(None)?;
    let more = format!("host: {}\r\ntraceparent: 00-{trace}-{id}-01\r\n{}", url.place(), if upgrade { "" } else { "connection: close\r\n" });
    let skip: &[&str] = if upgrade { &["host", "traceparent"] } else { &["host", "traceparent", "connection", "keep-alive"] };
    let gone = Arc::new(AtomicBool::new(false));
    let (over, is_over) = channel::<()>();
    let mut begun = false;
    let result = (|| -> io::Result<u16> {
        (&up).write_all(text(&head, skip, &more).as_bytes())?;
        // what the client sends goes on while the answer comes back; when it leaves, so does the request
        let (mut write, flag) = (up.try_clone()?, gone.clone());
        std::thread::spawn(move || {
            let _over = over; // dropped at the end of this thread
            if copy(&mut from, &mut write, None).is_ok() {
                flag.store(true, Ordering::Relaxed);
                let _ = write.shutdown(Shutdown::Both);
            } else {
                // the service wants no more. The client may still be sending, and has to get its answer
                let _ = copy(&mut from, &mut io::sink(), None);
            }
        });
        let mut back = BufReader::new(up.try_clone()?);
        loop {
            let answer = Head::read(&mut back)?.ok_or_else(|| io::Error::other("it closed the connection"))?;
            let code: u16 = answer.first[1].parse().map_err(|_| io::Error::other("its answer is not HTTP"))?;
            if code == 101 {
                to.write_all(text(&answer, &[], "").as_bytes())?;
                let _ = copy(&mut back, &mut to, None);
                return Ok(code);
            }
            if code < 200 {
                to.write_all(text(&answer, &[], "").as_bytes())?;
                continue;
            }
            begun = true;
            to.write_all(text(&answer, &["connection", "keep-alive"], "connection: close\r\n").as_bytes())?;
            copy_body(&answer, code, &method, &mut back, &mut to)?;
            return Ok(code);
        }
    })();
    match result {
        Ok(code) if code >= 400 => end(step.error(format!("HTTP {code}"))),
        Ok(code) => end(step.detail(format!("HTTP {code}"))),
        Err(_) if gone.load(Ordering::Relaxed) => end(Step { status: Some("cancelled".into()), ..step }),
        Err(e) => {
            end(step.error(why(&e)));
            if !begun {
                let _ = answer(&mut to, 502, "text/plain", "", b"", false);
            }
        }
    }
    let _ = up.shutdown(Shutdown::Both);
    // as in http::close, but the thread above does the reading
    let _ = client.shutdown(Shutdown::Write);
    let _ = is_over.recv_timeout(Duration::from_secs(2));
    let _ = client.shutdown(Shutdown::Both);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::mpsc;

    fn talk(port: u16, text: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(text.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn an_early_answer_reaches_a_client_that_is_still_sending() {
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = format!("http://{}", service.local_addr().unwrap());
        let (done, wait) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let (mut s, _) = service.accept().unwrap();
            Head::read(&mut BufReader::new(s.try_clone().unwrap())).unwrap();
            s.write_all(b"HTTP/1.1 413 Too Large\r\nContent-Length: 3\r\n\r\nbig").unwrap();
            let _ = wait.recv();
        });
        let stop = Arc::new(AtomicBool::new(false));
        let port = open(&Proxy { listen: 0, to, name: None }, Arc::new(|_| {}), stop.clone()).unwrap();
        let body = "x".repeat(6 << 20);
        let answer = talk(port, &format!("POST /up HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(answer.starts_with("HTTP/1.1 413") && answer.ends_with("big"), "{answer}");
        // the same when nobody is behind the proxy
        let port = open(&Proxy { listen: 0, to: "http://127.0.0.1:9".into(), name: None }, Arc::new(|_| {}), stop.clone()).unwrap();
        let answer = talk(port, &format!("POST /up HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
        stop.store(true, Ordering::Relaxed);
        drop(done);
    }

    #[test]
    fn passes_on_and_reports() {
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = format!("http://{}", service.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let mut all = vec![];
            for answer in [
                "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
                "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\nno",
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: x\r\n\r\nhello",
            ] {
                let (mut s, _) = service.accept().unwrap();
                all.push(Head::read(&mut BufReader::new(s.try_clone().unwrap())).unwrap().unwrap());
                s.write_all(answer.as_bytes()).unwrap();
            }
            all
        });
        let (send, get) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let port = open(&Proxy { listen: 0, to, name: Some("shop".into()) }, Arc::new(move |s| send.send(s).unwrap()), stop.clone()).unwrap();
        let parent = format!("00-{}-{}-01", "a".repeat(32), "b".repeat(16));
        assert!(talk(port, &format!("POST /buy/7 HTTP/1.1\r\nHost: x\r\nTraceparent: {parent}\r\nContent-Length: 2\r\n\r\nhi")).ends_with("3\r\nabc\r\n0\r\n\r\n"));
        assert!(talk(port, "GET /no HTTP/1.1\r\nHost: x\r\n\r\n").ends_with("\r\n\r\nno"));
        assert!(talk(port, "GET /ws HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: x\r\n\r\n").ends_with("\r\n\r\nhello"));
        let steps: Vec<Step> = (0..6).map(|_| get.recv().unwrap()).collect();
        assert_eq!((steps[0].name.as_str(), steps[0].trace.len(), steps[0].parent.as_deref()), ("POST /buy/:id", 32, Some("b".repeat(16)).as_deref()));
        assert_eq!((steps[1].detail.as_str(), steps[3].error.as_deref(), steps[4].name.as_str()), ("HTTP 200", Some("HTTP 404"), "WebSocket /ws"));
        let heads = asked.join().unwrap();
        assert!(heads[0].get("traceparent").unwrap().contains(steps[0].step.as_deref().unwrap()));
        assert!(heads[0].get("connection") == Some("close") && heads[2].get("connection") == Some("Upgrade"));
        // nobody is there any more
        assert!(talk(port, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").starts_with("HTTP/1.1 502"));
        assert_eq!((get.recv().unwrap().event, get.recv().unwrap().error.as_deref()), (Event::Start, Some("connection refused")));
        stop.store(true, Ordering::Relaxed);
    }
}
