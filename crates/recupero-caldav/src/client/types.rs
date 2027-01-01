//! What the client takes and returns.

use jiff::Timestamp;

#[cfg(doc)]
use super::Client;
use super::Error;
use crate::event::Event;
use crate::ical::ParseError;
use crate::task::Task;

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
pub(super) enum Member {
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

pub(super) const SKIPPED: &str = "skipped";
pub(super) const UNEXPANDED: &str = "read it without expansion";
pub(super) const EXPAND_BROKEN: &str = "the server cannot expand recurring events in this calendar, as Baïkal \
     cannot for calendars created on its administration page (their time zone, \
     calendar-timezone, is unreadable to it); all events are read unexpanded and \
     expanded by Recupero";
/// A range no calendar has events in, to ask whether the server can expand
/// at all.
pub(super) const PROBE_START: &str = "19000101T000000Z";
pub(super) const PROBE_END: &str = "19000102T000000Z";
/// How many objects the server must fail to expand, with none expanded,
/// for it to be taken to fail on all of them.
pub(super) const EXPAND_PROBES: usize = 2;

/// Replaces the entries per object read without expansion, from `first`
/// on, with one that says the server expands none.
pub(super) fn expansion_broken(fallbacks: &mut Vec<Fallback>, first: usize) {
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
