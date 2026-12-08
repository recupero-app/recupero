//! Parses the to-dos of the sandbox's default scenario
//! (github.com/recupero-app/sandbox, `scenarios/default/tasks/`). The files
//! in `fixtures/` are copies of the seed; like the seed script, the test
//! fills in the `{{DAY±n}}` placeholders relative to a seed date.

use jiff::{SignedDuration, Timestamp, civil};
use recupero_caldav::{DateValue, Estimate, EstimateSource, Task, TaskStatus, parse_task};

const SEED_DATE: civil::Date = civil::date(2027, 1, 4);

/// Replaces `{{DAY+n}}` with the date `n` days after [`SEED_DATE`] as
/// `YYYYMMDD`, as the sandbox's seed script does.
fn expand(template: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{DAY") {
        out.push_str(&rest[..start]);
        let end = rest[start..].find("}}").unwrap() + start;
        let offset: i32 = rest[start + 5..end].parse().unwrap();
        let day = SEED_DATE
            .checked_add(jiff::Span::new().days(offset))
            .unwrap();
        out.push_str(&day.strftime("%Y%m%d").to_string());
        rest = &rest[end + 2..];
    }
    out.push_str(rest);
    // The seed stores CRLF, as iCalendar requires.
    out.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn load(name: &str, template: &str) -> Task {
    parse_task(
        &format!("/dav.php/calendars/alex/tasks/{name}"),
        None,
        &expand(template),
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
