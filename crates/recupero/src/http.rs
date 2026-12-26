//! A minimal synchronous HTTP/1.1 server for the internal API: one request
//! per connection, a body only with `Content-Length`, bounded sizes and
//! time-outs. No TLS; [`crate::api`] checks the `Authorization` header.
//!
//! Reading a request has a total deadline, not only one per read: a client
//! that trickles its bytes would otherwise hold one of the few connection
//! slots for as long as it likes.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::redact::log;

/// Longest request line or header line.
const MAX_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
/// Largest request body: a configuration with room to spare.
pub const MAX_BODY: usize = 1024 * 1024;
/// Connections served at the same time; more are turned away with 503.
const MAX_CONNECTIONS: usize = 8;
/// Time to send the request line and all headers, from accepting the
/// connection.
const HEAD_DEADLINE: Duration = Duration::from_secs(10);
/// Time to send the body, from the end of the headers: [`MAX_BODY`] needs
/// about 52 KiB/s, which any client on the internal network manages.
const BODY_DEADLINE: Duration = Duration::from_secs(20);
/// Time for the client to take the whole response: a slow reader must not
/// keep its slot either.
const WRITE_DEADLINE: Duration = Duration::from_secs(30);
/// Time for a turned-away client to take its 503, on the accepting thread.
const REFUSE_DEADLINE: Duration = Duration::from_secs(1);

pub struct Request {
    pub method: String,
    /// The path without the query.
    pub path: String,
    /// The headers in the order sent: names in lower case, values without
    /// surrounding white space.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// The value of the first header called `name` (in lower case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(status: u16, value: &impl serde::Serialize) -> Self {
        let mut body = serde_json::to_vec(value).expect("API documents serialise to JSON");
        body.push(b'\n');
        Self {
            status,
            content_type: "application/json",
            body,
        }
    }

    pub fn empty(status: u16) -> Self {
        Self {
            status,
            content_type: "text/plain",
            body: Vec::new(),
        }
    }
}

/// Binds `addr` and serves each connection on a thread of its own with
/// `handler`. Returns the bound address.
pub fn serve<H>(addr: SocketAddr, name: &str, handler: H) -> io::Result<SocketAddr>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    serve_with(addr, name, Deadlines::DEFAULT, handler)
}

/// How long a client may take to send a request and to take the response.
#[derive(Clone, Copy)]
struct Deadlines {
    head: Duration,
    body: Duration,
    write: Duration,
}

impl Deadlines {
    const DEFAULT: Self = Self {
        head: HEAD_DEADLINE,
        body: BODY_DEADLINE,
        write: WRITE_DEADLINE,
    };
}

fn serve_with<H>(
    addr: SocketAddr,
    name: &str,
    deadlines: Deadlines,
    handler: H,
) -> io::Result<SocketAddr>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    let listener = TcpListener::bind(addr)?;
    let bound = listener.local_addr()?;
    let handler = Arc::new(handler);
    let active = Arc::new(AtomicUsize::new(0));
    let server = name.to_owned();
    thread::Builder::new().name(name.into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                active.fetch_sub(1, Ordering::SeqCst);
                log!("warning: {server}: too many connections, answered 503");
                let _ = write_response(&stream, &Response::empty(503), REFUSE_DEADLINE);
                continue;
            }
            let handler = Arc::clone(&handler);
            // Frees the slot when the request is done, even if it panicked.
            let slot = Slot(Arc::clone(&active));
            // If the thread cannot be spawned, the closure and with it the
            // slot are dropped here.
            let spawned = thread::Builder::new()
                .name("api-request".into())
                .spawn(move || {
                    let _slot = slot;
                    // A failed request only concerns its client.
                    let _ = handle(&stream, deadlines, handler.as_ref());
                });
            if let Err(e) = spawned {
                log!("warning: {server}: cannot handle a request: {e}");
            }
        }
    })?;
    Ok(bound)
}

/// One connection being served; counted in the server's `active`.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A connection with a deadline: each read or write may wait only for the
/// time left, and once it is up every one fails with `TimedOut`.
struct Deadline<'a> {
    stream: &'a TcpStream,
    until: Instant,
}

impl<'a> Deadline<'a> {
    fn after(stream: &'a TcpStream, time: Duration) -> Self {
        Self {
            stream,
            until: Instant::now() + time,
        }
    }

    fn left(&self) -> io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(left)
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.left()?))?;
        let mut stream = self.stream;
        stream.read(buf)
    }
}

impl Write for Deadline<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        let mut stream = self.stream;
        stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut stream = self.stream;
        stream.flush()
    }
}

/// 408 for a client that ran out of time, else 400.
fn read_error(error: &io::Error) -> u16 {
    match error.kind() {
        // A read time-out is `WouldBlock` on Unix and `TimedOut` on Windows.
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => 408,
        _ => 400,
    }
}

fn handle<H: Fn(Request) -> Response>(
    stream: &TcpStream,
    deadlines: Deadlines,
    handler: &H,
) -> io::Result<()> {
    // After a failed read the connection is answered and closed, and a
    // write past its deadline fails, so a slow client never keeps its slot
    // past the deadlines.
    let response = match read_request(stream, deadlines) {
        // A bug in a handler answers 500 instead of leaving the client
        // without an answer.
        Ok(request) => panic::catch_unwind(AssertUnwindSafe(|| handler(request)))
            .unwrap_or_else(|_| Response::empty(500)),
        Err(status) => Response::empty(status),
    };
    write_response(stream, &response, deadlines.write)
}

fn read_line(reader: &mut impl BufRead) -> Result<String, u16> {
    let mut line = Vec::new();
    let read = reader
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(|e| read_error(&e))?;
    if read == 0 || line.len() > MAX_LINE || !line.ends_with(b"\n") {
        return Err(if line.len() > MAX_LINE { 431 } else { 400 });
    }
    String::from_utf8(line)
        .map(|l| l.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| 400)
}

fn read_request(stream: &TcpStream, deadlines: Deadlines) -> Result<Request, u16> {
    let mut reader = BufReader::new(Deadline::after(stream, deadlines.head));
    let line = read_line(&mut reader)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(400);
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(400);
    }
    let path = target.split('?').next().unwrap_or_default().to_owned();

    let mut length = 0usize;
    let mut headers: Vec<(String, String)> = Vec::new();
    for _ in 0..=MAX_HEADERS {
        let header = read_line(&mut reader)?;
        if header.is_empty() {
            reader.get_mut().until = Instant::now() + deadlines.body;
            let mut body = vec![0; length];
            reader.read_exact(&mut body).map_err(|e| read_error(&e))?;
            return Ok(Request {
                method: method.to_owned(),
                path,
                headers,
                body,
            });
        }
        let (name, value) = header.split_once(':').ok_or(400u16)?;
        let name = name.trim().to_ascii_lowercase();
        if name == "transfer-encoding" {
            return Err(411);
        }
        // Two of them would leave it open which one counts.
        if name == "authorization" && headers.iter().any(|(n, _)| *n == name) {
            return Err(400);
        }
        if name == "content-length" {
            length = value.trim().parse().map_err(|_| 400u16)?;
            if length > MAX_BODY {
                return Err(413);
            }
        }
        headers.push((name, value.trim().to_owned()));
    }
    Err(431)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Writes `response` within `deadline`; past it the write fails and the
/// caller drops, and so closes, the connection.
fn write_response(stream: &TcpStream, response: &Response, deadline: Duration) -> io::Result<()> {
    let mut stream = Deadline::after(stream, deadline);
    // RFC 9110 asks a 401 to name the scheme it wants.
    let challenge = if response.status == 401 {
        "WWW-Authenticate: Bearer\r\n"
    } else {
        ""
    };
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{challenge}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        response.status,
        reason(response.status),
        response.content_type,
        response.body.len()
    )?;
    stream.write_all(&response.body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(addr: SocketAddr, raw: &[u8]) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(raw).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn echo() -> SocketAddr {
        serve("127.0.0.1:0".parse().unwrap(), "test", |r: Request| {
            Response::json(200, &(r.method, r.path, String::from_utf8(r.body).unwrap()))
        })
        .unwrap()
    }

    #[test]
    fn reads_method_path_and_body() {
        let addr = echo();
        let response = send(
            addr,
            b"POST /v1/x?y=1 HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\n\r\nbody",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(
            response.ends_with("[\"POST\",\"/v1/x\",\"body\"]\n"),
            "{response}"
        );
    }

    #[test]
    fn keeps_the_headers_with_lower_case_names() {
        // Arrange
        let addr = serve("127.0.0.1:0".parse().unwrap(), "test", |r: Request| {
            Response::json(
                200,
                &(r.header("if-match"), r.header("x-none"), r.headers.len()),
            )
        })
        .unwrap();

        // Act
        let response = send(
            addr,
            b"PUT /v1/x HTTP/1.1\r\nHost: a\r\nIf-Match:  \"etag-1\" \r\n\r\n",
        );

        // Assert
        assert!(
            response.ends_with("[\"\\\"etag-1\\\"\",null,2]\n"),
            "{response}"
        );
    }

    #[test]
    fn a_panicking_handler_answers_500_and_frees_its_slot() {
        let addr = serve("127.0.0.1:0".parse().unwrap(), "test", |r: Request| {
            assert!(r.path != "/panic", "handler bug");
            Response::empty(204)
        })
        .unwrap();
        for _ in 0..=MAX_CONNECTIONS {
            let response = send(addr, b"GET /panic HTTP/1.1\r\n\r\n");
            assert!(response.starts_with("HTTP/1.1 500 "), "{response}");
        }
        let response = send(addr, b"GET /ok HTTP/1.1\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 204 "), "{response}");
    }

    const SHORT: Deadlines = Deadlines {
        head: Duration::from_millis(300),
        body: Duration::from_millis(300),
        write: Duration::from_millis(300),
    };

    fn echo_with(deadlines: Deadlines) -> SocketAddr {
        serve_with(
            "127.0.0.1:0".parse().unwrap(),
            "test",
            deadlines,
            |r: Request| {
                Response::json(200, &(r.method, r.path, String::from_utf8(r.body).unwrap()))
            },
        )
        .unwrap()
    }

    /// Sends `head`, then one byte every 50 ms until the server closes;
    /// returns how long the connection stayed open.
    fn trickle(addr: SocketAddr, head: &'static [u8]) -> Duration {
        let start = Instant::now();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(head).unwrap();
        let mut writer = stream.try_clone().unwrap();
        thread::spawn(move || {
            while writer.write_all(b"a").is_ok() && start.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_millis(50));
            }
        });
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // The server answers 408 and closes; a reset from the bytes still
        // arriving may swallow the answer, so only the close is checked.
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        start.elapsed()
    }

    #[test]
    fn a_trickling_client_is_cut_off_at_the_deadline() {
        let addr = echo_with(SHORT);
        // Every read gets a byte well within any per-read time-out.
        let open = trickle(addr, b"GET / HTTP/1.1\r\nX: ");
        assert!(open < Duration::from_secs(3), "open for {open:?}");
        let open = trickle(addr, b"POST / HTTP/1.1\r\nContent-Length: 100000\r\n\r\n");
        assert!(open < Duration::from_secs(3), "open for {open:?}");
    }

    #[test]
    fn stalled_clients_get_408_and_free_their_slots() {
        let addr = echo_with(SHORT);
        let stalled: Vec<TcpStream> = (0..MAX_CONNECTIONS)
            .map(|i| {
                let mut stream = TcpStream::connect(addr).unwrap();
                let partial: &[u8] = if i % 2 == 0 {
                    b"GET / HTTP/1.1\r\nHost"
                } else {
                    b"POST / HTTP/1.1\r\nContent-Length: 4\r\n\r\nbo"
                };
                stream.write_all(partial).unwrap();
                stream
            })
            .collect();
        // All slots are taken, so the next client is turned away. It sends
        // nothing: unread request bytes would make the close a reset.
        assert!(send(addr, b"").starts_with("HTTP/1.1 503 "));
        for mut stream in stalled {
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 408 "), "{response}");
        }
        // The slots are freed right after the answers are written.
        wait_for(addr, "HTTP/1.1 200 ");
    }

    /// Sends a request until the answer starts with `status`, for at most
    /// 5 s. A refused request may end in a reset, which counts as no answer.
    fn wait_for(addr: SocketAddr, status: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let response = TcpStream::connect(addr)
                .and_then(|mut stream| {
                    stream.write_all(b"GET / HTTP/1.1\r\n\r\n")?;
                    let mut response = String::new();
                    stream.read_to_string(&mut response)?;
                    Ok(response)
                })
                .unwrap_or_default();
            if response.starts_with(status) {
                return;
            }
            assert!(Instant::now() < deadline, "{response}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn slow_readers_are_cut_off_and_free_their_slots() {
        // Far more than the socket buffers hold, so writing has to wait.
        const BIG: usize = 8 * 1024 * 1024;
        let addr = serve_with(
            "127.0.0.1:0".parse().unwrap(),
            "test",
            SHORT,
            |r: Request| {
                if r.path == "/big" {
                    Response {
                        status: 200,
                        content_type: "text/plain",
                        body: vec![b'x'; BIG],
                    }
                } else {
                    Response::empty(204)
                }
            },
        )
        .unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream.write_all(b"GET /big HTTP/1.1\r\n\r\n").unwrap();
                let stop = Arc::clone(&stop);
                thread::spawn(move || {
                    // 1 KiB every 50 ms: the response would take minutes.
                    let mut buf = [0; 1024];
                    let mut total = 0;
                    while !stop.load(Ordering::SeqCst) {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => total += n,
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                    total
                })
            })
            .collect();
        // All slots are taken, so the next client is turned away.
        assert!(send(addr, b"").starts_with("HTTP/1.1 503 "));
        // The write deadline frees the slots long before the readers are done.
        wait_for(addr, "HTTP/1.1 204 ");
        stop.store(true, Ordering::SeqCst);
        for reader in readers {
            assert!(reader.join().unwrap() < BIG);
        }
    }

    #[test]
    fn refuses_malformed_and_oversized_requests() {
        let addr = echo();
        assert!(send(addr, b"nonsense\r\n\r\n").starts_with("HTTP/1.1 400 "));
        let big = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert!(send(addr, big.as_bytes()).starts_with("HTTP/1.1 413 "));
        assert!(
            send(
                addr,
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
            )
            .starts_with("HTTP/1.1 411 ")
        );
        let long = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_LINE));
        assert!(send(addr, long.as_bytes()).starts_with("HTTP/1.1 431 "));
    }
}
