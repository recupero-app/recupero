//! Writes the events Recupero puts into the target calendar.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::event::{Event, EventStatus};

/// A time block for a task, as it goes into the target calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEvent<'a> {
    /// `UID` of the event.
    pub uid: &'a str,
    /// `UID` of the task, written as `X-RECUPERO-RELATED-TO`.
    pub task_uid: &'a str,
    /// Key of the checklist item the block is for, written as
    /// `X-RECUPERO-ITEM`.
    pub item: Option<&'a str>,
    /// For a travel block, which way it goes, written as
    /// `X-RECUPERO-TRAVEL`: `to` the event or task of `task_uid`, or `back`
    /// from it. Then `task_uid` may be the `UID` of an event.
    pub travel: Option<&'a str>,
    /// `SUMMARY`: the task's title.
    pub summary: &'a str,
    /// `DESCRIPTION`: the task's description.
    pub description: Option<&'a str>,
    /// `COLOR`: a CSS3 color name, the task's or its list's.
    pub color: Option<&'a str>,
    pub start: Timestamp,
    pub end: Timestamp,
    /// `SEQUENCE`: raised with every change of the event.
    pub sequence: u32,
    /// `DTSTAMP`: when the event was written.
    pub stamp: Timestamp,
    /// `X-RECUPERO-HASH`: a hash of [`BlockEvent::hash_input`].
    pub hash: &'a str,
}

impl BlockEvent<'_> {
    /// What `X-RECUPERO-HASH` is a hash of: see [`hash_input`].
    #[must_use]
    pub fn hash_input(&self) -> String {
        hash_input(&HashFields {
            uid: self.uid,
            task_uid: self.task_uid,
            start: self.start,
            end: self.end,
            summary: self.summary,
            description: self.description.unwrap_or_default(),
            location: "",
            status: EventStatus::Confirmed,
            color: self.color.unwrap_or_default(),
        })
    }
}

/// The parts of a block that Recupero sets itself and that a change by
/// hand shows in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashFields<'a> {
    pub uid: &'a str,
    pub task_uid: &'a str,
    pub start: Timestamp,
    pub end: Timestamp,
    pub summary: &'a str,
    pub description: &'a str,
    pub location: &'a str,
    pub status: EventStatus,
    /// `COLOR`, empty without one.
    pub color: &'a str,
}

/// The fields in a fixed order, one per line, normalised so that a server
/// or client that only reformats the event changes nothing: times in UTC,
/// text unescaped and unfolded (as read), line ends as `\n`, without
/// control characters and surrounding white space, then escaped again so
/// that no field holds a line break. The color, in lower case, only comes
/// last if there is one, so that blocks written before Recupero wrote
/// colors keep their hash.
#[must_use]
pub fn hash_input(fields: &HashFields<'_>) -> String {
    let status = match fields.status {
        EventStatus::Confirmed => "CONFIRMED",
        EventStatus::Tentative => "TENTATIVE",
        EventStatus::Cancelled => "CANCELLED",
    };
    let mut lines = vec![
        escape(&normalize(fields.uid)),
        escape(&normalize(fields.task_uid)),
        utc(fields.start),
        utc(fields.end),
        escape(&normalize(fields.summary)),
        escape(&normalize(fields.description)),
        escape(&normalize(fields.location)),
        status.to_owned(),
    ];
    let color = normalize(fields.color).to_ascii_lowercase();
    if !color.is_empty() {
        lines.push(escape(&color));
    }
    lines.join("\n")
}

impl Event {
    /// What `X-RECUPERO-HASH` would be a hash of if the block were as it is
    /// now, times without a time zone read in `tz`; see [`hash_input`].
    /// `None` without the marker or without a time span.
    #[must_use]
    pub fn hash_input(&self, tz: &TimeZone) -> Option<String> {
        let task_uid = self.recupero_task.as_deref()?;
        let (start, end) = self.span(tz)?;
        Some(hash_input(&HashFields {
            uid: &self.uid,
            task_uid,
            start,
            end,
            summary: self.summary.as_deref().unwrap_or_default(),
            description: self.description.as_deref().unwrap_or_default(),
            location: self.location.as_deref().unwrap_or_default(),
            status: self.status,
            color: self.color.as_deref().unwrap_or_default(),
        }))
    }
}

/// Text as it is written and hashed: line ends as `\n`, other control
/// characters dropped, surrounding white space trimmed.
#[must_use]
pub fn normalize(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let kept: String = text
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    kept.trim().to_owned()
}

/// Category every block carries, so that calendar apps can show or filter
/// them.
pub const BLOCK_CATEGORY: &str = "Recupero";

/// The iCalendar text of a block: one `VEVENT`, times in UTC, marked with
/// `X-RECUPERO-RELATED-TO` and `X-RECUPERO-HASH` (so a block changed by hand
/// can be told even without local state). Text is written
/// [normalised](normalize).
#[must_use]
pub fn block_ics(block: &BlockEvent<'_>) -> String {
    let mut lines = vec![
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
        format!("DTSTART:{}", utc(block.start)),
        format!("DTEND:{}", utc(block.end)),
        format!("SEQUENCE:{}", block.sequence),
        format!("SUMMARY:{}", escape(&normalize(block.summary))),
    ];
    if let Some(description) = block.description.map(normalize).filter(|d| !d.is_empty()) {
        lines.push(format!("DESCRIPTION:{}", escape(&description)));
    }
    if let Some(color) = block.color.map(normalize).filter(|c| !c.is_empty()) {
        lines.push(format!("COLOR:{}", escape(&color)));
    }
    lines.extend([
        "TRANSP:OPAQUE".to_owned(),
        format!("CATEGORIES:{BLOCK_CATEGORY}"),
        format!("X-RECUPERO-RELATED-TO:{}", escape(block.task_uid)),
    ]);
    if let Some(item) = block.item {
        lines.push(format!("X-RECUPERO-ITEM:{}", escape(item)));
    }
    if let Some(travel) = block.travel {
        lines.push(format!("X-RECUPERO-TRAVEL:{}", escape(travel)));
    }
    lines.extend([
        format!("X-RECUPERO-HASH:{}", escape(block.hash)),
        "END:VEVENT".to_owned(),
        "END:VCALENDAR".to_owned(),
    ]);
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

    fn block<'a>(summary: &'a str, description: Option<&'a str>) -> BlockEvent<'a> {
        BlockEvent {
            uid: "recupero-0123456789abcdef-7",
            task_uid: "task,1;x",
            item: Some("0f1e2d3c4b5a6978"),
            travel: Some("to"),
            summary,
            description,
            color: Some("steelblue"),
            start: ts("2027-01-05T09:00:00Z"),
            end: ts("2027-01-05T10:30:00Z"),
            sequence: 2,
            stamp: ts("2027-01-04T12:00:00Z"),
            hash: "abc123",
        }
    }

    #[test]
    fn round_trips_through_the_reader() {
        let summary = "Tax return; part 2, with \\ and\nnew line ".to_owned() + &"ü".repeat(60);
        let description = "Bring:\r\n- [ ] Receipts, 2026\n- [x] Form; signed\t\u{7}\n";
        let block = block(&summary, Some(description));
        let ics = block_ics(&block);
        for line in ics.split("\r\n") {
            assert!(line.len() <= 75, "{line:?}");
        }
        assert!(ics.contains("SEQUENCE:2\r\n"));
        assert!(ics.contains("X-RECUPERO-HASH:abc123\r\n"));
        assert!(ics.contains("COLOR:steelblue\r\n"));
        let events = parse_events("/c/x.ics", &ics).unwrap();
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(e.uid, block.uid);
        assert_eq!(e.recupero_task.as_deref(), Some("task,1;x"));
        assert_eq!(e.recupero_item.as_deref(), block.item);
        assert_eq!(e.recupero_travel.as_deref(), Some("to"));
        assert_eq!(e.recupero_hash.as_deref(), Some("abc123"));
        assert_eq!(e.summary.as_deref(), Some(summary.trim()));
        assert_eq!(
            e.description.as_deref(),
            Some("Bring:\n- [ ] Receipts, 2026\n- [x] Form; signed")
        );
        assert_eq!(e.categories, [BLOCK_CATEGORY]);
        assert_eq!(e.color.as_deref(), Some("steelblue"));
        assert!(!e.transparent);
        assert_eq!(e.span(&TimeZone::UTC), Some((block.start, block.end)));
        // What is read hashes like what was written.
        assert_eq!(e.hash_input(&TimeZone::UTC), Some(block.hash_input()));
    }

    #[test]
    fn reformatting_does_not_change_the_hash_input() {
        let block = block("Tax return", Some("Line one\nLine two, with; marks"));
        let written = block.hash_input();
        // Another server or client: local time with TZID, other folding,
        // CRLF inside the text, other order, extra properties, STATUS
        // spelled out.
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
                   DESCRIPTION:Line one\\nLine tw\r\n o\\, with\\; marks \r\n\
                   SUMMARY:Tax\r\n  return\r\n\
                   UID:recupero-0123456789abcdef-7\r\n\
                   DTSTART;TZID=Europe/Berlin:20270105T100000\r\n\
                   DTEND;TZID=Europe/Berlin:20270105T113000\r\n\
                   STATUS:CONFIRMED\r\nTRANSP:TRANSPARENT\r\nSEQUENCE:9\r\n\
                   COLOR:SteelBlue \r\n\
                   X-RECUPERO-RELATED-TO:task\\,1\\;x\r\n\
                   BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let e = &parse_events("/c/x.ics", ics).unwrap()[0];
        assert_eq!(e.hash_input(&TimeZone::UTC), Some(written));
    }

    #[test]
    fn every_field_changes_the_hash_input() {
        let base = HashFields {
            uid: "b",
            task_uid: "t",
            start: ts("2027-01-05T09:00:00Z"),
            end: ts("2027-01-05T10:00:00Z"),
            summary: "Title",
            description: "",
            location: "",
            status: EventStatus::Confirmed,
            color: "",
        };
        let input = hash_input(&base);
        let later = ts("2027-01-05T10:30:00Z");
        for changed in [
            HashFields {
                uid: "c",
                ..base.clone()
            },
            HashFields {
                task_uid: "u",
                ..base.clone()
            },
            HashFields {
                start: later,
                ..base.clone()
            },
            HashFields {
                end: later,
                ..base.clone()
            },
            HashFields {
                summary: "Title!",
                ..base.clone()
            },
            HashFields {
                description: "Note",
                ..base.clone()
            },
            HashFields {
                location: "Office",
                ..base.clone()
            },
            HashFields {
                status: EventStatus::Tentative,
                ..base.clone()
            },
            HashFields {
                color: "red",
                ..base.clone()
            },
            // A line break cannot fake the next field.
            HashFields {
                summary: "Title\n",
                description: "x",
                ..base.clone()
            },
        ] {
            assert_ne!(hash_input(&changed), input, "{changed:?}");
        }
    }

    #[test]
    fn a_block_without_color_hashes_as_before_colors() {
        let mut block = block("Tax return", None);
        block.color = None;
        assert_eq!(
            block.hash_input(),
            "recupero-0123456789abcdef-7\ntask\\,1\\;x\n20270105T090000Z\n\
             20270105T103000Z\nTax return\n\n\nCONFIRMED"
        );
        assert!(!block_ics(&block).contains("COLOR"));
        let red = BlockEvent {
            color: Some("red"),
            ..block.clone()
        };
        assert_eq!(red.hash_input(), block.hash_input() + "\nred");
    }

    #[test]
    fn escapes_text() {
        assert_eq!(escape("a;b,c\\d\r\ne\u{7}"), "a\\;b\\,c\\\\d\\ne");
    }
}
