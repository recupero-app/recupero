//! A tiny HTTP server for tests: answers from a closure and records what
//! it was sent. [`TestServer::caldav`] plays a minimal `CalDAV` account.
//! Built for this crate's tests and with the `test-server` feature.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

/// A request the server was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
    /// The request body, as text.
    pub body: String,
}

/// An answer.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    #[must_use]
    pub fn status(status: u16) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    /// No answer: the connection is closed.
    #[must_use]
    pub fn hang_up() -> Self {
        Self::default()
    }

    /// A redirect to `location`.
    #[must_use]
    pub fn redirect(status: u16, location: &str) -> Self {
        Self {
            status,
            headers: vec![("Location".to_owned(), location.to_owned())],
            body: String::new(),
        }
    }

    /// A `207 Multi-Status` answer.
    #[must_use]
    pub fn multistatus(responses: &str) -> Self {
        Self {
            status: 207,
            headers: vec![(
                "Content-Type".to_owned(),
                "application/xml; charset=utf-8".to_owned(),
            )],
            body: format!(
                r#"<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">{responses}</d:multistatus>"#
            ),
        }
    }
}

type Handler = dyn Fn(&Seen) -> Reply + Send + Sync;

/// The server; it runs until the test ends.
pub struct TestServer {
    pub addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl TestServer {
    /// Starts a server on loopback that answers every request with
    /// `handler`.
    ///
    /// # Panics
    ///
    /// If it cannot listen.
    pub fn start(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let addr = listener.local_addr().expect("a bound address");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let handler: Arc<Handler> = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = Arc::clone(&log);
                let handler = Arc::clone(&handler);
                thread::spawn(move || answer(stream, &log, &*handler));
            }
        });
        Self { addr, seen }
    }

    /// A `CalDAV` account of `username` with `password` and two
    /// calendars: `/calendars/u/tasks/` for to-dos, named "Tasks", and
    /// `/calendars/u/work/` for events, named "Work". Any other path than
    /// the principal and the home is the account's base URL.
    #[must_use]
    pub fn caldav(username: &str, password: &str) -> Self {
        let expected = basic(username, password);
        Self::start(move |seen| caldav_answer(seen, &expected))
    }

    /// `http://127.0.0.1:<port>`
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The requests so far.
    #[must_use]
    pub fn seen(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// A random password for a test, so that none is written in the code.
#[must_use]
pub fn password() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    );
    format!("{:016x}", hasher.finish())
}

/// The `Authorization` header for `username` and `password`.
#[must_use]
pub fn basic(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        crate::client::base64(format!("{username}:{password}").as_bytes())
    )
}

/// What [`TestServer::caldav`] answers, for an account whose
/// `Authorization` header is `expected`.
#[must_use]
pub fn caldav_answer(seen: &Seen, expected: &str) -> Reply {
    if seen.authorization.as_deref() != Some(expected) {
        return Reply::status(401);
    }
    if seen.method != "PROPFIND" {
        return Reply::status(405);
    }
    match seen.path.as_str() {
        "/principals/u/" => Reply::multistatus(&response(
            "/principals/u/",
            "<c:calendar-home-set><d:href>/calendars/u/</d:href></c:calendar-home-set>",
        )),
        "/calendars/u/" => Reply::multistatus(&format!(
            "{}{}{}",
            response(
                "/calendars/u/",
                "<d:resourcetype><d:collection/></d:resourcetype>"
            ),
            calendar("/calendars/u/tasks/", "Tasks", "VTODO", Some("#3A87ADFF")),
            calendar("/calendars/u/work/", "Work", "VEVENT", None),
        )),
        path => Reply::multistatus(&response(
            path,
            "<d:current-user-principal><d:href>/principals/u/</d:href></d:current-user-principal>",
        )),
    }
}

fn response(href: &str, props: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

fn calendar(href: &str, name: &str, component: &str, color: Option<&str>) -> String {
    let color = color.map_or_else(String::new, |c| {
        format!(
            r#"<ic:calendar-color xmlns:ic="http://apple.com/ns/ical/">{c}</ic:calendar-color>"#
        )
    });
    response(
        href,
        &format!(
            r#"<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>{name}</d:displayname><c:supported-calendar-component-set><c:comp name="{component}"/></c:supported-calendar-component-set>{color}"#
        ),
    )
}

fn answer(stream: TcpStream, log: &Mutex<Vec<Seen>>, handler: &Handler) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return;
    };
    let mut seen = Seen {
        method: method.to_owned(),
        path: path.to_owned(),
        authorization: None,
        body: String::new(),
    };
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() {
            return;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            let value = value.trim();
            if name.eq_ignore_ascii_case("authorization") {
                seen.authorization = Some(value.to_owned());
            } else if name.eq_ignore_ascii_case("content-length") {
                length = value.parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    seen.body = String::from_utf8_lossy(&body).into_owned();
    let reply = handler(&seen);
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(seen);
    if reply.status == 0 {
        return;
    }
    let mut out = format!(
        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        let _ = write!(out, "{name}: {value}\r\n");
    }
    out.push_str("\r\n");
    out.push_str(&reply.body);
    let _ = writer.write_all(out.as_bytes());
}
