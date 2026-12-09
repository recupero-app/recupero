//! Writes the events Recupero puts into the target calendar.

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// A time block for a task, as it goes into the target calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEvent<'a> {
    /// `UID` of the event.
    pub uid: &'a str,
    /// `UID` of the task, written as `X-RECUPERO-RELATED-TO`.
    pub task_uid: &'a str,
    /// `SUMMARY`: the task's title.
    pub summary: &'a str,
    pub start: Timestamp,
    pub end: Timestamp,
    /// `SEQUENCE`: raised with every change of the event.
    pub sequence: u32,
    /// `DTSTAMP`: when the event was written.
    pub stamp: Timestamp,
}

/// Category every block carries, so that calendar apps can show or filter
/// them.
pub const BLOCK_CATEGORY: &str = "Recupero";

/// The iCalendar text of a block: one `VEVENT`, times in UTC, marked with
/// `X-RECUPERO-RELATED-TO` and `X-RECUPERO-SLOT` (the time as written, so a
/// block moved by hand can be told even without local state).
#[must_use]
pub fn block_ics(block: &BlockEvent<'_>) -> String {
    let start = utc(block.start);
    let end = utc(block.end);
    let lines = [
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        concat!(
            "PRODID:-//Recupero//recupero ",
            env!("CARGO_PKG_VERSION"),
            "//EN"
        )
        .to_owned(),
        "BEGIN:VEVENT".to_owned(),
        format!("UID:{}", escape(block.uid)),
        format!("DTSTAMP:{}", utc(block.stamp)),
        format!("DTSTART:{start}"),
        format!("DTEND:{end}"),
        format!("SEQUENCE:{}", block.sequence),
        format!("SUMMARY:{}", escape(block.summary)),
        "TRANSP:OPAQUE".to_owned(),
        format!("CATEGORIES:{BLOCK_CATEGORY}"),
        format!("X-RECUPERO-RELATED-TO:{}", escape(block.task_uid)),
        format!("X-RECUPERO-SLOT:{start}/{end}"),
        "END:VEVENT".to_owned(),
        "END:VCALENDAR".to_owned(),
    ];
    let mut out = String::new();
    for line in &lines {
        fold(line, &mut out);
    }
    out
}

/// A point in time as an iCalendar UTC date-time, `YYYYMMDDTHHMMSSZ`.
#[must_use]
pub fn utc(t: Timestamp) -> String {
    TimeZone::UTC
        .to_datetime(t)
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string()
}

/// Escapes a TEXT value (RFC 5545, 3.3.11). Control characters other than
/// newlines are dropped.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Appends a content line, folded after at most 75 octets without
/// splitting a character, and ended with CRLF.
fn fold(line: &str, out: &mut String) {
    let mut used = 0;
    for c in line.chars() {
        let len = c.len_utf8();
        if used + len > 75 {
            out.push_str("\r\n ");
            used = 1;
        }
        out.push(c);
        used += len;
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_events;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn round_trips_through_the_reader() {
        let summary = "Tax return; part 2, with \\ and\nnew line ".to_owned() + &"ü".repeat(60);
        let block = BlockEvent {
            uid: "recupero-0123456789abcdef-7",
            task_uid: "task,1;x",
            summary: &summary,
            start: ts("2027-01-05T09:00:00Z"),
            end: ts("2027-01-05T10:30:00Z"),
            sequence: 2,
            stamp: ts("2027-01-04T12:00:00Z"),
        };
        let ics = block_ics(&block);
        for line in ics.split("\r\n") {
            assert!(line.len() <= 75, "{line:?}");
        }
        assert!(ics.contains("X-RECUPERO-SLOT:20270105T090000Z/20270105T103000Z\r\n"));
        assert!(ics.contains("SEQUENCE:2\r\n"));
        let events = parse_events("/c/x.ics", &ics).unwrap();
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(e.uid, block.uid);
        assert_eq!(e.recupero_task.as_deref(), Some("task,1;x"));
        assert_eq!(e.recupero_slot, Some((block.start, block.end)));
        assert_eq!(e.categories, [BLOCK_CATEGORY]);
        assert!(!e.transparent);
        assert_eq!(e.span(&TimeZone::UTC), Some((block.start, block.end)));
    }

    #[test]
    fn escapes_text() {
        assert_eq!(escape("a;b,c\\d\r\ne\u{7}"), "a\\;b\\,c\\\\d\\ne");
    }
}
