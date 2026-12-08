use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use ureq::Agent;
use ureq::http::{Method, Request};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::event::Event;
use crate::ical::{ParseError, parse_events, parse_task};
use crate::task::{DateValue, Task};
use crate::xml::{
    CALDAV, CALSERVER, DAV, PROPFIND_COLLECTION, PROPFIND_HOME_SET, PROPFIND_PRINCIPAL,
    REPORT_VTODOS, Response, parse_multistatus, report_vevents,
};

/// Redirects followed per request, all on the same host.
const MAX_REDIRECTS: usize = 5;
/// Largest response body read; a task list is far smaller.
const MAX_BODY: u64 = 64 * 1024 * 1024;

/// What went wrong talking to a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The configured URL or a URL from the server is not usable.
    Url(String),
    /// No connection, TLS failure, timeout and the like.
    Transport(String),
    /// The server answered with an unexpected HTTP status.
    Status {
        method: String,
        path: String,
        status: u16,
    },
    /// The server's answer does not make sense.
    Protocol(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Url(m) => write!(f, "invalid URL: {m}"),
            Error::Transport(m) => write!(f, "connection failed: {m}"),
            Error::Status {
                method,
                path,
                status: 401,
            } => write!(
                f,
                "{method} {path}: authentication failed (HTTP 401), check username and password"
            ),
            Error::Status {
                method,
                path,
                status,
            } => write!(f, "{method} {path}: HTTP {status}"),
            Error::Protocol(m) => write!(f, "unexpected answer: {m}"),
        }
    }
}

impl std::error::Error for Error {}

/// The HTTP agent all clients share. It verifies TLS certificates against
/// the Mozilla root certificates built into the binary, so it needs no
/// system certificate store.
#[must_use]
pub fn agent() -> Agent {
    // ring rather than aws-lc-rs: it needs no CMake and cross-compiles to
    // every image platform with clang alone. rustls deprecates its ring
    // provider only because ring has no post-quantum key exchange.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .unversioned_rustls_crypto_provider(provider)
                .root_certs(RootCerts::WebPki)
                .build(),
        )
        .http_status_as_error(false)
        // Redirects are followed by hand: same host only, method and
        // credentials kept.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .allow_non_standard_methods(true)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(60)))
        .user_agent(concat!("recupero/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent()
}

/// A calendar collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    /// Path of the collection on the server.
    pub href: String,
    pub display_name: Option<String>,
    /// Whether the collection may hold to-dos. A calendar that does not
    /// list its components may hold any.
    pub supports_vtodo: bool,
    /// Whether the collection may hold events. A calendar that does not
    /// list its components may hold any.
    pub supports_vevent: bool,
    /// Changes whenever the collection's content changes (`sync-token`, or
    /// `getctag` on servers without one).
    pub change_token: Option<String>,
}

/// One calendar object (`.ics` resource) as the server sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarObject {
    /// Path of the object on the server.
    pub href: String,
    pub etag: Option<String>,
    /// The iCalendar text.
    pub data: String,
}

/// The to-dos of one collection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tasks {
    pub tasks: Vec<Task>,
    /// Calendar objects that could not be read, with the reason.
    pub skipped: Vec<(String, ParseError)>,
}

/// The events of one collection in a time range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Events {
    pub events: Vec<Event>,
    /// Calendar objects that could not be read, with the reason.
    pub skipped: Vec<(String, ParseError)>,
}

/// A connection to one `CalDAV` account.
pub struct Client<'a> {
    agent: &'a Agent,
    /// `scheme://host[:port]`
    origin: String,
    /// Path of the configured URL, ending with `/`.
    base_path: String,
    authorization: String,
}

impl<'a> Client<'a> {
    /// `url` is the account's base URL (`http://` or `https://`). The
    /// credentials are sent with HTTP Basic authentication.
    pub fn new(agent: &'a Agent, url: &str, username: &str, password: &str) -> Result<Self, Error> {
        let (origin, base_path) = base(url)?;
        Ok(Self {
            agent,
            origin,
            base_path,
            authorization: format!(
                "Basic {}",
                base64(format!("{username}:{password}").as_bytes())
            ),
        })
    }

    /// Finds the user's calendars that can hold to-dos: principal, then
    /// calendar home, then its calendars (RFC 4791, 6.2.1; RFC 5397).
    pub fn task_lists(&self) -> Result<Vec<Collection>, Error> {
        let principal = self.principal()?;
        let home = self.home_set(&principal)?;
        let responses = self.multistatus("PROPFIND", &home, "1", PROPFIND_COLLECTION)?;
        let mut lists: Vec<Collection> = responses
            .iter()
            .filter_map(|r| self.calendar(r))
            .filter(|c| c.supports_vtodo)
            .collect();
        lists.sort_by(|a, b| a.href.cmp(&b.href));
        Ok(lists)
    }

    /// Reads one collection's properties. Fails if it is not a calendar.
    pub fn collection(&self, path: &str) -> Result<Collection, Error> {
        let responses = self.multistatus("PROPFIND", path, "0", PROPFIND_COLLECTION)?;
        responses
            .iter()
            .find_map(|r| self.calendar(r))
            .ok_or_else(|| Error::Protocol(format!("{path} is not a calendar collection")))
    }

    /// Reads all to-dos of a collection.
    pub fn tasks(&self, path: &str) -> Result<Tasks, Error> {
        let mut out = Tasks::default();
        for object in self.vtodo_objects(path)? {
            match parse_task(&object.href, object.etag.as_deref(), &object.data) {
                Ok(Some(task)) => out.tasks.push(task),
                Ok(None) => {}
                Err(e) => out.skipped.push((object.href, e)),
            }
        }
        out.tasks.sort_by(|a, b| a.uid.cmp(&b.uid));
        Ok(out)
    }

    /// Reads the calendar objects of a collection that hold a to-do,
    /// unparsed (`REPORT calendar-query`, RFC 4791, 7.8).
    pub fn vtodo_objects(&self, path: &str) -> Result<Vec<CalendarObject>, Error> {
        let responses = self.multistatus("REPORT", path, "1", REPORT_VTODOS)?;
        Ok(responses
            .iter()
            .filter_map(|response| {
                let data = response.text(CALDAV, "calendar-data")?;
                Some(CalendarObject {
                    href: self
                        .resolve(&response.href)
                        .unwrap_or_else(|_| response.href.clone()),
                    etag: response.text(DAV, "getetag").map(str::to_owned),
                    data: data.to_owned(),
                })
            })
            .collect())
    }

    /// Reads the events of a collection that overlap `start..end`. The
    /// server expands recurring events into their occurrences in that range
    /// (RFC 4791, 9.6.5), so each occurrence is an [`Event`] of its own.
    /// Sorted by `UID`, href and start.
    pub fn events(&self, path: &str, start: Timestamp, end: Timestamp) -> Result<Events, Error> {
        let body = report_vevents(&utc_basic(start), &utc_basic(end));
        let responses = self.multistatus("REPORT", path, "1", &body)?;
        let mut out = Events::default();
        for response in &responses {
            let Some(data) = response.text(CALDAV, "calendar-data") else {
                continue;
            };
            let href = self
                .resolve(&response.href)
                .unwrap_or_else(|_| response.href.clone());
            match parse_events(&href, data) {
                Ok(events) => out.events.extend(events),
                Err(e) => out.skipped.push((href, e)),
            }
        }
        out.events.sort_by(|a, b| {
            (&a.uid, &a.href, sort_key(a.start)).cmp(&(&b.uid, &b.href, sort_key(b.start)))
        });
        Ok(out)
    }

    fn principal(&self) -> Result<String, Error> {
        // The error to report: the first one, unless a later one says more
        // than "no WebDAV here" (404/405), e.g. a refused redirect.
        let mut error: Option<Error> = None;
        for path in [self.base_path.as_str(), "/.well-known/caldav"] {
            match self.multistatus("PROPFIND", path, "0", PROPFIND_PRINCIPAL) {
                Ok(responses) => {
                    if let Some(href) = responses
                        .iter()
                        .find_map(|r| r.href_in(DAV, "current-user-principal"))
                    {
                        return self.resolve(href);
                    }
                }
                // Wrong credentials will not get better elsewhere.
                Err(e @ Error::Status { status: 401, .. }) => return Err(e),
                Err(e) => {
                    let uninformative = |e: &Error| {
                        matches!(
                            e,
                            Error::Status {
                                status: 404 | 405,
                                ..
                            }
                        )
                    };
                    if error.as_ref().is_none_or(uninformative) && !uninformative(&e) {
                        error = Some(e);
                    } else {
                        error.get_or_insert(e);
                    }
                }
            }
        }
        Err(error.unwrap_or_else(|| {
            Error::Protocol(format!(
                "no current-user-principal at {} or /.well-known/caldav",
                self.base_path
            ))
        }))
    }

    fn home_set(&self, principal: &str) -> Result<String, Error> {
        let responses = self.multistatus("PROPFIND", principal, "0", PROPFIND_HOME_SET)?;
        let href = responses
            .iter()
            .find_map(|r| r.href_in(CALDAV, "calendar-home-set"))
            .ok_or_else(|| Error::Protocol(format!("no calendar-home-set for {principal}")))?;
        self.resolve(href)
    }

    fn calendar(&self, response: &Response) -> Option<Collection> {
        if !response
            .prop(DAV, "resourcetype")
            .is_some_and(|p| p.has_child(CALDAV, "calendar"))
        {
            return None;
        }
        let components = response
            .prop(CALDAV, "supported-calendar-component-set")
            .map_or_default(|p| p.components.as_slice());
        Some(Collection {
            href: self.resolve(&response.href).ok()?,
            display_name: response.text(DAV, "displayname").map(str::to_owned),
            supports_vtodo: components.is_empty() || components.iter().any(|c| c == "VTODO"),
            supports_vevent: components.is_empty() || components.iter().any(|c| c == "VEVENT"),
            change_token: response
                .text(DAV, "sync-token")
                .or_else(|| response.text(CALSERVER, "getctag"))
                .map(str::to_owned),
        })
    }

    /// Sends a `WebDAV` request and parses the `207 Multi-Status` answer.
    fn multistatus(
        &self,
        method: &str,
        path: &str,
        depth: &str,
        body: &str,
    ) -> Result<Vec<Response>, Error> {
        let mut path = path.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            let request = Request::builder()
                .method(
                    Method::from_bytes(method.as_bytes()).map_err(|e| Error::Url(e.to_string()))?,
                )
                .uri(format!("{}{path}", self.origin))
                .header("Authorization", &self.authorization)
                .header("Depth", depth)
                .header("Content-Type", "application/xml; charset=utf-8")
                .body(body)
                .map_err(|e| Error::Url(e.to_string()))?;
            let mut response = self
                .agent
                .run(request)
                .map_err(|e| Error::Transport(e.to_string()))?;
            let status = response.status().as_u16();
            match status {
                207 => {
                    let text = response
                        .body_mut()
                        .with_config()
                        .limit(MAX_BODY)
                        .read_to_string()
                        .map_err(|e| Error::Transport(e.to_string()))?;
                    return parse_multistatus(&text)
                        .map_err(|e| Error::Protocol(format!("{method} {path}: {e}")));
                }
                301 | 302 | 307 | 308 => {
                    let location = response
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| {
                            Error::Protocol(format!("{method} {path}: redirect without Location"))
                        })?;
                    path = self.resolve(location)?;
                }
                _ => {
                    return Err(Error::Status {
                        method: method.to_owned(),
                        path,
                        status,
                    });
                }
            }
        }
        Err(Error::Protocol(format!("{method}: too many redirects")))
    }

    fn resolve(&self, href: &str) -> Result<String, Error> {
        resolve(&self.origin, &self.base_path, href)
    }
}

/// Splits the account's base URL into origin and a base path that ends
/// with `/`.
fn base(url: &str) -> Result<(String, String), Error> {
    let (origin, path) = split_url(url)?;
    let base_path = if path.ends_with('/') {
        path
    } else {
        format!("{path}/")
    };
    Ok((origin, base_path))
}

/// Turns an href from the server into a path on the server at `origin`.
/// Relative hrefs count from `base_path`. Hrefs to another origin (host,
/// port or scheme) are refused, so credentials never leave the account's
/// server.
fn resolve(origin: &str, base_path: &str, href: &str) -> Result<String, Error> {
    if href.contains("://") {
        let (other, path) = split_url(href)?;
        if other.eq_ignore_ascii_case(origin) {
            Ok(path)
        } else {
            Err(Error::Url(format!(
                "the server points to another host ({other}), which is not followed"
            )))
        }
    } else if href.starts_with('/') {
        Ok(href.to_owned())
    } else {
        Ok(format!("{base_path}{href}"))
    }
}

/// Splits `scheme://authority/path` into `scheme://authority` and `/path`.
fn split_url(url: &str) -> Result<(String, String), Error> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| Error::Url(format!("{url:?} has no scheme")))?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err(Error::Url(format!(
            "{url:?}: only http and https are supported"
        )));
    }
    if rest.contains(['?', '#']) {
        return Err(Error::Url(format!(
            "{url:?} must not have a query or fragment"
        )));
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(Error::Url(format!(
            "{url:?} needs a host and no credentials in the URL"
        )));
    }
    Ok((
        format!("{}://{authority}", scheme.to_ascii_lowercase()),
        path.to_owned(),
    ))
}

/// A point in time in UTC basic format, `YYYYMMDDTHHMMSSZ`, as `CalDAV`
/// time ranges want it. Fractions of a second are cut off.
fn utc_basic(t: Timestamp) -> String {
    TimeZone::UTC
        .to_datetime(t)
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string()
}

/// A start that sorts in a fixed order without a time zone: instants by
/// their UTC wall-clock time, dates at midnight.
fn sort_key(start: DateValue) -> jiff::civil::DateTime {
    match start {
        DateValue::Instant(t) => TimeZone::UTC.to_datetime(t),
        DateValue::Floating(dt) => dt,
        DateValue::Date(d) => d.to_datetime(jiff::civil::Time::midnight()),
    }
}

fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"alex:recupero-dev"), "YWxleDpyZWN1cGVyby1kZXY=");
    }

    #[test]
    fn formats_time_ranges_in_utc() {
        let t: Timestamp = "2027-03-28T01:30:00.75+01:00".parse().unwrap();
        assert_eq!(utc_basic(t), "20270328T003000Z");
    }

    #[test]
    fn splits_urls() {
        assert_eq!(
            split_url("HTTPS://dav.example.org:8443/dav.php").unwrap(),
            (
                "https://dav.example.org:8443".to_owned(),
                "/dav.php".to_owned()
            )
        );
        assert_eq!(
            split_url("http://127.0.0.1:8800").unwrap().1,
            "/".to_owned()
        );
        for bad in [
            "dav.example.org",
            "ftp://x/",
            "https:///x",
            "https://u:p@x/",
            "https://x/?a",
        ] {
            assert!(split_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn base_path_ends_with_a_slash() {
        let (origin, path) = base("https://dav.example.org/dav.php").unwrap();
        assert_eq!(origin, "https://dav.example.org");
        assert_eq!(path, "/dav.php/");
        assert_eq!(base("https://dav.example.org").unwrap().1, "/");
        assert_eq!(
            base("https://dav.example.org/dav.php/").unwrap().1,
            "/dav.php/"
        );
    }

    #[test]
    fn resolves_hrefs_on_the_same_host_only() {
        let resolve = |href| resolve("https://dav.example.org", "/dav.php/", href);
        assert_eq!(resolve("/x/").unwrap(), "/x/");
        assert_eq!(resolve("https://DAV.example.org/y/").unwrap(), "/y/");
        assert_eq!(resolve("https://dav.example.org").unwrap(), "/");
        assert_eq!(resolve("calendars/").unwrap(), "/dav.php/calendars/");
        // A scheme-relative href stays a path on the same host.
        assert_eq!(resolve("//evil.example/x").unwrap(), "//evil.example/x");
        for other in [
            "https://evil.example/",
            "http://dav.example.org/",
            "https://dav.example.org:8443/",
            "https://dav.example.org.evil.example/",
            "https://dav.example.org@evil.example/",
            "ftp://dav.example.org/",
        ] {
            assert!(resolve(other).is_err(), "{other}");
        }
    }
}
