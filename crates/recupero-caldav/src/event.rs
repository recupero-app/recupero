use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, civil};

use crate::task::DateValue;

/// An event read from a calendar (an iCalendar `VEVENT`): busy time, unless
/// it is transparent or cancelled. With server-side expansion each
/// occurrence of a recurring event is an event of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// `UID`. The occurrences of a recurring event share it.
    pub uid: String,
    /// Path of the calendar object on the server.
    pub href: String,
    /// `DTSTART`.
    pub start: DateValue,
    /// `DTEND`.
    pub end: Option<DateValue>,
    /// `DURATION`, only read if there is no `DTEND`.
    pub duration: Option<SignedDuration>,
    /// `TRANSP:TRANSPARENT`: the event does not block time. The default,
    /// `OPAQUE`, is `false`.
    pub transparent: bool,
    /// `STATUS`. A missing or unknown status counts as
    /// [`EventStatus::Confirmed`].
    pub status: EventStatus,
    /// `CATEGORIES`: from all such properties, trimmed, without empty ones
    /// and without repeats that differ only in case (the first spelling
    /// wins), in order.
    pub categories: Vec<String>,
    /// `X-RECUPERO-RELATED-TO`: the `UID` of the task this event is a time
    /// block of, for the blocks Recupero writes itself.
    pub recupero_task: Option<String>,
    /// `X-RECUPERO-HASH`: the hash of what Recupero wrote into the block
    /// (see [`hash_input`](crate::hash_input)). If the block's hash now
    /// differs from it, the block was changed by hand.
    pub recupero_hash: Option<String>,
    /// `X-RECUPERO-ITEM`: for a block of one checklist item, the key of
    /// that item.
    pub recupero_item: Option<String>,
    /// `X-RECUPERO-TRAVEL`: for a travel block, which way it goes (see
    /// [`BlockEvent::travel`](crate::BlockEvent::travel)).
    pub recupero_travel: Option<String>,
    /// `SUMMARY`, `DESCRIPTION` and `LOCATION`, unescaped and unfolded.
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    /// `GEO` (`lat;lon`), trimmed, as written.
    pub geo: Option<String>,
    /// `COLOR` (RFC 7986), trimmed, as written.
    pub color: Option<String>,
    /// Whether the event has an `RRULE` or `RDATE`, which means the server
    /// did not expand it and only the first occurrence is described.
    pub recurring: bool,
    /// `ETag` of the calendar object, if the server sent one.
    pub etag: Option<String>,
}

impl Event {
    /// The time the event covers, from start (inclusive) to end
    /// (exclusive). Floating times and dates are read in `tz`, a date as
    /// starting at local midnight.
    ///
    /// The end is `DTEND`, else the start plus `DURATION`, else the next
    /// local midnight for an all-day event (RFC 5545, 3.6.1). Returns
    /// `None` if the event takes no time, as a date-time event without end
    /// or duration does, or if a time cannot be placed in `tz`.
    #[must_use]
    pub fn span(&self, tz: &TimeZone) -> Option<(Timestamp, Timestamp)> {
        let start = timestamp(self.start, tz)?;
        let end = match (self.end, self.duration, self.start) {
            (Some(end), _, _) => timestamp(end, tz)?,
            (None, Some(duration), _) => start.checked_add(duration).ok()?,
            (None, None, DateValue::Date(day)) => {
                timestamp(DateValue::Date(day.tomorrow().ok()?), tz)?
            }
            (None, None, _) => start,
        };
        (end > start).then_some((start, end))
    }
}

/// A date or date-time as a point in time, floating values and dates read
/// in `tz`. In a gap or fold of a time zone transition this picks the
/// "compatible" reading.
fn timestamp(value: DateValue, tz: &TimeZone) -> Option<Timestamp> {
    match value {
        DateValue::Instant(t) => Some(t),
        DateValue::Floating(dt) => tz.to_timestamp(dt).ok(),
        DateValue::Date(d) => tz.to_timestamp(d.to_datetime(civil::Time::midnight())).ok(),
    }
}

/// `STATUS` of an event (RFC 5545, 3.8.1.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventStatus {
    /// `CONFIRMED`, and also a missing or unknown status.
    #[default]
    Confirmed,
    /// `TENTATIVE`.
    Tentative,
    /// `CANCELLED`.
    Cancelled,
}
