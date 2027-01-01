//! Recupero's blocks in the target calendar.
//!
//! The ledger (`blocks.json` in the data directory) remembers every block
//! Recupero wrote: where, for which task (and checklist item), at which
//! time and with which `ETag` and hash. Comparing it with what the server
//! holds tells what the user did ([`reconcile`]); comparing it with a new
//! plan gives the writes that bring the calendar in line ([`diff`]), which
//! [`apply`] sends, each one conditional, so that nothing the user changed
//! is ever overwritten.
//!
//! Every block carries `X-RECUPERO-HASH`, a hash over what Recupero wrote
//! (see [`recupero_caldav::hash_input`]). If the block's hash no longer
//! matches it, the user changed the block, and it is fixed for good: only
//! deleting it lets Recupero plan that time anew.
//!
//! Only blocks in the ledger are changed or deleted. Blocks found in the
//! calendar with Recupero's marker but not in the ledger (after the data
//! directory was lost, say) are taken back into it.

mod apply;
mod diff;
mod ledger;
mod reconcile;

pub use apply::{Applied, apply, count};
pub use diff::{Op, Wanted, diff, diff_travel, settle_travel};
pub use ledger::{AvoidEntry, Ledger, LedgerBlock, Runs, Sources};
#[cfg(test)]
pub use reconcile::reconcile;
pub use reconcile::{Reach, Week, reconcile_within};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use recupero_caldav::{BlockEvent, Event};
use recupero_config::content_hash;

use crate::text::UNTITLED;
use crate::units::{UnitKey, leg_name};

// What the tests of this module use of its parts.
#[cfg(test)]
use {
    jiff::SignedDuration,
    jiff::civil::Time,
    recupero_caldav::{EventStatus, block_ics},
    recupero_planner::Plan,
    std::collections::{BTreeMap, BTreeSet},
};

/// File name of the ledger inside the data directory.
pub const LEDGER_FILE_NAME: &str = "blocks.json";
/// Version of the `blocks.json` format.
pub const LEDGER_SCHEMA_VERSION: u32 = 1;
/// A ledger that could not be read is renamed to this and the time, such as
/// `blocks.json.unreadable-20270104T070000Z`.
const UNREADABLE_INFIX: &str = ".unreadable-";
/// Every block's `UID` starts with this.
pub const UID_PREFIX: &str = "recupero-";

/// The `UID` of a new block: the prefix, 16 hex digits of the task's
/// `UID` hashed (so the href holds no characters from the task) and a
/// running number.
#[must_use]
pub fn block_uid(task: &str, number: u64) -> String {
    format!("{UID_PREFIX}{}-{number}", short_hash(task))
}

/// The first 16 hex digits of the SHA-256 of `text`.
#[must_use]
pub fn short_hash(text: &str) -> String {
    let hash = content_hash(text.as_bytes());
    hash.strip_prefix("sha256:").unwrap_or(&hash)[..16].to_owned()
}

/// `X-RECUPERO-HASH` for a [`hash_input`](recupero_caldav::hash_input):
/// the first 32 hex digits of its SHA-256.
#[must_use]
pub fn block_hash(input: &str) -> String {
    let hash = content_hash(input.as_bytes());
    hash.strip_prefix("sha256:").unwrap_or(&hash)[..32].to_owned()
}

/// Whether the user changed a block: its hash no longer matches the one
/// written into it, or it has the marker but no hash.
fn changed_by_hand(event: &Event, tz: &TimeZone) -> bool {
    event.recupero_hash.as_ref().is_none_or(|hash| {
        event
            .hash_input(tz)
            .is_none_or(|input| block_hash(&input) != *hash)
    })
}

/// What a block's title, description and color should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    pub title: String,
    pub description: Option<String>,
    /// A CSS3 color name.
    pub color: Option<String>,
}

/// The block as Recupero writes it.
fn block_event<'a>(
    uid: &'a str,
    key: &'a UnitKey,
    (start, end): (Timestamp, Timestamp),
    content: Option<&'a Content>,
    sequence: u32,
    stamp: Timestamp,
) -> BlockEvent<'a> {
    BlockEvent {
        uid,
        task_uid: &key.task,
        item: key.item.as_deref(),
        travel: key.travel.map(leg_name),
        summary: content.map_or(UNTITLED, |c| c.title.as_str()),
        description: content.and_then(|c| c.description.as_deref()),
        color: content.and_then(|c| c.color.as_deref()),
        start,
        end,
        sequence,
        stamp,
        hash: "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use recupero_caldav::DateValue;
    use recupero_planner::Block;

    fn ts(h: i8, m: i8) -> Timestamp {
        TimeZone::UTC
            .to_timestamp(jiff::civil::date(2027, 1, 4).at(h, m, 0, 0))
            .unwrap()
    }

    fn content(title: &str) -> Content {
        Content {
            title: title.into(),
            description: Some("Notes; with\nlines".into()),
            color: Some("teal".into()),
        }
    }

    fn hash_of(uid: &str, key: &UnitKey, span: (Timestamp, Timestamp), c: &Content) -> String {
        block_hash(&block_event(uid, key, span, Some(c), 0, ts(0, 0)).hash_input())
    }

    fn block(task: &str, n: u64, start: Timestamp, end: Timestamp) -> LedgerBlock {
        let uid = block_uid(task, n);
        let key = UnitKey::task(task);
        LedgerBlock {
            href: format!("/cal/{uid}.ics"),
            hash: hash_of(&uid, &key, (start, end), &content("Title")),
            uid,
            etag: Some(format!("\"{n}\"")),
            task: task.into(),
            item: None,
            start,
            end,
            fixed: false,
            sequence: 0,
            written: Some(end.duration_since(start)),
            travel: None,
            source: None,
            run: None,
        }
    }

    /// The block as the server holds it, unchanged.
    fn event_of(b: &LedgerBlock) -> Event {
        let c = content("Title");
        Event {
            uid: b.uid.clone(),
            href: b.href.clone(),
            start: DateValue::Instant(b.start),
            end: Some(DateValue::Instant(b.end)),
            duration: None,
            transparent: false,
            status: EventStatus::Confirmed,
            categories: vec![],
            color: c.color,
            recupero_task: Some(b.task.clone()),
            recupero_hash: Some(b.hash.clone()),
            recupero_item: b.item.clone(),
            recupero_travel: None,
            summary: Some(c.title),
            description: c.description,
            location: None,
            geo: None,
            recurring: false,
            etag: b.etag.clone(),
        }
    }

    fn ledger(blocks: Vec<LedgerBlock>) -> Ledger {
        let mut l = Ledger::new("home", "/cal/");
        l.next_number = 10;
        l.blocks = blocks;
        l
    }

    fn keys(tasks: &[&str]) -> BTreeSet<UnitKey> {
        tasks.iter().map(|t| UnitKey::task(t)).collect()
    }

    fn none() -> BTreeSet<UnitKey> {
        BTreeSet::new()
    }

    #[test]
    fn a_block_href_needs_no_encoding_whatever_the_to_dos_uid() {
        let uid = block_uid("a/b c%20#?\u{e4}@example.test", 7);
        assert!(uid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn uids_hide_the_task() {
        let uid = block_uid("task@example.test", 3);
        assert!(uid.starts_with(UID_PREFIX));
        assert!(uid.ends_with("-3"));
        assert!(!uid.contains("example"));
        assert_eq!(uid.len(), UID_PREFIX.len() + 16 + 2);
    }

    #[test]
    fn unchanged_blocks_stay_managed() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let mut e = event_of(&b);
        let mut l = ledger(vec![b.clone()]);
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert!(!found.any());
        assert_eq!(l.blocks.as_slice(), std::slice::from_ref(&b));
        // Another ETag with the same content (an alarm added, the server
        // rewrote the event) is no change by hand.
        e.etag = Some("\"alarm\"".into());
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert!(!found.any());
        assert!(!l.blocks[0].fixed);
        assert_eq!(l.blocks[0].etag.as_deref(), Some("\"alarm\""));
        // Nor is a color name in other case.
        e.color = Some("Teal".into());
        e.etag = Some("\"case\"".into());
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert!(!found.any());
        assert!(!l.blocks[0].fixed);
    }

    #[test]
    fn a_new_color_of_the_task_rewrites_its_blocks() {
        let l = ledger(vec![block("a", 1, ts(9, 0), ts(10, 0))]);
        let (_, existing) = l.existing(ts(8, 0), |k| k.task.clone());
        let plan = plan_of(vec![planned("a", ts(9, 0), ts(10, 0), Some(0))]);
        let diff_with = |color: Option<&str>| {
            let content = BTreeMap::from([(
                UnitKey::task("a"),
                Content {
                    color: color.map(str::to_owned),
                    ..content("Title")
                },
            )]);
            diff(
                &l,
                &existing,
                &plan,
                &key_map(&["a"]),
                &content,
                &none(),
                ts(8, 0),
            )
        };
        assert_eq!(diff_with(Some("teal")), []);
        let update = [Op::Update {
            index: 0,
            start: ts(9, 0),
            end: ts(10, 0),
        }];
        assert_eq!(diff_with(Some("navy")), update);
        assert_eq!(diff_with(None), update);
    }

    #[test]
    fn a_block_changed_by_hand_becomes_fixed_at_its_new_time() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let mut e = event_of(&b);
        e.start = DateValue::Instant(ts(14, 0));
        e.end = Some(DateValue::Instant(ts(15, 30)));
        e.etag = Some("\"user\"".into());
        let mut l = ledger(vec![b]);
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert_eq!(found.changed, 1);
        let b = &l.blocks[0];
        assert!(b.fixed);
        assert_eq!((b.start, b.end), (ts(14, 0), ts(15, 30)));
        assert_eq!(b.etag.as_deref(), Some("\"user\""));
        // Lengthened by half an hour: that is extra time for the task.
        assert_eq!(
            l.extra(&Runs::new())[&UnitKey::task("a")],
            SignedDuration::from_mins(30)
        );
    }

    /// Monday 2027-01-04 at `h` in Berlin, one hour ahead of UTC.
    fn berlin(day: i8, h: i8, m: i8) -> Timestamp {
        jiff::civil::date(2027, 1, day)
            .at(h, m, 0, 0)
            .in_tz("Europe/Berlin")
            .unwrap()
            .timestamp()
    }

    /// Berlin, with working hours for "a" from Monday to Friday, 9 to 12
    /// and 13 to 17.
    fn in_berlin() -> Reach {
        let day = Some((Time::constant(9, 0, 0, 0), Time::constant(17, 0, 0, 0)));
        Reach {
            tz: TimeZone::get("Europe/Berlin").unwrap(),
            hours: [(UnitKey::task("a"), [day, day, day, day, day, None, None])].into(),
            from: Some(berlin(4, 0, 0)),
            ..Reach::default()
        }
    }

    #[test]
    fn a_block_that_has_ended_and_is_moved_ahead_is_fixed_there() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let mut e = event_of(&b);
        e.start = DateValue::Instant(berlin(5, 10, 0));
        e.end = Some(DateValue::Instant(berlin(5, 11, 30)));
        e.etag = Some("\"by hand\"".to_owned());
        let open = keys(&["a"]);
        let reach = in_berlin();

        let mut l = ledger(vec![b.clone()]);
        assert_eq!(l.spent(ts(12, 0), &Runs::new()).len(), 1);
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(12, 0), &reach);
        assert_eq!((found.changed, found.deleted, found.adopted), (1, 0, 0));
        assert_eq!(
            (l.blocks[0].start, l.blocks[0].end),
            (berlin(5, 10, 0), berlin(5, 11, 30))
        );
        assert!(l.blocks[0].fixed);
        assert!(
            l.spent(ts(12, 0), &Runs::new()).is_empty(),
            "it is still to be done"
        );
        assert_eq!(
            l.extra(&Runs::new())[&UnitKey::task("a")],
            SignedDuration::from_mins(30)
        );
        let again = reconcile_within(&mut l, &[&e], &open, &none(), ts(12, 0), &reach);
        assert!(!again.any());

        // Moved, but to a time that has passed too: it stays the record it is.
        e.start = DateValue::Instant(ts(7, 0));
        e.end = Some(DateValue::Instant(ts(8, 0)));
        let mut l = ledger(vec![b.clone()]);
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(12, 0), &reach);
        assert!(!found.any());
        assert_eq!(l.blocks, [b]);
    }

    #[test]
    fn a_floating_time_is_read_in_the_configured_time_zone() {
        let span = (berlin(4, 9, 0), berlin(4, 10, 0));
        let mut b = block("a", 1, span.0, span.1);
        let mut e = event_of(&b);
        let floating = |h: i8| DateValue::Floating(jiff::civil::date(2027, 1, 4).at(h, 0, 0, 0));
        let open = keys(&["a"]);
        let reach = in_berlin();

        // Only written in another way: no change.
        e.start = floating(9);
        e.end = Some(floating(10));
        e.etag = Some("\"2\"".to_owned());
        let mut l = ledger(vec![b.clone()]);
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(6, 0), &reach);
        assert!(!found.any());
        b.etag.clone_from(&e.etag);
        assert_eq!(l.blocks, [b.clone()]);

        // Moved to 14:00.
        e.start = floating(14);
        e.end = Some(floating(15));
        e.etag = Some("\"3\"".to_owned());
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(6, 0), &reach);
        assert_eq!(found.changed, 1);
        assert!(l.blocks[0].fixed);
        assert_eq!(
            (l.blocks[0].start, l.blocks[0].end),
            (berlin(4, 14, 0), berlin(4, 15, 0))
        );

        // Found again without a ledger, at the same time.
        let mut l = ledger(Vec::new());
        reconcile_within(&mut l, &[&e], &open, &none(), ts(6, 0), &reach);
        assert_eq!(l.blocks[0].start, berlin(4, 14, 0));
    }

    #[test]
    fn an_all_day_block_covers_the_working_hours_of_its_day() {
        let day = |d: i8| DateValue::Date(jiff::civil::date(2027, 1, d));
        let b = block("a", 1, berlin(4, 9, 0), berlin(4, 10, 0));
        // First and last day; when it then is, and whether without hours.
        for (first, last, span, no_hours) in [
            (5, 5, (berlin(5, 9, 0), berlin(5, 17, 0)), 0),
            // From Saturday to Monday: the first day with working hours.
            (9, 11, (berlin(11, 9, 0), berlin(11, 17, 0)), 0),
            // Saturday and Sunday: as long as it was.
            (9, 10, (berlin(9, 0, 0), berlin(9, 1, 0)), 1),
        ] {
            let mut e = event_of(&b);
            e.start = day(first);
            e.end = Some(day(last + 1));
            e.etag = Some("\"by hand\"".to_owned());
            // Before and after the block has ended.
            for now in [berlin(4, 8, 0), berlin(4, 12, 0)] {
                let mut l = ledger(vec![b.clone()]);
                let found =
                    reconcile_within(&mut l, &[&e], &keys(&["a"]), &none(), now, &in_berlin());
                assert_eq!((found.changed, found.without_hours), (1, no_hours));
                assert_eq!(
                    (l.blocks[0].start, l.blocks[0].end),
                    span,
                    "{first} to {last}"
                );
                assert!(l.blocks[0].fixed);
            }
        }
    }

    #[test]
    fn a_note_location_or_status_makes_a_block_fixed() {
        let edits: [fn(&mut Event); 7] = [
            |e| e.summary = Some("Title, mine".into()),
            |e| e.description = Some("My note".into()),
            |e| e.location = Some("Office".into()),
            |e| e.status = EventStatus::Tentative,
            // Colored by hand: the color stays, and so does the block.
            |e| e.color = Some("red".into()),
            |e| e.color = None,
            // A client that dropped the hash but kept the marker.
            |e| e.recupero_hash = None,
        ];
        for (n, edit) in edits.into_iter().enumerate() {
            let b = block("a", 1, ts(9, 0), ts(10, 0));
            let mut e = event_of(&b);
            edit(&mut e);
            e.etag = Some("\"user\"".into());
            let mut l = ledger(vec![b]);
            let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
            assert_eq!(found.changed, 1, "edit {n}");
            assert!(l.blocks[0].fixed, "edit {n}");
            // Not lengthened: no extra time.
            assert_eq!(l.extra(&Runs::new()), BTreeMap::new(), "edit {n}");
        }
    }

    #[test]
    fn a_deleted_or_cancelled_block_is_avoided() {
        let deleted = block("a", 1, ts(9, 0), ts(10, 0));
        let mut cancelled = block("b", 2, ts(11, 0), ts(12, 0));
        cancelled.item = Some("item".into());
        let mut e = event_of(&cancelled);
        e.status = EventStatus::Cancelled;
        let done = block("c", 3, ts(13, 0), ts(14, 0));
        let mut l = ledger(vec![deleted, cancelled, done]);
        let open = BTreeSet::from([UnitKey::task("a"), UnitKey::item("b", "item")]);
        let found = reconcile(&mut l, &[&e], &open, &none(), ts(8, 0));
        assert_eq!(found.deleted, 3);
        assert_eq!(l.blocks, []);
        // c's task is closed: nothing to avoid.
        let avoided: Vec<(&str, Option<&str>, Timestamp)> = l
            .avoid
            .iter()
            .map(|a| (a.task.as_str(), a.item.as_deref(), a.start))
            .collect();
        assert_eq!(
            avoided,
            [("a", None, ts(9, 0)), ("b", Some("item"), ts(11, 0))]
        );
        // The cancelled event is not taken back in.
        let found = reconcile(&mut l, &[&e], &open, &none(), ts(8, 0));
        assert_eq!(found.adopted, 0);
        // Avoided times pass.
        reconcile(&mut l, &[&e], &open, &none(), ts(11, 30));
        assert_eq!(l.avoid.len(), 1);
    }

    #[test]
    fn past_blocks_are_kept_for_open_tasks_and_count_as_spent() {
        let past = block("a", 1, ts(7, 0), ts(8, 0));
        let closed = block("b", 2, ts(7, 0), ts(7, 30));
        let purged = block("c", 3, ts(7, 0), ts(7, 30));
        let mut l = ledger(vec![past, closed, purged]);
        // Past blocks are not in the read range: no deletion.
        let found = reconcile(&mut l, &[], &keys(&["a"]), &keys(&["c"]), ts(9, 0));
        assert!(!found.any());
        let left: Vec<&str> = l.blocks.iter().map(|b| b.task.as_str()).collect();
        assert_eq!(left, ["a", "c"]);
        assert_eq!(
            l.spent(ts(9, 0), &Runs::new())[&UnitKey::task("a")],
            SignedDuration::from_hours(1)
        );
    }

    #[test]
    fn time_spent_is_told_by_the_local_day_a_block_ends_on() {
        // 22:00 and 23:00 UTC are 23:00 and midnight in Berlin.
        let to_midnight = block("a", 1, ts(22, 0), ts(23, 0));
        let l = ledger(vec![block("a", 2, ts(9, 0), ts(9, 30)), to_midnight]);
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let earlier = |now, tz: &TimeZone| l.spent_on_earlier_days(now, &Runs::new(), tz);

        assert!(earlier(ts(22, 59), &berlin).is_empty());
        assert_eq!(
            earlier(ts(23, 0), &berlin)[&UnitKey::task("a")],
            [SignedDuration::from_mins(90)]
        );
        assert!(earlier(ts(23, 0), &TimeZone::UTC).is_empty());
    }

    fn reach(from: Timestamp) -> Reach {
        Reach {
            from: Some(from),
            gone: BTreeSet::new(),
            ..Reach::default()
        }
    }

    #[test]
    fn past_blocks_deleted_within_the_read_range_no_longer_count() {
        let deleted = block("a", 1, ts(9, 0), ts(10, 0));
        let cancelled = block("b", 2, ts(10, 0), ts(11, 0));
        let mut cancelled_event = event_of(&cancelled);
        cancelled_event.status = EventStatus::Cancelled;
        let kept = block("c", 3, ts(11, 0), ts(12, 0));
        let kept_event = event_of(&kept);
        let released = block("d", 4, ts(12, 0), ts(13, 0));
        let mut released_event = event_of(&released);
        released_event.recupero_task = None;
        let mut l = ledger(vec![deleted, cancelled, kept, released]);
        let open = keys(&["a", "b", "c", "d"]);

        let found = reconcile_within(
            &mut l,
            &[&cancelled_event, &kept_event, &released_event],
            &open,
            &none(),
            ts(18, 0),
            &reach(ts(8, 0)),
        );

        assert_eq!(found.deleted, 2);
        let left: Vec<&str> = l.blocks.iter().map(|b| b.task.as_str()).collect();
        // A block whose marker was removed still counts as done.
        assert_eq!(left, ["c", "d"]);
        // Past time needs no avoiding.
        assert_eq!(l.avoid, []);
        let spent = l.spent(ts(18, 0), &Runs::new());
        assert!(!spent.contains_key(&UnitKey::task("a")));
        assert!(!spent.contains_key(&UnitKey::task("b")));
        assert_eq!(spent[&UnitKey::task("c")], SignedDuration::from_hours(1));
    }

    #[test]
    fn past_blocks_before_the_read_range_go_only_when_deleted_through_the_api() {
        let early = block("a", 1, ts(7, 0), ts(8, 0));
        let api = block("b", 2, ts(7, 0), ts(8, 0));
        let mut l = ledger(vec![early, api.clone()]);
        let open = keys(&["a", "b"]);
        let mut reach = reach(ts(9, 0));
        reach.gone.insert(api.href.clone());

        let found = reconcile_within(&mut l, &[], &open, &none(), ts(18, 0), &reach);

        assert_eq!(found.deleted, 1);
        let left: Vec<&str> = l.blocks.iter().map(|b| b.task.as_str()).collect();
        assert_eq!(left, ["a"]);
    }

    #[test]
    fn a_future_block_deleted_through_the_api_is_avoided_even_if_still_read() {
        let b = block("a", 1, ts(14, 0), ts(15, 0));
        let e = event_of(&b);
        let mut l = ledger(vec![b.clone()]);
        let reach = Reach {
            from: Some(ts(8, 0)),
            gone: BTreeSet::from([b.href.clone()]),
            ..Reach::default()
        };

        let found = reconcile_within(&mut l, &[&e], &keys(&["a"]), &none(), ts(9, 0), &reach);

        assert_eq!(found.deleted, 1);
        assert_eq!(l.blocks, []);
        assert_eq!(l.avoid.len(), 1);
        // The event, still in the last read, is not taken back in.
        assert_eq!(found.adopted, 0);
    }

    #[test]
    fn calendars_are_read_from_the_earliest_block_that_has_begun() {
        let l = ledger(vec![
            block("a", 1, ts(9, 0), ts(10, 0)),
            block("b", 2, ts(17, 0), ts(18, 0)),
            block("c", 3, ts(22, 0), ts(23, 0)),
        ]);
        let day = SignedDuration::from_hours(24);

        assert_eq!(l.read_from(ts(17, 30), day), ts(9, 0));
        assert_eq!(
            l.read_from(ts(17, 30), SignedDuration::from_hours(2)),
            ts(15, 30)
        );
        assert_eq!(l.read_from(ts(8, 0), day), ts(8, 0));
        assert_eq!(ledger(vec![]).read_from(ts(8, 0), day), ts(8, 0));
    }

    #[test]
    fn the_blocks_of_a_task_that_have_begun() {
        let mut item = block("a", 2, ts(10, 0), ts(11, 0));
        item.item = Some("k".into());
        let l = ledger(vec![
            block("a", 1, ts(8, 0), ts(9, 0)),
            item,
            block("a", 3, ts(12, 0), ts(13, 0)),
            block("b", 4, ts(8, 0), ts(9, 0)),
        ]);

        let begun: Vec<u64> = l
            .begun("a", ts(10, 30))
            .map(|b| b.uid.rsplit('-').next().unwrap().parse().unwrap())
            .collect();

        assert_eq!(begun, [1, 2]);
    }

    #[test]
    fn marked_events_are_adopted_and_unmarked_ones_released() {
        let mut lost = block("a", 41, ts(9, 0), ts(10, 0));
        lost.item = Some("k".into());
        let lost_event = event_of(&lost);
        let mut moved = event_of(&block("a", 42, ts(10, 0), ts(11, 0)));
        moved.start = DateValue::Instant(ts(10, 30));
        moved.end = Some(DateValue::Instant(ts(11, 30)));
        let taken = block("b", 5, ts(12, 0), ts(13, 0));
        let mut unmarked = event_of(&taken);
        unmarked.recupero_task = None;
        let mut l = ledger(vec![taken]);
        let found = reconcile(
            &mut l,
            &[&lost_event, &moved, &unmarked],
            &keys(&["a", "b"]),
            &none(),
            ts(8, 0),
        );
        assert_eq!((found.adopted, found.released), (2, 1));
        assert_eq!(l.next_number, 43);
        let got: Vec<(u64, Option<&str>, bool)> = l
            .blocks
            .iter()
            .map(|b| {
                (
                    b.uid.rsplit('-').next().unwrap().parse().unwrap(),
                    b.item.as_deref(),
                    b.fixed,
                )
            })
            .collect();
        assert_eq!(got, [(41, Some("k"), false), (42, None, true)]);
        assert_eq!(l.blocks[0].hash, lost.hash);
    }

    fn plan_of(blocks: Vec<Block>) -> Plan {
        Plan {
            start: ts(8, 0),
            end: ts(23, 0),
            blocks,
            tasks: vec![],
        }
    }

    fn planned(task: &str, start: Timestamp, end: Timestamp, existing: Option<usize>) -> Block {
        Block {
            uid: task.into(),
            context: 0,
            start,
            end,
            existing,
        }
    }

    fn key_map(tasks: &[&str]) -> BTreeMap<String, UnitKey> {
        tasks
            .iter()
            .map(|t| ((*t).to_owned(), UnitKey::task(t)))
            .collect()
    }

    #[test]
    fn diff_moves_creates_deletes_and_rewrites() {
        let mut fixed = block("c", 3, ts(13, 0), ts(14, 0));
        fixed.fixed = true;
        let mut old = block("f", 5, ts(17, 0), ts(18, 0));
        old.hash = String::new();
        let l = ledger(vec![
            block("a", 1, ts(9, 0), ts(10, 0)),
            block("b", 2, ts(10, 0), ts(11, 0)),
            fixed,
            block("d", 4, ts(15, 0), ts(16, 0)),
            old,
        ]);
        let (_, existing) = l.existing(ts(8, 0), |k| k.task.clone());
        let plan = plan_of(vec![
            // a stays; b moves; c (fixed) is dropped; d stays but its task
            // was renamed; e is new; f stays but was written before the
            // hash.
            planned("a", ts(9, 0), ts(10, 0), Some(0)),
            planned("b", ts(11, 0), ts(12, 0), None),
            planned("d", ts(15, 0), ts(16, 0), Some(3)),
            planned("e", ts(16, 0), ts(17, 0), None),
            planned("f", ts(17, 0), ts(18, 0), Some(4)),
        ]);
        let content: BTreeMap<UnitKey, Content> = [
            ("a", "Title"),
            ("b", "Title"),
            ("d", "Renamed"),
            ("e", "New"),
            ("f", "Title"),
        ]
        .into_iter()
        .map(|(t, s)| (UnitKey::task(t), content(s)))
        .collect();
        let ops = diff(
            &l,
            &existing,
            &plan,
            &key_map(&["a", "b", "d", "e", "f"]),
            &content,
            &none(),
            ts(8, 0),
        );
        let update = |index, start, end| Op::Update { index, start, end };
        assert_eq!(
            ops,
            [
                Op::Delete { index: 2 },
                update(1, ts(11, 0), ts(12, 0)),
                update(3, ts(15, 0), ts(16, 0)),
                update(4, ts(17, 0), ts(18, 0)),
                Op::Create {
                    key: UnitKey::task("e"),
                    start: ts(16, 0),
                    end: ts(17, 0)
                },
            ]
        );
    }

    #[test]
    fn running_blocks_are_never_deleted_unless_purged() {
        let l = ledger(vec![
            block("a", 1, ts(7, 0), ts(8, 0)),
            block("a", 2, ts(9, 0), ts(10, 0)),
            block("a", 3, ts(11, 0), ts(12, 0)),
        ]);
        let now = ts(9, 30);
        let (_, existing) = l.existing(now, |k| k.task.clone());
        let plan = plan_of(vec![]);
        let none_map = BTreeMap::new();
        let ops = diff(&l, &existing, &plan, &none_map, &none_map_c(), &none(), now);
        assert_eq!(ops, [Op::Delete { index: 2 }]);
        // Done, with `writing.delete_past_blocks`: the past and the
        // running block go too.
        let ops = diff(
            &l,
            &existing,
            &plan,
            &none_map,
            &none_map_c(),
            &keys(&["a"]),
            now,
        );
        assert_eq!(
            ops,
            [
                Op::Delete { index: 0 },
                Op::Delete { index: 1 },
                Op::Delete { index: 2 }
            ]
        );
    }

    fn none_map_c() -> BTreeMap<UnitKey, Content> {
        BTreeMap::new()
    }

    #[test]
    fn written_blocks_hash_like_what_is_read_back() {
        let key = UnitKey::item("task-1", "0123456789abcdef");
        let c = content("Tax return: Receipts");
        let span = (ts(9, 0), ts(9, 15));
        let mut event = block_event("recupero-x-1", &key, span, Some(&c), 3, ts(8, 0));
        let hash = block_hash(&event.hash_input());
        event.hash = &hash;
        let read = recupero_caldav::parse_events("/cal/x.ics", &block_ics(&event)).unwrap();
        assert!(!changed_by_hand(&read[0], &TimeZone::UTC));
        assert_eq!(read[0].recupero_item.as_deref(), key.item.as_deref());
    }

    fn trip_key(event: &str, leg: recupero_planner::Leg) -> UnitKey {
        UnitKey::task(event).trip(leg)
    }

    fn travel_block(event: &str, n: u64, start: Timestamp, end: Timestamp) -> LedgerBlock {
        let key = trip_key(event, recupero_planner::Leg::To);
        let uid = block_uid(event, n);
        LedgerBlock {
            hash: block_hash(
                &block_event(
                    &uid,
                    &key,
                    (start, end),
                    Some(&content("Travel")),
                    0,
                    ts(0, 0),
                )
                .hash_input(),
            ),
            travel: Some("to".into()),
            ..block(event, n, start, end)
        }
    }

    fn wanted(event: &str, start: Timestamp, end: Timestamp) -> Wanted {
        Wanted {
            key: trip_key(event, recupero_planner::Leg::To),
            start,
            end,
            budget_of: vec![0],
        }
    }

    #[test]
    fn travel_blocks_follow_their_event() {
        let l = ledger(vec![
            block("task", 1, ts(9, 0), ts(10, 0)),
            // Stays.
            travel_block("a", 2, ts(9, 40), ts(10, 0)),
            // Its event moved.
            travel_block("b", 3, ts(11, 40), ts(12, 0)),
            // Its event is gone.
            travel_block("c", 4, ts(13, 40), ts(14, 0)),
            // Running: never moved or deleted.
            travel_block("d", 5, ts(7, 50), ts(8, 10)),
        ]);
        let want = [
            wanted("a", ts(9, 40), ts(10, 0)),
            wanted("b", ts(12, 40), ts(13, 0)),
            wanted("e", ts(15, 40), ts(16, 0)),
        ];
        let keys: BTreeSet<UnitKey> = want.iter().map(|w| w.key.clone()).collect();
        let c: BTreeMap<UnitKey, Content> = keys
            .iter()
            .map(|k| (k.clone(), content("Travel")))
            .collect();
        let ops = diff_travel(&l, &want, &keys, &none(), &c, ts(8, 0));
        assert_eq!(
            ops,
            [
                Op::Delete { index: 3 },
                Op::Update {
                    index: 2,
                    start: ts(12, 40),
                    end: ts(13, 0)
                },
                Op::Create {
                    key: trip_key("e", recupero_planner::Leg::To),
                    start: ts(15, 40),
                    end: ts(16, 0)
                },
            ]
        );
        // Unit blocks are not the planner's business here, and travel
        // blocks are not the planner's.
        let (existing, _) = l.existing(ts(8, 0), |k| k.task.clone());
        assert_eq!(existing.len(), 1);
    }

    #[test]
    fn travel_changed_by_hand_or_deleted_stays_so() {
        let mut fixed = travel_block("a", 2, ts(9, 30), ts(10, 0));
        fixed.fixed = true;
        let mut l = ledger(vec![fixed]);
        l.avoid.push(AvoidEntry {
            task: "b".into(),
            item: None,
            travel: Some("to".into()),
            start: ts(11, 40),
            end: ts(12, 0),
        });
        let mut want = vec![
            wanted("a", ts(9, 40), ts(10, 0)),
            wanted("b", ts(11, 40), ts(12, 0)),
            wanted("c", ts(13, 40), ts(14, 0)),
        ];
        let keys: BTreeSet<UnitKey> = want.iter().map(|w| w.key.clone()).collect();
        let settled = settle_travel(&l, &mut want, ts(8, 0));
        assert_eq!(settled, [(0, vec![0])]);
        let left: Vec<&str> = want.iter().map(|w| w.key.task.as_str()).collect();
        assert_eq!(left, ["c"]);
        let ops = diff_travel(&l, &want, &keys, &none(), &BTreeMap::new(), ts(8, 0));
        assert!(matches!(ops.as_slice(), [Op::Create { .. }]), "{ops:?}");
        // Its event gone: the block changed by hand goes too.
        let ops = diff_travel(&l, &[], &none(), &none(), &BTreeMap::new(), ts(8, 0));
        assert_eq!(ops, [Op::Delete { index: 0 }]);
    }

    #[test]
    fn travel_blocks_are_adopted_and_avoided_by_kind() {
        let b = travel_block("a", 7, ts(9, 40), ts(10, 0));
        let mut e = event_of(&b);
        e.recupero_travel = Some("to".into());
        e.summary = Some("Travel".into());
        let open = BTreeSet::from([trip_key("a", recupero_planner::Leg::To)]);
        let mut l = ledger(vec![]);
        let found = reconcile(&mut l, &[&e], &open, &none(), ts(8, 0));
        assert_eq!(found.adopted, 1);
        assert_eq!(l.blocks[0].key(), trip_key("a", recupero_planner::Leg::To));
        assert!(!l.blocks[0].fixed);
        // Deleted by hand: that trip is not written again.
        let found = reconcile(&mut l, &[], &open, &none(), ts(8, 0));
        assert_eq!(found.deleted, 1);
        assert_eq!(l.avoid[0].key(), trip_key("a", recupero_planner::Leg::To));
        assert_eq!(l.avoid(|k| k.task.clone()), []);
        // A kind this build does not know is left alone.
        let mut odd = e.clone();
        odd.recupero_travel = Some("sideways".into());
        let mut l = ledger(vec![]);
        assert_eq!(
            reconcile(&mut l, &[&odd], &open, &none(), ts(8, 0)).adopted,
            0
        );
    }

    #[test]
    fn blocks_are_held_while_their_to_do_may_be_in_an_unread_source() {
        let from = |source: &str, b: LedgerBlock| LedgerBlock {
            source: Some(source.into()),
            ..b
        };
        let (start, end) = (ts(9, 0), ts(10, 0));
        let mut l = ledger(vec![
            from("down", block("down", 1, start, end)),
            from("up", block("gone", 2, start, end)),
            // Its to-do is now known from a source that was read.
            from("down", block("moved", 3, start, end)),
            from("renamed", block("renamed", 4, start, end)),
            block("old", 5, start, end),
            travel_block("old", 6, ts(8, 40), ts(9, 0)),
            // To an event: no block of its own.
            travel_block("event", 7, start, end),
        ]);
        let mut sources = Sources {
            of: BTreeMap::from([("moved", "up")]),
            read: BTreeSet::from(["up"]),
            unread: BTreeSet::from(["down"]),
        };
        let mut want = keys(&["down", "renamed", "old"]);
        want.insert(trip_key("old", recupero_planner::Leg::To));
        assert_eq!(l.held(&sources), want);
        let ops = diff_travel(&l, &[], &none(), &want, &BTreeMap::new(), ts(8, 0));
        assert_eq!(ops, [Op::Delete { index: 6 }]);

        l.record_sources(&sources);
        assert_eq!(l.blocks[2].source.as_deref(), Some("up"));
        assert_eq!(l.blocks[4].source, None);

        // Every source read: nothing is held.
        sources.unread.clear();
        assert_eq!(l.held(&sources), none());
    }

    #[test]
    fn a_trip_that_has_ended_is_not_written_again() {
        // The block of the first trip has ended; that of the same event's
        // next occurrence is still to come and stays where it is.
        let l = ledger(vec![
            travel_block("a", 1, ts(9, 40), ts(10, 0)),
            travel_block("a", 2, ts(14, 40), ts(15, 0)),
        ]);
        let want = [
            wanted("a", ts(9, 40), ts(10, 0)),
            wanted("a", ts(14, 40), ts(15, 0)),
        ];
        let keys = BTreeSet::from([want[0].key.clone()]);
        let c = BTreeMap::from([(want[0].key.clone(), content("Travel"))]);
        assert_eq!(diff_travel(&l, &want, &keys, &none(), &c, ts(10, 0)), []);
    }

    #[test]
    fn a_trip_moved_earlier_by_hand_still_counts_once_it_has_ended() {
        let mut moved = travel_block("a", 1, ts(8, 0), ts(8, 20));
        moved.fixed = true;
        let mut want = vec![wanted("a", ts(9, 40), ts(10, 0))];
        settle_travel(&ledger(vec![moved.clone()]), &mut want, ts(9, 0));
        assert_eq!(want, []);
        // To an errand, which may have been planned again since.
        moved.source = Some("todos".into());
        let mut want = vec![wanted("a", ts(9, 40), ts(10, 0))];
        settle_travel(&ledger(vec![moved]), &mut want, ts(9, 0));
        assert_eq!(want.len(), 1);
    }
}
