use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use ureq::Agent;
use ureq::http::{Method, Request};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::color::css_color;
use crate::event::Event;
use crate::ical::{ParseError, parse_task};
use crate::recur::parse_events_in;
use crate::task::{DateValue, Task};
use crate::xml::{
    APPLE_ICAL, CALDAV, CALSERVER, DAV, PROPFIND_COLLECTION, PROPFIND_ETAG, PROPFIND_HOME_SET,
    PROPFIND_PRINCIPAL, REPORT_VTODO_ETAGS, REPORT_VTODOS, Response, calendar_multiget,
    parse_multistatus_with_token, report_vevent_etags, report_vevents, sync_collection,
};

/// Redirects followed per request, all on the same host.
const MAX_REDIRECTS: usize = 5;
/// Parts read of one `sync-collection` answer the server cuts short (HTTP
/// 507), before the `ETag`s are compared instead.
const MAX_SYNC_PARTS: usize = 100;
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
    /// Why the server did not tell the changes although it was asked to:
    /// a token it no longer knows, or a failure. The `ETag`s were compared
    /// instead, so nothing is missing.
    pub sync_error: Option<Error>,
    /// Changed members the server failed on (HTTP 5xx) even one by one,
    /// with the reason; they are neither in `changed` nor in `removed`.
    pub failed: Vec<(String, String)>,
    /// Requests the server failed on (HTTP 5xx) and how they were replaced.
    pub fallbacks: Vec<Fallback>,
}

/// A member of a collection in a `sync-collection` answer.
enum Member {
    /// New or changed, with its `ETag` if the server tells it.
    Changed(Option<String>),
    Gone,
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

    /// Whether the server could not be reached or the connection broke, so
    /// that the next request will most likely fare no better.
    #[must_use]
    pub fn is_transport(&self) -> bool {
        matches!(self, Error::Transport(_) | Error::Tls(_))
    }

    /// Whether the server failed on its side (HTTP 5xx). A `CalDAV` server
    /// does so on a report when it cannot process one of the objects it
    /// covers, so asking in another way may still work.
    #[must_use]
    pub fn is_server_error(&self) -> bool {
        matches!(
            self,
            Error::Status {
                status: 500..=599,
                ..
            }
        )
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
    /// `calendar-color` (in Apple's iCal namespace, which most servers and
    /// apps use) as a CSS3 color name, see [`css_color`](crate::css_color).
    pub color: Option<String>,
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
    /// Requests the server failed on (HTTP 5xx) and how they were replaced.
    pub fallbacks: Vec<Fallback>,
}

/// A request the server failed on (HTTP 5xx) and what was done instead.
/// Its text names no path; [`Fallback::object`] holds the href of the one
/// object it is about, for the caller to name in its own way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallback {
    /// The request, such as `REPORT calendar-query with expand`.
    pub request: &'static str,
    /// The HTTP status the server answered with.
    pub status: u16,
    /// The href of the one object the request was about, if it was.
    pub object: Option<String>,
    /// What was done instead, such as `read by calendar-multiget instead`.
    pub instead: &'static str,
}

impl Fallback {
    /// Whether the object was given up on.
    #[must_use]
    pub fn skipped(&self) -> bool {
        self.instead == SKIPPED
    }

    /// The text, with the object named as `name`.
    #[must_use]
    pub fn naming(&self, name: &str) -> String {
        format!(
            "{}: HTTP {} on {name}; {}",
            self.request, self.status, self.instead
        )
    }
}

impl std::fmt::Display for Fallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.object.is_some() {
            f.write_str(&self.naming("one object"))
        } else {
            write!(
                f,
                "{}: HTTP {}; {}",
                self.request, self.status, self.instead
            )
        }
    }
}

const SKIPPED: &str = "skipped";
const UNEXPANDED: &str = "read it without expansion";
const EXPAND_BROKEN: &str = "the server cannot expand recurring events in this calendar, as Baïkal \
     cannot for calendars created on its administration page (their time zone, \
     calendar-timezone, is unreadable to it); all events are read unexpanded and \
     expanded by Recupero";
/// A range no calendar has events in, to ask whether the server can expand
/// at all.
const PROBE_START: &str = "19000101T000000Z";
const PROBE_END: &str = "19000102T000000Z";
/// How many objects the server must fail to expand, with none expanded,
/// for it to be taken to fail on all of them.
const EXPAND_PROBES: usize = 2;

/// Replaces the entries per object read without expansion, from `first`
/// on, with one that says the server expands none.
fn expansion_broken(fallbacks: &mut Vec<Fallback>, first: usize) {
    let status = fallbacks[first..]
        .iter()
        .find(|f| f.instead == UNEXPANDED)
        .map_or(500, |f| f.status);
    let mut at = 0;
    fallbacks.retain(|f| {
        at += 1;
        at <= first || f.instead != UNEXPANDED
    });
    fallbacks.push(Fallback {
        request: "REPORT calendar-multiget with expand",
        status,
        object: None,
        instead: EXPAND_BROKEN,
    });
}

impl Fallback {
    /// Whether the server failed on expanding every object of the calendar,
    /// rather than on single ones.
    #[must_use]
    pub fn expansion_broken(&self) -> bool {
        self.instead == EXPAND_BROKEN
    }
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

    /// Finds the user's calendars that can hold to-dos: principal, then
    /// calendar home, then its calendars (RFC 4791, 6.2.1; RFC 5397).
    pub fn task_lists(&self) -> Result<Vec<Collection>, Error> {
        self.task_lists_in(&self.home()?)
    }

    /// [`Client::task_lists`] in the calendar home `home`, as
    /// [`Client::home`] found it: one request.
    pub fn task_lists_in(&self, home: &str) -> Result<Vec<Collection>, Error> {
        let mut lists = self.calendars_in(home)?;
        lists.retain(|c| c.supports_vtodo);
        Ok(lists)
    }

    /// Finds all of the user's calendars, whatever they hold, sorted by
    /// path.
    pub fn calendars(&self) -> Result<Vec<Collection>, Error> {
        self.calendars_in(&self.home()?)
    }

    fn calendars_in(&self, home: &str) -> Result<Vec<Collection>, Error> {
        let responses = self.multistatus("PROPFIND", home, "1", PROPFIND_COLLECTION)?;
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
            color: response
                .text(APPLE_ICAL, "calendar-color")
                .and_then(css_color),
        })
    }

    /// The members of a collection that changed since `token`, with their
    /// `ETag`s, and those that are gone, by href, and the token to ask with
    /// next time (`sync-collection`, RFC 6578). An answer the server cuts
    /// short (HTTP 507 for the collection itself, 3.6) is read on from the
    /// token it came with.
    fn changes_since(
        &self,
        path: &str,
        token: &str,
    ) -> Result<(BTreeMap<String, Member>, Option<String>), Error> {
        let mut token = token.to_owned();
        let mut members = BTreeMap::new();
        for _ in 0..MAX_SYNC_PARTS {
            let (responses, next) =
                self.multistatus_with_token("REPORT", path, "0", &sync_collection(&token))?;
            let truncated = responses.iter().any(|r| r.status == Some(507));
            for response in responses {
                let Ok(href) = self.resolve(&response.href) else {
                    continue;
                };
                if href == path || response.status == Some(507) {
                    continue;
                }
                let member = if response.status == Some(404) {
                    Member::Gone
                } else {
                    Member::Changed(response.text(DAV, "getetag").map(str::to_owned))
                };
                members.insert(href, member);
            }
            if !truncated {
                return Ok((members, next));
            }
            match next {
                Some(next) if next != token => token = next,
                _ => break,
            }
        }
        Err(Error::Protocol(format!(
            "REPORT {path}: the server cuts its list of changes short (HTTP 507) and cannot continue it"
        )))
    }

    /// What changed in a collection since the last read.
    ///
    /// `known` holds the members read so far with their `ETag`s. With a
    /// `sync_token`, the server is asked for the changes since then
    /// (`sync-collection`, RFC 6578). Without one, or if the server refuses
    /// it (an expired token, no support) or fails, which
    /// [`Delta::sync_error`] then tells, the `ETag`s of all members are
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
        let synced = sync_token.and_then(|token| {
            self.changes_since(path, token)
                .map_err(|error| delta.sync_error = Some(error))
                .ok()
        });
        if let Some((members, token)) = synced {
            delta.incremental = true;
            delta.sync_token = token;
            for (href, member) in members {
                match member {
                    Member::Changed(etag) => listed.push((href, etag)),
                    Member::Gone if known.contains_key(&href) => delta.removed.push(href),
                    Member::Gone => {}
                }
            }
        } else {
            let body = match content {
                Content::Todos => REPORT_VTODO_ETAGS.to_owned(),
                Content::Events { start, end } => {
                    report_vevent_etags(&utc_basic(start), &utc_basic(end))
                }
            };
            let responses = match self.multistatus("REPORT", path, "1", &body) {
                Err(error) if error.is_server_error() => {
                    delta.fallbacks.push(Fallback {
                        request: "REPORT calendar-query",
                        status: status_of(&error),
                        object: None,
                        instead: "listed by PROPFIND instead",
                    });
                    self.multistatus("PROPFIND", path, "1", PROPFIND_ETAG)?
                }
                other => other?,
            };
            for response in responses {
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
        let range = if self.expand { range_of(content) } else { None };
        delta.changed = self.multiget_split(
            path,
            &changed,
            range.as_ref().map(|(s, e)| (s.as_str(), e.as_str())),
            &mut delta.failed,
            &mut delta.fallbacks,
        )?;
        // Listed but gone by the time of the multiget: removed after all.
        for href in &changed {
            if !delta.changed.iter().any(|o| &o.href == href)
                && !delta.failed.iter().any(|(h, _)| h == href)
                && known.contains_key(href)
            {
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
        let range = range_of(content);
        let mut out = Vec::new();
        for chunk in hrefs.chunks(MULTIGET_CHUNK) {
            let body =
                calendar_multiget(chunk, range.as_ref().map(|(s, e)| (s.as_str(), e.as_str())));
            out.extend(self.objects(&self.multistatus("REPORT", path, "1", &body)?));
        }
        Ok(out)
    }

    /// [`Client::multiget`] that survives objects the server fails on
    /// (HTTP 5xx): a failing request is split in halves until the objects
    /// are found; one of those is fetched again without expansion, and if
    /// the server fails on that too, it goes to `failed` with the reason.
    /// `fallbacks` gets an entry per such object, with its href in
    /// [`Fallback::object`].
    ///
    /// If the server fails on the expansion of the first objects found and
    /// has expanded none, it is taken to fail on the expansion of all of
    /// them, as it does when the calendar itself is the problem (Baïkal's
    /// administration page, for one, gives the calendars it creates a time
    /// zone `sabre/dav` cannot read). The rest is then fetched without
    /// expansion, and a single entry without an object says so.
    fn multiget_split(
        &self,
        path: &str,
        hrefs: &[String],
        expand: Option<(&str, &str)>,
        failed: &mut Vec<(String, String)>,
        fallbacks: &mut Vec<Fallback>,
    ) -> Result<Vec<CalendarObject>, Error> {
        let mut expand = expand;
        let mut out = Vec::new();
        let mut pending: Vec<&[String]> = hrefs.chunks(MULTIGET_CHUNK).rev().collect();
        // Objects read without expansion while none was read with it.
        let mut unexpandable = 0;
        let mut expanded_any = false;
        let first = fallbacks.len();
        while let Some(part) = pending.pop() {
            if expand.is_some() && !expanded_any && unexpandable >= EXPAND_PROBES {
                expand = None;
                expansion_broken(fallbacks, first);
            }
            match self.multistatus("REPORT", path, "1", &calendar_multiget(part, expand)) {
                Ok(responses) => {
                    expanded_any |= expand.is_some();
                    out.extend(self.objects(&responses));
                }
                Err(error) if error.is_server_error() && part.len() > 1 => {
                    let (a, b) = part.split_at(part.len() / 2);
                    pending.push(b);
                    pending.push(a);
                }
                Err(error) if error.is_server_error() => {
                    let href = &part[0];
                    let unexpanded = if expand.is_some() {
                        self.multistatus("REPORT", path, "1", &calendar_multiget(part, None))
                    } else {
                        Err(error.clone())
                    };
                    match unexpanded {
                        Ok(responses) => {
                            unexpandable += 1;
                            fallbacks.push(Fallback {
                                request: "REPORT calendar-multiget with expand",
                                status: status_of(&error),
                                object: Some(href.clone()),
                                instead: UNEXPANDED,
                            });
                            out.extend(self.objects(&responses));
                        }
                        Err(again) if again.is_server_error() => {
                            fallbacks.push(Fallback {
                                request: "REPORT calendar-multiget",
                                status: status_of(&again),
                                object: Some(href.clone()),
                                instead: SKIPPED,
                            });
                            failed.push((
                                href.clone(),
                                format!("the server fails on it (HTTP {})", status_of(&again)),
                            ));
                        }
                        Err(again) => return Err(again),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        // All there were, and none could be expanded.
        if expand.is_some() && !expanded_any && unexpandable >= EXPAND_PROBES {
            expansion_broken(fallbacks, first);
        }
        Ok(out)
    }

    /// The events in `from..to` listed without their data, then fetched by
    /// `calendar-multiget`, expanded by the server if `expand` is given.
    /// Objects the server fails on go to `out.skipped`.
    fn list_and_fetch(
        &self,
        path: &str,
        from: &str,
        to: &str,
        expand: Option<(&str, &str)>,
        out: &mut Events,
    ) -> Result<Vec<CalendarObject>, Error> {
        let hrefs = self.event_hrefs(path, from, to, &mut out.fallbacks)?;
        let mut failed = Vec::new();
        let objects = self.multiget_split(path, &hrefs, expand, &mut failed, &mut out.fallbacks)?;
        out.skipped.extend(
            failed
                .into_iter()
                .map(|(href, reason)| (href, ParseError::new(reason))),
        );
        Ok(objects)
    }

    /// The hrefs of the events that overlap `from..to`, listed without
    /// their data; if the server fails on that too, every member of the
    /// collection (`PROPFIND`), whose to-dos then simply hold no event.
    fn event_hrefs(
        &self,
        path: &str,
        from: &str,
        to: &str,
        fallbacks: &mut Vec<Fallback>,
    ) -> Result<Vec<String>, Error> {
        let responses = match self.multistatus("REPORT", path, "1", &report_vevent_etags(from, to))
        {
            Err(error) if error.is_server_error() => {
                fallbacks.push(Fallback {
                    request: "REPORT calendar-query",
                    status: status_of(&error),
                    object: None,
                    instead: "listed by PROPFIND instead",
                });
                self.multistatus("PROPFIND", path, "1", PROPFIND_ETAG)?
            }
            other => other?,
        };
        Ok(responses
            .iter()
            .filter_map(|r| self.resolve(&r.href).ok())
            .filter(|href| href != path)
            .collect())
    }

    /// The calendar objects in a `multistatus` answer that carry data.
    fn objects(&self, responses: &[Response]) -> Vec<CalendarObject> {
        responses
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
            .collect()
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
