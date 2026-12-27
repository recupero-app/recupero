//! Rules reading and writing calendar objects must keep, checked with
//! random input. A failing case is saved in `proptest-regressions/` and
//! run first from then on: commit that file.

use std::fmt::Write as _;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, civil};
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::FileFailurePersistence;
use recupero_caldav::{
    BlockEvent, DateValue, block_ics, duration_value, normalize, parse_duration, parse_events,
    parse_events_in, parse_task, patch_vtodo,
};

/// Names the parsers look at, and some they do not.
const NAMES: [&str; 24] = [
    "UID",
    "DTSTART",
    "DTEND",
    "DUE",
    "DURATION",
    "COMPLETED",
    "RRULE",
    "RDATE",
    "EXDATE",
    "RECURRENCE-ID",
    "SUMMARY",
    "DESCRIPTION",
    "CATEGORIES",
    "GEO",
    "COLOR",
    "PRIORITY",
    "STATUS",
    "RELATED-TO",
    "X-ESTIMATED-DURATION",
    "X-RECUPERO-ESTIMATE",
    "X-RECUPERO-DAY",
    "X-RECUPERO-WINDOW",
    "X-RECUPERO-HASH",
    "X-OTHER",
];

fn seconds() -> impl Strategy<Value = Timestamp> {
    // 1970 to 2100.
    (0_i64..4_102_444_800).prop_map(|s| Timestamp::from_second(s).unwrap())
}

/// A date or date-time as calendars write it, often close to a valid one.
fn date_text() -> impl Strategy<Value = String> {
    let date = (0_u16..10_000, 0_u8..14, 0_u8..33);
    let time = option::of((0_u8..26, 0_u8..62, 0_u8..62));
    (date, time, any::<bool>()).prop_map(|((y, m, d), time, utc)| {
        let mut out = format!("{y:04}{m:02}{d:02}");
        if let Some((h, min, s)) = time {
            write!(out, "T{h:02}{min:02}{s:02}{}", if utc { "Z" } else { "" }).unwrap();
        }
        out
    })
}

fn rule() -> impl Strategy<Value = String> {
    let freq = select(vec!["DAILY", "WEEKLY", "MONTHLY", "YEARLY", "HOURLY"]);
    let part = prop_oneof![
        (0_u32..500).prop_map(|n| format!("COUNT={n}")),
        any::<u32>().prop_map(|n| format!("INTERVAL={n}")),
        (0_u32..5).prop_map(|n| format!("INTERVAL={n}")),
        date_text().prop_map(|d| format!("UNTIL={d}")),
        (-60_i32..60, select(vec!["MO", "TU", "SA", "SU", "XX"]))
            .prop_map(|(n, d)| format!("BYDAY={n}{d},WE")),
        (-40_i32..40).prop_map(|n| format!("BYMONTHDAY={n}")),
        (0_u8..15).prop_map(|n| format!("BYMONTH={n}")),
        (-400_i32..400).prop_map(|n| format!("BYSETPOS={n}")),
        select(vec!["MO", "SU", "?"]).prop_map(|d| format!("WKST={d}")),
    ];
    (freq, vec(part, 0..4)).prop_map(|(freq, parts)| {
        let mut out = format!("FREQ={freq}");
        for part in parts {
            write!(out, ";{part}").unwrap();
        }
        out
    })
}

fn value() -> impl Strategy<Value = String> {
    prop_oneof![
        date_text(),
        rule(),
        "[-+]?P[0-9]{0,20}[WDT]?[0-9]{0,3}[HMS]?",
        "[0-9]{4}-[0-9]{4}",
        "-?[0-9]{1,3}\\.[0-9]{1,3};-?[0-9]{1,3}",
        "\\PC{0,30}",
        any::<String>(),
    ]
}

fn property() -> impl Strategy<Value = String> {
    let params = select(vec![
        "",
        ";VALUE=DATE",
        ";TZID=Europe/Berlin",
        ";TZID=\"Nowhere\"",
        ";RELTYPE=PARENT",
        ";X=\"",
    ]);
    (select(NAMES.to_vec()), params, value())
        .prop_map(|(name, params, value)| format!("{name}{params}:{value}\r\n"))
}

/// A calendar object of one or two components that begins like a valid
/// one and goes on with random properties.
fn object(component: &'static str) -> impl Strategy<Value = String> {
    vec((any::<bool>(), vec(property(), 0..8)), 1..3).prop_map(move |components| {
        let mut out = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n".to_owned();
        for (valid, properties) in components {
            write!(out, "BEGIN:{component}\r\n").unwrap();
            if valid {
                out.push_str("UID:u\r\nDTSTART:20270104T090000Z\r\n");
            }
            out.extend(properties);
            write!(out, "END:{component}\r\n").unwrap();
        }
        out + "END:VCALENDAR\r\n"
    })
}

/// Reads `ics` in every way there is; only a panic or a hang is wrong.
fn read(ics: &str) {
    let from: Timestamp = "2027-01-01T00:00:00Z".parse().unwrap();
    let to: Timestamp = "2027-03-01T00:00:00Z".parse().unwrap();
    let _ = parse_task("/a.ics", None, ics);
    let _ = parse_events("/a.ics", ics);
    let _ = parse_events_in("/a.ics", ics, from, to);
    let _ = patch_vtodo(ics, &[("X-RECUPERO-EXCLUDE", Some("TRUE"))], from);
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "proptest-regressions/properties.txt",
        ))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn no_text_makes_a_parser_panic(text in any::<String>()) {
        read(&text);
        let _ = parse_duration(&text);
    }

    #[test]
    fn no_calendar_object_makes_a_parser_panic(
        events in object("VEVENT"),
        todos in object("VTODO"),
    ) {
        read(&events);
        read(&todos);
    }

    #[test]
    fn no_duration_like_text_makes_the_parser_panic(
        text in "[-+]?[Pp][0-9]{0,20}[WDT]?[0-9]{0,20}[HMSD]?[0-9]{0,20}[HMS]?",
    ) {
        let _ = parse_duration(&text);
    }

    #[test]
    fn a_written_duration_is_read_as_the_same(minutes in 0_i64..10_000_000) {
        let duration = SignedDuration::from_mins(minutes);
        prop_assert_eq!(parse_duration(&duration_value(duration)), Some(duration));
    }

    #[test]
    fn a_written_block_is_read_as_the_same(
        uid in "recupero-[0-9a-f]{16}-[0-9]{1,3}",
        task_uid in "[!-~]{1,80}",
        summary in any::<String>(),
        description in option::of(any::<String>()),
        (start, minutes) in (seconds(), 1_i64..1000),
    ) {
        let block = BlockEvent {
            uid: &uid,
            task_uid: &task_uid,
            item: Some("0f1e2d3c4b5a6978"),
            travel: None,
            summary: &summary,
            description: description.as_deref(),
            color: Some("steelblue"),
            start,
            end: start + SignedDuration::from_mins(minutes),
            sequence: 1,
            stamp: start,
            hash: "abc123",
        };

        let events = parse_events("/b.ics", &block_ics(&block)).unwrap();

        prop_assert_eq!(events.len(), 1);
        let event = &events[0];
        prop_assert_eq!(event.start, DateValue::Instant(block.start));
        prop_assert_eq!(event.end, Some(DateValue::Instant(block.end)));
        prop_assert_eq!(event.recupero_task.as_deref(), Some(task_uid.as_str()));
        prop_assert_eq!(
            normalize(event.summary.as_deref().unwrap_or_default()),
            normalize(&summary)
        );
        prop_assert_eq!(
            normalize(event.description.as_deref().unwrap_or_default()),
            normalize(description.as_deref().unwrap_or_default())
        );
        // Else every block would look changed by hand.
        prop_assert_eq!(event.hash_input(&TimeZone::UTC), Some(block.hash_input()));
    }

    #[test]
    fn a_control_written_into_a_todo_is_read_as_the_same(
        minutes in 1_i64..100_000,
        day in (1_i16..9999, 1_i8..13, 1_i8..29),
        summary in "[ -~]{0,100}",
        now in seconds(),
    ) {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t\r\nSUMMARY:{summary}\r\n\
             END:VTODO\r\nEND:VCALENDAR\r\n"
        );
        let estimate = SignedDuration::from_mins(minutes);
        let day = civil::date(day.0, day.1, day.2);
        let before = parse_task("/t.ics", None, &ics).unwrap().unwrap();

        let patched = patch_vtodo(
            &ics,
            &[
                ("X-RECUPERO-ESTIMATE", Some(&duration_value(estimate))),
                ("X-RECUPERO-DAY", Some(&recupero_caldav::day_value(day))),
            ],
            now,
        )
        .unwrap();

        let mut after = parse_task("/t.ics", None, &patched).unwrap().unwrap();
        prop_assert_eq!(after.controls.estimate, Some(estimate));
        prop_assert_eq!(after.controls.day, Some(day));
        after.controls = before.controls.clone();
        prop_assert_eq!(after, before);
    }
}

proptest! {
    #[test]
    fn a_subtask_names_its_parent_by_the_parents_uid(
        uid in r"[a-z0-9]{1,8}(\\[,;\\][a-z0-9]{0,8}){0,3}",
    ) {
        let todo = |lines: &str| {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\n{lines}END:VTODO\r\nEND:VCALENDAR\r\n"
            );
            parse_task("/t.ics", None, &ics).unwrap().unwrap()
        };
        let parent = todo(&format!("UID:{uid}\r\n"));
        let child = todo(&format!("UID:c\r\nRELATED-TO:{uid}\r\n"));

        prop_assert_eq!(child.parent, Some(parent.uid));
    }
}
