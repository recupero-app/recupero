//! The bodies of the fuzz targets in `fuzz/`: every parser of data a server
//! sends, fed with arbitrary bytes. None of them may panic, whatever it
//! reads; the release build aborts on a panic. The test below replays the
//! stored inputs without a nightly toolchain.

use jiff::{SignedDuration, Timestamp};

use crate::controls::{EXCLUDE, patch_vtodo};
use crate::ical::{parse_duration, parse_events, parse_task};
use crate::recur::parse_events_in;
use crate::xml::parse_multistatus_with_token;

/// 2027-01-01T00:00:00Z, the start of the range recurring events are
/// expanded in, so that a stored input always does the same.
const FROM: i64 = 1_798_761_600;

/// A calendar object: its to-do, its events and a patch of the to-do.
pub fn ical(data: &[u8]) {
    let Ok(ics) = std::str::from_utf8(data) else {
        return;
    };
    let _ = parse_task("/c/f.ics", None, ics);
    let _ = parse_events("/c/f.ics", ics);
    if let Ok(patched) = patch_vtodo(ics, &[(EXCLUDE, Some("TRUE"))], Timestamp::UNIX_EPOCH) {
        let _ = parse_task("/c/f.ics", None, &patched);
    }
}

/// A `WebDAV` `multistatus` answer.
pub fn xml(data: &[u8]) {
    if let Ok(body) = std::str::from_utf8(data) {
        let _ = parse_multistatus_with_token(body);
    }
}

/// A calendar object with recurring events, expanded over sixty days.
pub fn recurrence(data: &[u8]) {
    let Ok(ics) = std::str::from_utf8(data) else {
        return;
    };
    let from = Timestamp::constant(FROM, 0);
    let to = from + SignedDuration::from_hours(60 * 24);
    let _ = parse_events_in("/c/f.ics", ics, from, to);
}

/// An iCalendar duration.
pub fn duration(data: &[u8]) {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = parse_duration(text);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Runs `target` on every file in `fuzz/seeds/<name>/`: the seeds and
    /// the inputs of fixed findings.
    fn replay(name: &str, target: fn(&[u8])) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/seeds")
            .join(name);
        let mut read = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            println!("replaying {}", path.display());
            target(&std::fs::read(&path).unwrap());
            read += 1;
        }
        assert!(read > 0, "no stored inputs in {}", dir.display());
    }

    #[test]
    fn replays_calendar_objects() {
        replay("ical", super::ical);
    }

    #[test]
    fn replays_multistatus_answers() {
        replay("xml", super::xml);
    }

    #[test]
    fn replays_recurring_events() {
        replay("recurrence", super::recurrence);
    }

    #[test]
    fn replays_durations() {
        replay("duration", super::duration);
    }
}
