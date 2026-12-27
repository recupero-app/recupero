use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use ureq::Agent;
use ureq::http::{Method, Request};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

#[cfg(doc)]
use crate::event::Event;
use crate::ical::parse_task;
use crate::recur::parse_events_in;
use crate::task::DateValue;
use crate::xml::{
    CALDAV, DAV, PROPFIND_ETAG, REPORT_VTODOS, Response, parse_multistatus_with_token,
    report_vevents,
};

/// Redirects followed per request, all on the same host.
const MAX_REDIRECTS: usize = 5;
/// Parts read of one `sync-collection` answer the server cuts short (HTTP
/// 507), before the `ETag`s are compared instead.
const MAX_SYNC_PARTS: usize = 100;
/// Hrefs asked for in one `calendar-multiget`.
const MULTIGET_CHUNK: usize = 100;

mod changes;
mod discovery;
mod error;
mod types;

pub use error::Error;
pub use types::{CalendarObject, Collection, Condition, Content, Delta, Events, Fallback, Tasks};

use error::transport;
use types::{
    EXPAND_BROKEN, EXPAND_PROBES, Member, PROBE_END, PROBE_START, SKIPPED, UNEXPANDED,
    expansion_broken,
};

/// Largest response body read; a task list is far smaller.
const MAX_BODY: u64 = 64 * 1024 * 1024;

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

/// A connection to one `CalDAV` account.
pub struct Client<'a> {
    agent: &'a Agent,
    /// `scheme://host[:port]`
    origin: String,
    /// Path of the configured URL, ending with `/`.
    base_path: String,
    authorization: String,
    /// Whether the server is asked to expand recurring events.
    expand: bool,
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
            expand: true,
        })
    }

    /// Never asks the server to expand recurring events, for a calendar it
    /// is known to fail on that for: [`Client::events`] and
    /// [`Client::delta`] fetch the objects as they are, and recurring
    /// events are expanded by [`parse_events_in`](crate::parse_events_in).
    #[must_use]
    pub fn without_expansion(mut self) -> Self {
        self.expand = false;
        self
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

    /// Reads all to-dos of a collection, unparsed, as a [`Delta`] from
    /// nothing: one request, unless the server fails on it (HTTP 5xx). The
    /// members are then listed and fetched as [`Client::delta`] does, which
    /// finds the objects the server fails on.
    pub fn all_todos(&self, path: &str) -> Result<Delta, Error> {
        match self.vtodo_objects(path) {
            Ok(changed) => Ok(Delta {
                changed,
                ..Delta::default()
            }),
            Err(error) if error.is_server_error() => {
                let mut delta = self.delta(path, Content::Todos, None, &BTreeMap::new())?;
                delta.fallbacks.insert(
                    0,
                    Fallback {
                        request: "REPORT calendar-query with data",
                        status: status_of(&error),
                        object: None,
                        instead: "read by calendar-multiget instead",
                    },
                );
                Ok(delta)
            }
            Err(error) => Err(error),
        }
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
    ///
    /// If the server fails on that report (HTTP 5xx), as servers do when
    /// they cannot expand one of the objects, the events are listed
    /// without their data and fetched with `calendar-multiget`, split
    /// until the objects the server fails on are found; those are read
    /// without expansion or, failing that, skipped. One broken object thus
    /// costs its own events only. [`Events::fallbacks`] tells what failed.
    ///
    /// If the server fails on expansion as such (a request for a range
    /// without events fails too), everything is read without expansion.
    /// Recurring events are then expanded here
    /// ([`parse_events_in`](crate::parse_events_in)), as they are anyway
    /// for objects the server sent unexpanded. With
    /// [`Client::without_expansion`] the server is not asked to expand.
    pub fn events(&self, path: &str, start: Timestamp, end: Timestamp) -> Result<Events, Error> {
        let (from, to) = (utc_basic(start), utc_basic(end));
        let mut out = Events::default();
        let first = self
            .expand
            .then(|| self.multistatus("REPORT", path, "1", &report_vevents(&from, &to)));
        let objects = match first {
            Some(Ok(responses)) => self.objects(&responses),
            Some(Err(error)) if !error.is_server_error() => return Err(error),
            Some(Err(error)) => {
                out.fallbacks.push(Fallback {
                    request: "REPORT calendar-query with expand",
                    status: status_of(&error),
                    object: None,
                    instead: "read by calendar-multiget instead",
                });
                // Whether the server fails on expansion as such: asked for a
                // range without events, it has no object to fail on.
                let expand = match self.multistatus(
                    "REPORT",
                    path,
                    "1",
                    &report_vevents(PROBE_START, PROBE_END),
                ) {
                    Err(probe) if probe.is_server_error() => {
                        out.fallbacks.push(Fallback {
                            request: "REPORT calendar-query with expand",
                            status: status_of(&probe),
                            object: None,
                            instead: EXPAND_BROKEN,
                        });
                        None
                    }
                    _ => Some((from.as_str(), to.as_str())),
                };
                self.list_and_fetch(path, &from, &to, expand, &mut out)?
            }
            None => self.list_and_fetch(path, &from, &to, None, &mut out)?,
        };
        for object in objects {
            match parse_events_in(&object.href, &object.data, start, end) {
                Ok(events) => out.events.extend(events.into_iter().map(|mut e| {
                    e.etag.clone_from(&object.etag);
                    e
                })),
                Err(e) => out.skipped.push((object.href, e)),
            }
        }
        out.events.sort_by(|a, b| {
            (&a.uid, &a.href, sort_key(a.start)).cmp(&(&b.uid, &b.href, sort_key(b.start)))
        });
        Ok(out)
    }

    /// Writes a calendar object, only if `condition` holds, and returns its
    /// new `ETag` if the server tells it. A failed condition is
    /// [`Error::Status`] with status 412: someone else changed the object.
    pub fn put(
        &self,
        href: &str,
        ics: &str,
        condition: Condition<'_>,
    ) -> Result<Option<String>, Error> {
        let (name, value) = match condition {
            Condition::Absent => ("If-None-Match", "*"),
            Condition::Matches(etag) => ("If-Match", etag),
        };
        let response = self.send(
            "PUT",
            href,
            &[
                (name, value),
                ("Content-Type", "text/calendar; charset=utf-8"),
            ],
            ics,
        )?;
        match response.status().as_u16() {
            200 | 201 | 204 => Ok(response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)),
            status => Err(Error::Status {
                method: "PUT".to_owned(),
                path: href.to_owned(),
                status,
            }),
        }
    }

    /// Deletes a calendar object, only if its `ETag` is still `etag`. An
    /// object that is already gone counts as deleted.
    pub fn delete(&self, href: &str, etag: &str) -> Result<(), Error> {
        let response = self.send("DELETE", href, &[("If-Match", etag)], "")?;
        match response.status().as_u16() {
            200 | 202 | 204 | 404 | 410 => Ok(()),
            status => Err(Error::Status {
                method: "DELETE".to_owned(),
                path: href.to_owned(),
                status,
            }),
        }
    }

    /// A calendar object as it is now; `None` if it is gone.
    pub fn get(&self, href: &str) -> Result<Option<CalendarObject>, Error> {
        let mut response = self.send("GET", href, &[], "")?;
        match response.status().as_u16() {
            200 => {
                let etag = response
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let data = response
                    .body_mut()
                    .with_config()
                    .limit(MAX_BODY)
                    .read_to_string()
                    .map_err(|e| transport(&e))?;
                Ok(Some(CalendarObject {
                    href: href.to_owned(),
                    etag,
                    data,
                }))
            }
            404 | 410 => Ok(None),
            status => Err(Error::Status {
                method: "GET".to_owned(),
                path: href.to_owned(),
                status,
            }),
        }
    }

    /// The current `ETag` of a calendar object; `None` if it is gone.
    pub fn etag(&self, href: &str) -> Result<Option<String>, Error> {
        match self.multistatus("PROPFIND", href, "0", PROPFIND_ETAG) {
            Ok(responses) => Ok(responses
                .iter()
                .find_map(|r| r.text(DAV, "getetag"))
                .map(str::to_owned)),
            Err(Error::Status { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Sends one request to `path` as it is, without following redirects:
    /// writes go to hrefs the server gave out itself.
    fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<ureq::http::Response<ureq::Body>, Error> {
        let mut request = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).map_err(|e| Error::Url(e.to_string()))?)
            .uri(format!("{}{path}", self.origin))
            .header("Authorization", &self.authorization);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request.body(body).map_err(|e| Error::Url(e.to_string()))?;
        self.agent.run(request).map_err(|e| transport(&e))
    }

    /// Sends a `WebDAV` request and parses the `207 Multi-Status` answer.
    fn multistatus(
        &self,
        method: &str,
        path: &str,
        depth: &str,
        body: &str,
    ) -> Result<Vec<Response>, Error> {
        self.multistatus_with_token(method, path, depth, body)
            .map(|(responses, _)| responses)
    }

    /// [`Client::multistatus`], plus the answer's `sync-token`.
    fn multistatus_with_token(
        &self,
        method: &str,
        path: &str,
        depth: &str,
        body: &str,
    ) -> Result<(Vec<Response>, Option<String>), Error> {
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
            let mut response = self.agent.run(request).map_err(|e| transport(&e))?;
            let status = response.status().as_u16();
            match status {
                207 => {
                    let text = response
                        .body_mut()
                        .with_config()
                        .limit(MAX_BODY)
                        .read_to_string()
                        .map_err(|e| transport(&e))?;
                    return parse_multistatus_with_token(&text)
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
                    // Only on the same origin, where the credentials
                    // were meant to go.
                    path = self
                        .resolve(location)
                        .map_err(|_| Error::Redirect(format!("{method}: to another host")))?;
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
        Err(Error::Redirect(format!("{method}: too many redirects")))
    }

    fn resolve(&self, href: &str) -> Result<String, Error> {
        resolve(&self.origin, &self.base_path, href)
    }
}

/// The time range of [`Content::Events`] in the form of a request body.
fn range_of(content: Content) -> Option<(String, String)> {
    match content {
        Content::Todos => None,
        Content::Events { start, end } => Some((utc_basic(start), utc_basic(end))),
    }
}

/// The HTTP status of an [`Error::Status`], 0 for any other error.
fn status_of(error: &Error) -> u16 {
    match error {
        Error::Status { status, .. } => *status,
        _ => 0,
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

pub(crate) fn base64(input: &[u8]) -> String {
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
            split_url("HTTPS://dav.example.test:8443/dav.php").unwrap(),
            (
                "https://dav.example.test:8443".to_owned(),
                "/dav.php".to_owned()
            )
        );
        assert_eq!(
            split_url("http://127.0.0.1:8800").unwrap().1,
            "/".to_owned()
        );
        for bad in [
            "dav.example.test",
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
        let (origin, path) = base("https://dav.example.test/dav.php").unwrap();
        assert_eq!(origin, "https://dav.example.test");
        assert_eq!(path, "/dav.php/");
        assert_eq!(base("https://dav.example.test").unwrap().1, "/");
        assert_eq!(
            base("https://dav.example.test/dav.php/").unwrap().1,
            "/dav.php/"
        );
    }

    #[test]
    fn resolves_hrefs_on_the_same_host_only() {
        let resolve = |href| resolve("https://dav.example.test", "/dav.php/", href);
        assert_eq!(resolve("/x/").unwrap(), "/x/");
        assert_eq!(resolve("https://DAV.example.test/y/").unwrap(), "/y/");
        assert_eq!(resolve("https://dav.example.test").unwrap(), "/");
        assert_eq!(resolve("calendars/").unwrap(), "/dav.php/calendars/");
        // A scheme-relative href stays a path on the same host.
        assert_eq!(resolve("//evil.test/x").unwrap(), "//evil.test/x");
        for other in [
            "https://evil.test/",
            "http://dav.example.test/",
            "https://dav.example.test:8443/",
            "https://dav.example.test.evil.test/",
            "https://dav.example.test@evil.test/",
            "ftp://dav.example.test/",
        ] {
            assert!(resolve(other).is_err(), "{other}");
        }
    }

    use std::fmt::Write as _;

    use crate::test_server::{Reply, TestServer, basic, caldav_answer, password};

    #[test]
    fn a_redirect_to_another_host_is_not_followed() {
        let secret = password();
        let foreign = TestServer::start(|_| Reply::status(500));
        let target = format!("{}/steal/", foreign.url());
        let origin = TestServer::start(move |_| Reply::redirect(301, &target));
        let agent = agent();
        let client = Client::new(&agent, &origin.url(), "u", &secret).unwrap();
        assert!(matches!(client.home(), Err(Error::Redirect(_))));
        assert!(foreign.seen().is_empty(), "{:?}", foreign.seen());
        // The base path and /.well-known/caldav, nothing else.
        assert_eq!(origin.seen().len(), 2);
    }

    #[test]
    fn a_redirect_to_another_name_or_scheme_of_the_same_server_is_not_followed() {
        let secret = password();
        for scheme_and_host in ["http://localhost", "https://127.0.0.1"] {
            // The port is known once the server listens: the redirect
            // points to the same port under another name or scheme.
            let port = std::sync::Arc::new(std::sync::OnceLock::<u16>::new());
            let known = std::sync::Arc::clone(&port);
            let origin = TestServer::start(move |seen| {
                if seen.path == "/dav/" {
                    return Reply::status(500);
                }
                let port = known.get().copied().unwrap_or_default();
                Reply::redirect(308, &format!("{scheme_and_host}:{port}/dav/"))
            });
            port.set(origin.addr.port()).unwrap();
            let agent = agent();
            let client = Client::new(&agent, &origin.url(), "u", &secret).unwrap();
            assert!(matches!(client.home(), Err(Error::Redirect(_))));
            assert!(origin.seen().iter().all(|s| s.path != "/dav/"));
        }
    }

    #[test]
    fn a_redirect_on_the_same_host_keeps_the_credentials() {
        let secret = password();
        let expected = basic("u", &secret);
        let server = TestServer::start(move |seen| {
            if seen.path == "/" {
                Reply::redirect(301, "/dav/")
            } else {
                caldav_answer(seen, &expected)
            }
        });
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &secret).unwrap();
        assert_eq!(client.home().unwrap(), "/calendars/u/");
        let seen = server.seen();
        assert_eq!(seen[1].path, "/dav/");
        assert!(
            seen.iter()
                .all(|s| s.authorization.as_deref() == Some(basic("u", &secret).as_str()))
        );
    }

    #[test]
    fn reads_the_color_of_calendars() {
        let secret = password();
        let expected = basic("u", &secret);
        let server = TestServer::start(move |seen| caldav_answer(seen, &expected));
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &secret).unwrap();
        let calendars = client.calendars().unwrap();
        let colors: Vec<_> = calendars
            .iter()
            .map(|c| (c.href.as_str(), c.color.as_deref()))
            .collect();
        assert_eq!(
            colors,
            [
                ("/calendars/u/tasks/", Some("steelblue")),
                ("/calendars/u/work/", None)
            ]
        );
        assert!(
            server.seen()[2]
                .body
                .contains(r#"xmlns:ic="http://apple.com/ns/ical/""#)
        );
    }

    #[test]
    fn redirects_are_followed_a_few_times_only() {
        let secret = password();
        let server = TestServer::start(|seen| {
            let n: u32 = seen.path.trim_matches('/').parse().unwrap_or(0);
            Reply::redirect(302, &format!("/{}/", n + 1))
        });
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &secret).unwrap();
        assert!(matches!(client.home(), Err(Error::Redirect(_))));
        // The base path and /.well-known/caldav, each with its redirects.
        assert_eq!(server.seen().len(), 2 * (MAX_REDIRECTS + 1));
    }

    #[test]
    fn tells_tls_failures_from_other_transport_errors() {
        assert!(matches!(
            transport(&ureq::Error::Tls("bad certificate")),
            Error::Tls(_)
        ));
        assert!(matches!(
            transport(&ureq::Error::ConnectionFailed),
            Error::Transport(_)
        ));
        let rustls = std::io::Error::other(rustls::Error::InvalidCertificate(
            rustls::CertificateError::UnknownIssuer,
        ));
        assert!(matches!(transport(&ureq::Error::Io(rustls)), Error::Tls(_)));
    }

    /// A server that, like sabre/dav with an object it cannot expand,
    /// fails (HTTP 500) on every report with `<c:expand>` that covers
    /// `bad.ics`, and on any report that covers `broken.ics`.
    fn failing_server(etags_fail: bool) -> TestServer {
        let event = |uid: &str, rrule: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\n{rrule}END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let data = |href: &str, ics: String| {
            format!(
                "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>\"{href}\"</d:getetag><c:calendar-data>{ics}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
            )
        };
        let listing = |hrefs: &[&str]| {
            hrefs.iter().fold(String::new(), |mut out, h| {
                let _ = write!(
                    out,
                    "<d:response><d:href>{h}</d:href><d:propstat><d:prop><d:getetag>\"{h}\"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                );
                out
            })
        };
        TestServer::start(move |seen| {
            let body = &seen.body;
            let objects = [
                "/cal/good.ics",
                "/cal/bad.ics",
                "/cal/broken.ics",
                "/cal/todo.ics",
            ];
            if seen.method == "PROPFIND" {
                let mut all = vec!["/cal/"];
                all.extend(objects);
                return Reply::multistatus(&listing(&all));
            }
            if body.contains("calendar-query") {
                // Expansion as such works: a range without events is fine.
                if body.contains(PROBE_START) {
                    return Reply::multistatus("");
                }
                if body.contains("<c:expand") || etags_fail {
                    return Reply::status(500);
                }
                return Reply::multistatus(&listing(&objects[..3]));
            }
            // calendar-multiget
            let asked: Vec<&str> = objects
                .iter()
                .copied()
                .filter(|h| body.contains(h))
                .collect();
            if asked.contains(&"/cal/broken.ics")
                || (asked.contains(&"/cal/bad.ics") && body.contains("<c:expand"))
            {
                return Reply::status(500);
            }
            let mut out = String::new();
            for href in asked {
                let ics = match href {
                    "/cal/good.ics" => event("good", ""),
                    "/cal/bad.ics" => event("bad", "RRULE:FREQ=DAILY;COUNT=3\r\n"),
                    _ => "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:t\r\nEND:VTODO\r\nEND:VCALENDAR\r\n".to_owned(),
                };
                out.push_str(&data(href, ics));
            }
            Reply::multistatus(&out)
        })
    }

    fn range() -> (Timestamp, Timestamp) {
        (
            "2027-01-01T00:00:00Z".parse().unwrap(),
            "2027-01-31T00:00:00Z".parse().unwrap(),
        )
    }

    #[test]
    fn one_object_the_server_cannot_expand_costs_only_its_own_events() {
        for etags_fail in [false, true] {
            let server = failing_server(etags_fail);
            let agent = agent();
            let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
            let (start, end) = range();
            let read = client.events("/cal/", start, end).unwrap();
            let uids: Vec<&str> = read.events.iter().map(|e| e.uid.as_str()).collect();
            // The server could not expand it; the client did: DAILY;COUNT=3.
            assert_eq!(
                uids,
                ["bad", "bad", "bad", "good"],
                "etags_fail={etags_fail}"
            );
            assert!(read.events.iter().all(|e| !e.recurring));
            assert_eq!(read.skipped.len(), 1);
            assert_eq!(read.skipped[0].0, "/cal/broken.ics");
            let text = read
                .fallbacks
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("calendar-query with expand: HTTP 500"),
                "{text}"
            );
            assert!(text.contains("read it without expansion"), "{text}");
            assert!(text.contains("; skipped"), "{text}");
            assert_eq!(text.contains("listed by PROPFIND"), etags_fail, "{text}");
            assert!(!text.contains("/cal/"), "no paths in the messages: {text}");
            let named: Vec<(&str, bool)> = read
                .fallbacks
                .iter()
                .filter_map(|f| Some((f.object.as_deref()?, f.skipped())))
                .collect();
            assert_eq!(
                named,
                [("/cal/bad.ics", false), ("/cal/broken.ics", true)],
                "the fallbacks on one object name it"
            );
        }
    }

    /// A list of to-dos `/cal/a.ics` to `/cal/c.ics`, each with the `ETag`
    /// `"1"`, whose reports are first answered by `special`.
    fn todo_server(special: impl Fn(&str) -> Option<Reply> + Send + Sync + 'static) -> TestServer {
        TestServer::start(move |seen| {
            if let Some(reply) = special(&seen.body) {
                return reply;
            }
            let listing = seen.body.contains("calendar-query");
            let mut out = String::new();
            for href in ["/cal/a.ics", "/cal/b.ics", "/cal/c.ics"] {
                if listing || seen.body.contains(href) {
                    let _ = write!(
                        out,
                        "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>\"1\"</d:getetag><c:calendar-data>{href}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    );
                }
            }
            Reply::multistatus(&out)
        })
    }

    fn hrefs(delta: &Delta) -> Vec<&str> {
        delta.changed.iter().map(|o| o.href.as_str()).collect()
    }

    #[test]
    fn a_first_read_the_server_fails_on_is_done_object_by_object() {
        let server = todo_server(|body| {
            let data = body.contains("calendar-query") && body.contains("calendar-data");
            (data || body.contains("/cal/b.ics")).then(|| Reply::status(500))
        });
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
        let read = client.all_todos("/cal/").unwrap();
        assert_eq!(hrefs(&read), ["/cal/a.ics", "/cal/c.ics"]);
        assert_eq!(read.failed.len(), 1);
        assert_eq!(read.failed[0].0, "/cal/b.ics");
        assert!(
            read.fallbacks[0]
                .to_string()
                .starts_with("REPORT calendar-query with data: HTTP 500"),
            "{:?}",
            read.fallbacks
        );

        // Without a failure it is one request.
        let server = todo_server(|_| None);
        let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
        let read = client.all_todos("/cal/").unwrap();
        assert_eq!(read.changed.len(), 3);
        assert!(read.failed.is_empty() && read.fallbacks.is_empty());
        assert_eq!(server.seen().len(), 1);
    }

    fn known_todos() -> BTreeMap<String, Option<String>> {
        ["/cal/a.ics", "/cal/b.ics", "/cal/gone.ics"]
            .map(|h| (h.to_owned(), Some("\"0\"".to_owned())))
            .into()
    }

    #[test]
    fn a_list_of_changes_cut_short_is_read_on() {
        // Two parts: the first ends with a 507 for the collection itself.
        let server = todo_server(|body| {
            let part = |changes: &str, token: &str| {
                Some(Reply::multistatus(&format!(
                    "{changes}<d:sync-token>{token}</d:sync-token>"
                )))
            };
            let changed = |href: &str| {
                format!(
                    "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>\"1\"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                )
            };
            let status = |href: &str, status: &str| {
                format!(
                    "<d:response><d:href>{href}</d:href><d:status>HTTP/1.1 {status}</d:status></d:response>"
                )
            };
            if body.contains(">t0<") {
                let cut = status("/cal/", "507 Insufficient Storage");
                part(&format!("{}{cut}", changed("/cal/a.ics")), "t1")
            } else if body.contains(">t1<") {
                let gone = status("/cal/gone.ics", "404 Not Found");
                part(&format!("{}{gone}", changed("/cal/b.ics")), "t2")
            } else {
                None
            }
        });
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
        let delta = client
            .delta("/cal/", Content::Todos, Some("t0"), &known_todos())
            .unwrap();
        assert!(delta.incremental);
        assert_eq!(delta.sync_token.as_deref(), Some("t2"));
        assert_eq!(hrefs(&delta), ["/cal/a.ics", "/cal/b.ics"]);
        assert_eq!(delta.removed, ["/cal/gone.ics"]);
        assert_eq!(server.seen().len(), 3, "two parts and the multiget");
    }

    #[test]
    fn a_failed_sync_collection_is_told_and_the_etags_are_compared() {
        // A plain failure, an answer that is always cut short at the same
        // token, and one cut short without a token to go on from.
        let cut = "<d:response><d:href>/cal/</d:href><d:status>HTTP/1.1 507 Insufficient Storage</d:status></d:response>";
        let stuck = format!("{cut}<d:sync-token>t0</d:sync-token>");
        for (reply, text) in [
            (Reply::status(500), "HTTP 500"),
            (Reply::status(507), "HTTP 507"),
            (Reply::multistatus(&stuck), "cuts its list of changes short"),
            (Reply::multistatus(cut), "cuts its list of changes short"),
        ] {
            let server =
                todo_server(move |body| body.contains("sync-collection").then(|| reply.clone()));
            let agent = agent();
            let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
            let delta = client
                .delta("/cal/", Content::Todos, Some("t0"), &known_todos())
                .unwrap();
            assert!(!delta.incremental);
            let error = delta.sync_error.as_ref().unwrap().to_string();
            assert!(error.contains(text), "{error}");
            assert_eq!(hrefs(&delta), ["/cal/a.ics", "/cal/b.ics", "/cal/c.ics"]);
            assert_eq!(delta.removed, ["/cal/gone.ics"]);
        }
    }

    #[test]
    fn a_delta_keeps_objects_the_server_fails_on() {
        let server = failing_server(true);
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
        let (start, end) = range();
        let known: BTreeMap<String, Option<String>> =
            [("/cal/broken.ics".to_owned(), Some("\"old\"".to_owned()))].into();
        let delta = client
            .delta("/cal/", Content::Events { start, end }, None, &known)
            .unwrap();
        let changed: Vec<&str> = delta.changed.iter().map(|o| o.href.as_str()).collect();
        assert_eq!(changed, ["/cal/good.ics", "/cal/bad.ics", "/cal/todo.ics"]);
        assert_eq!(delta.failed.len(), 1);
        assert_eq!(delta.failed[0].0, "/cal/broken.ics");
        assert!(delta.removed.is_empty(), "a failed object is not removed");
        assert!(
            delta
                .fallbacks
                .iter()
                .any(|f| f.to_string().contains("listed by PROPFIND"))
        );
    }

    /// As Baïkal with a calendar its administration page created: every
    /// request with `<c:expand>` fails, any other succeeds.
    fn unexpandable_calendar(n: usize) {
        let hrefs: Vec<String> = (0..n).map(|i| format!("/cal/e{i:02}.ics")).collect();
        let listed = hrefs.clone();
        let server = TestServer::start(move |seen| {
            let body = &seen.body;
            if body.contains("<c:expand") {
                return Reply::status(500);
            }
            let mut out = String::new();
            for (i, href) in listed.iter().enumerate() {
                if body.contains("calendar-query") {
                    let _ = write!(
                        out,
                        "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>\"{i}\"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    );
                } else if body.contains(href.as_str()) {
                    let rrule = if i == 0 { "RRULE:FREQ=WEEKLY\r\n" } else { "" };
                    let _ = write!(
                        out,
                        "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>\"{i}\"</d:getetag><c:calendar-data>BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u{i}\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\n{rrule}END:VEVENT\r\nEND:VCALENDAR\r\n</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    );
                }
            }
            Reply::multistatus(&out)
        });
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
        let (start, end) = range();
        let read = client.events("/cal/", start, end).unwrap();
        // The weekly event, expanded by the client: 4 Tuesdays in January.
        assert_eq!(read.events.len(), n - 1 + 4);
        assert_eq!(read.skipped.len(), 0);
        assert_eq!(read.events.iter().filter(|e| e.uid == "u0").count(), 4);
        assert!(read.events.iter().all(|e| !e.recurring));
        let broken: Vec<&Fallback> = read
            .fallbacks
            .iter()
            .filter(|f| f.expansion_broken())
            .collect();
        assert_eq!(broken.len(), 1, "{:?}", read.fallbacks);
        assert!(
            read.fallbacks.iter().all(|f| f.object.is_none()),
            "no entry per object: {:?}",
            read.fallbacks
        );
        let text = broken[0].to_string();
        assert!(
            text.contains("HTTP 500") && text.contains("calendar-timezone"),
            "{text}"
        );
        // After the first objects, no more requests with expansion.
        let with_expand = server
            .seen()
            .iter()
            .filter(|s| s.body.contains("<c:expand"))
            .count();
        assert_eq!(with_expand, 2, "the query and the probe, then none: n={n}");
    }

    #[test]
    fn a_calendar_the_server_cannot_expand_at_all_is_read_without_expansion() {
        for n in [1, 2, 40] {
            unexpandable_calendar(n);
        }
    }

    #[test]
    fn other_errors_are_not_worked_around() {
        let server = TestServer::start(|_| Reply::status(403));
        let agent = agent();
        let client = Client::new(&agent, &server.url(), "u", &password()).unwrap();
        let (start, end) = range();
        assert!(matches!(
            client.events("/cal/", start, end),
            Err(Error::Status { status: 403, .. })
        ));
        assert_eq!(server.seen().len(), 1);
    }
}
