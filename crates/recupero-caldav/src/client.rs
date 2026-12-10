use std::collections::BTreeMap;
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
    CALDAV, CALSERVER, DAV, PROPFIND_COLLECTION, PROPFIND_ETAG, PROPFIND_HOME_SET,
    PROPFIND_PRINCIPAL, REPORT_VTODO_ETAGS, REPORT_VTODOS, Response, calendar_multiget,
    parse_multistatus_with_token, report_vevent_etags, report_vevents, sync_collection,
};

/// Redirects followed per request, all on the same host.
const MAX_REDIRECTS: usize = 5;
/// Hrefs asked for in one `calendar-multiget`.
const MULTIGET_CHUNK: usize = 100;

/// What a collection is read for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// Its to-dos.
    Todos,
    /// Its events that overlap `start..end`, recurring ones expanded.
    Events { start: Timestamp, end: Timestamp },
}

/// What changed in a collection, see [`Client::delta`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delta {
    /// New and changed members, with their data.
    pub changed: Vec<CalendarObject>,
    /// Hrefs of known members that are gone.
    pub removed: Vec<String>,
    /// The token to ask with next time, from a `sync-collection` answer.
    pub sync_token: Option<String>,
    /// Whether the server told the changes (`sync-collection`), rather than
    /// all `ETag`s being compared.
    pub incremental: bool,
}

/// When a [`Client::put`] may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition<'a> {
    /// Only if nothing is at the href yet (`If-None-Match: *`).
    Absent,
    /// Only if the object still has this `ETag` (`If-Match`).
    Matches(&'a str),
}

impl Error {
    /// Whether a conditional request failed because someone else changed
    /// the object (HTTP 412).
    #[must_use]
    pub fn is_precondition_failed(&self) -> bool {
        matches!(self, Error::Status { status: 412, .. })
    }
}
/// Largest response body read; a task list is far smaller.
const MAX_BODY: u64 = 64 * 1024 * 1024;

/// What went wrong talking to a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The configured URL or a URL from the server is not usable.
    Url(String),
    /// No connection, timeout and the like.
    Transport(String),
    /// The TLS handshake failed, for example because the server's
    /// certificate is not trusted.
    Tls(String),
    /// A redirect that is not followed: to another scheme, host or port,
    /// or one too many.
    Redirect(String),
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
            Error::Tls(m) => write!(f, "TLS failed: {m}"),
            Error::Redirect(m) => write!(f, "redirect not followed: {m}"),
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

/// A failed request, with TLS problems told apart from the rest.
fn transport(error: &ureq::Error) -> Error {
    let tls = match error {
        ureq::Error::Tls(_) | ureq::Error::Pem(_) | ureq::Error::Rustls(_) => true,
        ureq::Error::Io(e) => e
            .get_ref()
            .is_some_and(|inner| inner.downcast_ref::<rustls::Error>().is_some()),
        _ => false,
    };
    if tls {
        Error::Tls(error.to_string())
    } else {
        Error::Transport(error.to_string())
    }
}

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
    /// `DAV:sync-token`, for [`Client::delta`]; `None` if the server has
    /// no `sync-collection`.
    pub sync_token: Option<String>,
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
        let mut lists = self.calendars()?;
        lists.retain(|c| c.supports_vtodo);
        Ok(lists)
    }

    /// Finds all of the user's calendars, whatever they hold, sorted by
    /// path.
    pub fn calendars(&self) -> Result<Vec<Collection>, Error> {
        let home = self.home()?;
        let responses = self.multistatus("PROPFIND", &home, "1", PROPFIND_COLLECTION)?;
        let mut lists: Vec<Collection> =
            responses.iter().filter_map(|r| self.calendar(r)).collect();
        lists.sort_by(|a, b| a.href.cmp(&b.href));
        Ok(lists)
    }

    /// The path of the user's calendar home (`calendar-home-set`).
    pub fn home(&self) -> Result<String, Error> {
        let principal = self.principal()?;
        self.home_set(&principal)
    }

    /// Creates a calendar for events at `path` (`MKCALENDAR`, RFC 4791,
    /// 5.3.1). Fails with [`Error::Status`] if the server refuses, for
    /// example with 403, 405 or 501 where it does not support it.
    pub fn make_calendar(&self, path: &str, display_name: &str) -> Result<(), Error> {
        let response = self.send(
            "MKCALENDAR",
            path,
            &[("Content-Type", "application/xml; charset=utf-8")],
            &crate::xml::mkcalendar(display_name),
        )?;
        match response.status().as_u16() {
            200 | 201 => Ok(()),
            status => Err(Error::Status {
                method: "MKCALENDAR".to_owned(),
                path: path.to_owned(),
                status,
            }),
        }
    }

    /// Deletes a whole collection with everything in it. A collection that
    /// is already gone counts as deleted.
    pub fn delete_collection(&self, path: &str) -> Result<(), Error> {
        let response = self.send("DELETE", path, &[], "")?;
        match response.status().as_u16() {
            200 | 202 | 204 | 404 | 410 => Ok(()),
            status => Err(Error::Status {
                method: "DELETE".to_owned(),
                path: path.to_owned(),
                status,
            }),
        }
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
            let etag = response.text(DAV, "getetag");
            match parse_events(&href, data) {
                Ok(events) => out.events.extend(events.into_iter().map(|mut e| {
                    e.etag = etag.map(str::to_owned);
                    e
                })),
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
            sync_token: response.text(DAV, "sync-token").map(str::to_owned),
        })
    }

    /// What changed in a collection since the last read.
    ///
    /// `known` holds the members read so far with their `ETag`s. With a
    /// `sync_token`, the server is asked for the changes since then
    /// (`sync-collection`, RFC 6578). Without one, or if the server refuses
    /// it (an expired token, no support), the `ETag`s of all members are
    /// listed and compared, which finds removed members too. Changed
    /// members are then fetched with `calendar-multiget`; members whose
    /// `ETag` is the known one are not.
    pub fn delta(
        &self,
        path: &str,
        content: Content,
        sync_token: Option<&str>,
        known: &BTreeMap<String, Option<String>>,
    ) -> Result<Delta, Error> {
        let mut delta = Delta::default();
        let mut listed: Vec<(String, Option<String>)> = Vec::new();
        let synced = match sync_token {
            Some(token) => self
                .multistatus_with_token("REPORT", path, "0", &sync_collection(token))
                .ok(),
            None => None,
        };
        if let Some((responses, token)) = synced {
            delta.incremental = true;
            delta.sync_token = token;
            for response in responses {
                let Ok(href) = self.resolve(&response.href) else {
                    continue;
                };
                if href == path {
                    continue;
                }
                if response.status == Some(404) {
                    if known.contains_key(&href) {
                        delta.removed.push(href);
                    }
                } else {
                    listed.push((href, response.text(DAV, "getetag").map(str::to_owned)));
                }
            }
        } else {
            let body = match content {
                Content::Todos => REPORT_VTODO_ETAGS.to_owned(),
                Content::Events { start, end } => {
                    report_vevent_etags(&utc_basic(start), &utc_basic(end))
                }
            };
            for response in self.multistatus("REPORT", path, "1", &body)? {
                let Ok(href) = self.resolve(&response.href) else {
                    continue;
                };
                if href != path {
                    listed.push((href, response.text(DAV, "getetag").map(str::to_owned)));
                }
            }
            let present: std::collections::BTreeSet<&str> =
                listed.iter().map(|(h, _)| h.as_str()).collect();
            delta.removed = known
                .keys()
                .filter(|h| !present.contains(h.as_str()))
                .cloned()
                .collect();
        }
        let changed: Vec<String> = listed
            .into_iter()
            .filter(|(href, etag)| etag.is_none() || known.get(href) != Some(etag))
            .map(|(href, _)| href)
            .collect();
        delta.changed = self.multiget(path, &changed, content)?;
        // Listed but gone by the time of the multiget: removed after all.
        for href in &changed {
            if !delta.changed.iter().any(|o| &o.href == href) && known.contains_key(href) {
                delta.removed.push(href.clone());
            }
        }
        delta.removed.sort();
        delta.removed.dedup();
        Ok(delta)
    }

    /// Fetches calendar objects by href (`calendar-multiget`), recurring
    /// events expanded into `start..end` for [`Content::Events`]. Objects
    /// the server does not have are left out.
    pub fn multiget(
        &self,
        path: &str,
        hrefs: &[String],
        content: Content,
    ) -> Result<Vec<CalendarObject>, Error> {
        let range = match content {
            Content::Todos => None,
            Content::Events { start, end } => Some((utc_basic(start), utc_basic(end))),
        };
        let mut out = Vec::new();
        for chunk in hrefs.chunks(MULTIGET_CHUNK) {
            let body =
                calendar_multiget(chunk, range.as_ref().map(|(s, e)| (s.as_str(), e.as_str())));
            for response in self.multistatus("REPORT", path, "1", &body)? {
                let Some(data) = response.text(CALDAV, "calendar-data") else {
                    continue;
                };
                out.push(CalendarObject {
                    href: self
                        .resolve(&response.href)
                        .unwrap_or_else(|_| response.href.clone()),
                    etag: response.text(DAV, "getetag").map(str::to_owned),
                    data: data.to_owned(),
                });
            }
        }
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
}
