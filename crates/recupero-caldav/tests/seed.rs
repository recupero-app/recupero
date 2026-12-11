//! Parses the to-dos of the sandbox's default scenario
//! (github.com/schreibtischhelden/caldav-sandbox-baikal,
//! `scenarios/default/tasks/`). The files in `fixtures/` are copies of the
//! seed; like the seed script, the test fills in the `{{DAY±n}}`
//! placeholders relative to a seed date.

mod common;

use jiff::{SignedDuration, Timestamp, civil};
use recupero_caldav::{DateValue, Estimate, EstimateSource, Task, TaskStatus, parse_task};

const SEED_DATE: civil::Date = civil::date(2027, 1, 4);

fn load(name: &str, template: &str) -> Task {
    parse_task(
        &format!("/dav.php/calendars/alex/tasks/{name}"),
        None,
        &common::expand(template, SEED_DATE),
    )
    .unwrap()
    .unwrap()
}

fn tasks() -> Vec<Task> {
    vec![
        load(
            "01-quarterly-report.ics",
            include_str!("fixtures/01-quarterly-report.ics"),
        ),
        load(
            "02-call-plumber.ics",
            include_str!("fixtures/02-call-plumber.ics"),
        ),
        load(
            "03-tax-return.ics",
            include_str!("fixtures/03-tax-return.ics"),
        ),
        load(
            "04-buy-groceries.ics",
            include_str!("fixtures/04-buy-groceries.ics"),
        ),
        load(
            "05-renew-passport.ics",
            include_str!("fixtures/05-renew-passport.ics"),
        ),
        load(
            "06-book-flights.ics",
            include_str!("fixtures/06-book-flights.ics"),
        ),
        load(
            "07-return-library-books.ics",
            include_str!("fixtures/07-return-library-books.ics"),
        ),
    ]
}

#[allow(clippy::unnecessary_wraps)] // compared with optional fields
fn instant(s: &str) -> Option<DateValue> {
    Some(DateValue::Instant(s.parse::<Timestamp>().unwrap()))
}

#[allow(clippy::unnecessary_wraps)]
fn estimate(minutes: i64, source: EstimateSource) -> Option<Estimate> {
    Some(Estimate {
        duration: SignedDuration::from_mins(minutes),
        source,
    })
}

#[test]
fn reads_all_seed_tasks() {
    let tasks = tasks();
    assert_eq!(tasks.len(), 7);
    assert_eq!(tasks.iter().filter(|t| t.is_open()).count(), 6);
    for (i, task) in tasks.iter().enumerate() {
        assert_eq!(task.uid, format!("recupero-mock-0{}", i + 1));
    }
}

#[test]
fn maps_every_field() {
    use EstimateSource::{Duration, EstimatedDuration};
    let t = tasks();

    // 01: due +3, priority 1, X-ESTIMATED-DURATION PT2H
    assert_eq!(t[0].summary.as_deref(), Some("Write quarterly report"));
    assert_eq!(t[0].due, instant("2027-01-07T17:00:00Z"));
    assert_eq!(t[0].start, None);
    assert_eq!(t[0].priority, Some(1));
    assert_eq!(t[0].status, TaskStatus::NeedsAction);
    assert_eq!(t[0].estimate, estimate(120, EstimatedDuration));

    // 02: no due date, priority 5, no estimate
    assert_eq!(t[1].due, None);
    assert_eq!(t[1].priority, Some(5));
    assert_eq!(t[1].estimate, None);

    // 03: DTSTART +1 09:00Z with DURATION PT3H, in process
    assert_eq!(t[2].start, instant("2027-01-05T09:00:00Z"));
    assert_eq!(t[2].due, None);
    assert_eq!(t[2].estimate, estimate(180, Duration));
    assert_eq!(t[2].status, TaskStatus::InProcess);
    assert_eq!(t[2].percent_complete, Some(20));
    assert!(t[2].is_open());

    // 04: nothing but a summary
    assert_eq!(t[3].summary.as_deref(), Some("Buy groceries"));
    assert_eq!(
        (t[3].due, t[3].start, t[3].priority, t[3].estimate),
        (None, None, None, None)
    );
    assert_eq!(t[3].status, TaskStatus::NeedsAction);

    // 05: all-day due +7, priority 2, PT45M
    assert_eq!(t[4].due, Some(DateValue::Date(civil::date(2027, 1, 11))));
    assert_eq!(t[4].priority, Some(2));
    assert_eq!(t[4].estimate, estimate(45, EstimatedDuration));

    // 06: due -5, completed -4
    assert_eq!(t[5].status, TaskStatus::Completed);
    assert_eq!(
        t[5].completed,
        Some("2026-12-31T15:30:00Z".parse().unwrap())
    );
    assert_eq!(t[5].due, instant("2026-12-30T12:00:00Z"));
    assert!(!t[5].is_open());

    // 07: overdue -2, priority 6, PT20M
    assert_eq!(t[6].due, instant("2027-01-02T12:00:00Z"));
    assert_eq!(t[6].priority, Some(6));
    assert_eq!(t[6].estimate, estimate(20, EstimatedDuration));
    assert!(t[6].is_open());
}

#[test]
fn every_fixture_holds_one_vtodo() {
    let fixtures = common::fixtures();
    assert_eq!(fixtures.len(), 7);
    for (name, template) in &fixtures {
        let todos = common::vtodo_properties(&common::expand(template, SEED_DATE));
        assert_eq!(todos.len(), 1, "{name}");
    }
}

#[test]
fn comparison_ignores_form_and_reports_meaning() {
    let ics = |body: &str| {
        format!("BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\n{body}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n")
    };
    let original = common::vtodo_properties(&ics(
        "UID:a\r\nSUMMARY:Write report\r\nDUE;VALUE=DATE-TIME;TZID=UTC:20270107T170000",
    ));

    // Folding, line ends, case of names, order of properties and
    // parameters do not matter.
    let same = common::vtodo_properties(
        &ics("due;tzid=UTC;value=DATE-TIME:20270107T170000\r\nSUMMARY:Write\r\n  report\r\nUID:a")
            .replace("\r\n", "\n"),
    );
    assert_eq!(common::diff(&original, &same), "");

    // A changed value, a removed task and an added task do.
    let mut changed = common::vtodo_properties(&ics(
        "UID:a\r\nSUMMARY:Write report\r\nDUE;VALUE=DATE-TIME;TZID=UTC:20270108T170000",
    ));
    changed.extend(common::vtodo_properties(&ics("UID:b")));
    let diff = common::diff(&original, &changed);
    assert!(
        diff.contains("- fixture: DUE;TZID=UTC;VALUE=DATE-TIME:20270107T170000"),
        "{diff}"
    );
    assert!(
        diff.contains("+ sandbox: DUE;TZID=UTC;VALUE=DATE-TIME:20270108T170000"),
        "{diff}"
    );
    assert!(diff.contains("UID b: only in the sandbox"), "{diff}");
    assert!(common::diff(&changed, &original).contains("UID b: only in the fixtures"));
}
