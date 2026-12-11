//! Integration tests against a running sandbox
//! (github.com/schreibtischhelden/caldav-sandbox-baikal).
//! Built only with the `sandbox-tests` feature:
//!
//! ```sh
//! cargo test -p recupero-caldav --features sandbox-tests --test sandbox
//! ```
//!
//! The test account comes from `RECUPERO_SANDBOX_USER` and
//! `RECUPERO_SANDBOX_PASSWORD`; in CI the sandbox action provides both.
//! `RECUPERO_SANDBOX_URL` overrides the `CalDAV` URL (default
//! `http://127.0.0.1:8800/dav.php/`).
//!
//! `RECUPERO_SANDBOX_SCENARIO` names the sandbox's scenario: the task tests
//! need `default` (or the variable unset), the event tests `full-week`;
//! the others return early. If `RECUPERO_SANDBOX_SEED_DATE` is set to the
//! sandbox's seed date (`YYYY-MM-DD`), the task dates are checked too;
//! `fixtures_match_the_sandbox` needs it. The event tests default to
//! 2027-03-28.

mod common;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp, civil};
use std::collections::BTreeMap;

use recupero_caldav::{
    Agent, Client, Content, DateValue, Error, Event, EventStatus, Events, TaskStatus, agent,
};

/// A required environment variable; the tests cannot run without it.
fn required(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            panic!("{name} is not set; set it to the sandbox's test account (see README)")
        })
}

fn user() -> String {
    required("RECUPERO_SANDBOX_USER")
}

fn password() -> String {
    required("RECUPERO_SANDBOX_PASSWORD")
}

/// A client for the sandbox's test account at `url`.
fn client<'a>(agent: &'a Agent, url: &str) -> Client<'a> {
    Client::new(agent, url, &user(), &password()).unwrap()
}

fn url() -> String {
    std::env::var("RECUPERO_SANDBOX_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8800/dav.php/".to_owned())
}

fn seed_date() -> Option<civil::Date> {
    std::env::var("RECUPERO_SANDBOX_SEED_DATE")
        .ok()
        .filter(|d| !d.is_empty())
        .map(|d| {
            d.parse()
                .expect("RECUPERO_SANDBOX_SEED_DATE must be YYYY-MM-DD")
        })
}

/// The sandbox's scenario, `default` if not set.
fn scenario() -> String {
    std::env::var("RECUPERO_SANDBOX_SCENARIO")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_owned())
}

/// Whether the sandbox runs the default scenario, which the task tests
/// expect.
fn default_scenario() -> bool {
    scenario() == "default"
}

/// Whether the sandbox runs the `full-week` scenario, which the event tests
/// expect.
fn full_week() -> bool {
    scenario() == "full-week"
}

#[test]
fn discovers_the_task_list_only() {
    if !default_scenario() {
        return;
    }
    let agent = agent();
    let client = client(&agent, &url());
    let lists = client.task_lists().unwrap();
    let hrefs: Vec<&str> = lists.iter().map(|c| c.href.as_str()).collect();
    assert_eq!(hrefs, ["/dav.php/calendars/alex/tasks/"]);
    assert!(lists[0].change_token.is_some());
}

#[test]
fn discovers_from_the_server_root() {
    if !default_scenario() {
        return;
    }
    // Only scheme and host: discovery goes through /.well-known/caldav.
    let url = url();
    let root = &url[..url.find("/dav.php").unwrap()];
    let agent = agent();
    let client = client(&agent, root);
    let lists = client.task_lists().unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].href, "/dav.php/calendars/alex/tasks/");
}

#[test]
fn follows_changes_incrementally_and_by_etags() {
    if !default_scenario() {
        return;
    }
    let agent = agent();
    let client = client(&agent, &url());
    let path = "/dav.php/calendars/alex/tasks/";
    let collection = client.collection(path).unwrap();
    let token = collection
        .sync_token
        .expect("the sandbox supports sync-collection");
    let tasks = client.tasks(path).unwrap().tasks;
    let known: BTreeMap<String, Option<String>> = tasks
        .iter()
        .map(|t| (t.href.clone(), t.etag.clone()))
        .collect();

    // Nothing changed since the token: nothing to fetch.
    let delta = client
        .delta(path, Content::Todos, Some(&token), &known)
        .unwrap();
    assert!(delta.incremental);
    assert_eq!((delta.changed.len(), delta.removed.len()), (0, 0));
    assert!(delta.sync_token.is_some());

    // A token the server does not know: the ETags are compared instead.
    let delta = client
        .delta(
            path,
            Content::Todos,
            Some("urn:recupero:not-a-token"),
            &known,
        )
        .unwrap();
    assert!(!delta.incremental);
    assert_eq!((delta.changed.len(), delta.removed.len()), (0, 0));

    // Unknown to-dos are fetched, missing ones reported as removed.
    let mut partial = known.clone();
    let first = partial.keys().next().unwrap().clone();
    partial.remove(&first);
    partial.insert(format!("{path}gone.ics"), Some("\"x\"".to_owned()));
    let delta = client.delta(path, Content::Todos, None, &partial).unwrap();
    let changed: Vec<&str> = delta.changed.iter().map(|o| o.href.as_str()).collect();
    assert_eq!(changed, [first.as_str()]);
    assert_eq!(delta.removed, [format!("{path}gone.ics")]);
}

#[test]
fn reads_the_seeded_tasks() {
    if !default_scenario() {
        return;
    }
    let agent = agent();
    let client = client(&agent, &url());
    let collection = client.collection("/dav.php/calendars/alex/tasks/").unwrap();
    assert!(collection.supports_vtodo);

    let read = client.tasks(&collection.href).unwrap();
    assert!(read.skipped.is_empty(), "{:?}", read.skipped);
    let tasks = read.tasks;
    assert_eq!(tasks.len(), 7);
    assert_eq!(tasks.iter().filter(|t| t.is_open()).count(), 6);
    assert!(tasks.iter().all(|t| t.etag.is_some()));
    assert!(
        tasks
            .iter()
            .all(|t| t.href.starts_with("/dav.php/calendars/alex/tasks/"))
    );

    let by_uid = |n: u8| {
        tasks
            .iter()
            .find(|t| t.uid == format!("recupero-mock-0{n}"))
            .unwrap()
    };
    assert_eq!(by_uid(1).priority, Some(1));
    assert_eq!(
        by_uid(1).estimate.unwrap().duration,
        SignedDuration::from_hours(2)
    );
    assert_eq!(by_uid(3).status, TaskStatus::InProcess);
    assert_eq!(by_uid(6).status, TaskStatus::Completed);
    assert!(matches!(by_uid(5).due, Some(DateValue::Date(_))));

    if let Some(day0) = seed_date() {
        let day = |n: i32| day0.checked_add(jiff::Span::new().days(n)).unwrap();
        assert_eq!(by_uid(5).due, Some(DateValue::Date(day(7))));
        let utc = |n, h| {
            DateValue::Instant(
                jiff::tz::TimeZone::UTC
                    .to_timestamp(day(n).at(h, 0, 0, 0))
                    .unwrap(),
            )
        };
        assert_eq!(by_uid(1).due, Some(utc(3, 17)));
        assert_eq!(by_uid(3).start, Some(utc(1, 9)));
        assert_eq!(by_uid(7).due, Some(utc(-2, 12)));
    }
}

#[test]
fn reports_wrong_credentials() {
    let agent = agent();
    // A wrong password derived from the real one (reversed; differs for
    // any password that is not a palindrome).
    let wrong: String = password().chars().rev().collect();
    let client = Client::new(&agent, &url(), &user(), &wrong).unwrap();
    assert!(matches!(
        client.task_lists(),
        Err(Error::Status { status: 401, .. })
    ));
}

#[test]
fn refuses_an_event_calendar_without_tasks() {
    if !default_scenario() {
        return;
    }
    let agent = agent();
    let client = client(&agent, &url());
    let personal = client
        .collection("/dav.php/calendars/alex/personal/")
        .unwrap();
    assert!(!personal.supports_vtodo);
    assert!(personal.supports_vevent);
    assert!(client.collection("/dav.php/calendars/alex/nope/").is_err());
}

/// The copies in `fixtures/` must mean the same as the sandbox's default
/// scenario, so that the unit tests keep testing what the sandbox serves.
/// Catches a changed scenario, at the latest when Dependabot raises the
/// sandbox pin.
#[test]
fn fixtures_match_the_sandbox() {
    if !default_scenario() {
        return;
    }
    let seed_date = seed_date().expect(
        "RECUPERO_SANDBOX_SEED_DATE is not set; set it to the seed date the sandbox was started with",
    );
    let agent = agent();
    let client = client(&agent, &url());

    let mut sandbox = std::collections::BTreeMap::new();
    for object in client
        .vtodo_objects(&format!("/dav.php/calendars/{}/tasks/", user()))
        .unwrap()
    {
        sandbox.extend(common::vtodo_properties(&object.data));
    }
    let mut fixtures = std::collections::BTreeMap::new();
    for (_, template) in common::fixtures() {
        fixtures.extend(common::vtodo_properties(&common::expand(
            &template, seed_date,
        )));
    }

    let diff = common::diff(&fixtures, &sandbox);
    assert!(
        diff.is_empty(),
        "crates/recupero-caldav/tests/fixtures/ no longer match the sandbox's default scenario \
         (seed date {seed_date}). Copy the changed files from the sandbox's \
         scenarios/default/tasks/ and adjust the unit tests:\n{diff}"
    );
}

/// Day `n` of the `full-week` scenario.
fn day(n: i32) -> civil::Date {
    let day0 = seed_date().unwrap_or(civil::date(2027, 3, 28));
    day0.checked_add(Span::new().days(n)).unwrap()
}

fn berlin() -> TimeZone {
    TimeZone::get("Europe/Berlin").unwrap()
}

/// Local time in Europe/Berlin, where the scenario's times are.
fn local(n: i32, hour: i8, minute: i8) -> Timestamp {
    berlin()
        .to_timestamp(day(n).at(hour, minute, 0, 0))
        .unwrap()
}

/// The events of one of the test account's calendars from the start of
/// day `from` to the start of day `to`, local time.
fn events(calendar: &str, from: i32, to: i32) -> Events {
    let agent = agent();
    let client = client(&agent, &url());
    let path = format!("/dav.php/calendars/{}/{calendar}/", user());
    let read = client
        .events(&path, local(from, 0, 0), local(to, 0, 0))
        .unwrap();
    assert!(read.skipped.is_empty(), "{:?}", read.skipped);
    assert!(read.events.iter().all(|e| e.href.starts_with(&path)));
    read
}

fn by_uid<'a>(events: &'a [Event], uid: &str) -> Vec<&'a Event> {
    events
        .iter()
        .filter(|e| e.uid == format!("recupero-full-week-{uid}"))
        .collect()
}

#[test]
fn tells_event_calendars_from_task_lists() {
    if !full_week() {
        return;
    }
    let agent = agent();
    let client = client(&agent, &url());
    let lists = client.task_lists().unwrap();
    assert_eq!(lists.len(), 1);
    assert!(lists[0].href.ends_with("/tasks/"));
    for calendar in ["personal", "work", "birthdays", "holidays", "absences"] {
        let c = client
            .collection(&format!("/dav.php/calendars/{}/{calendar}/", user()))
            .unwrap();
        assert!(c.supports_vevent, "{calendar}");
        assert!(!c.supports_vtodo, "{calendar}");
    }
}

#[test]
fn expands_the_weekly_sync() {
    if !full_week() {
        return;
    }
    // Days -1 to +15: the occurrence of day 0 is moved to day +2, the one
    // of day +7 is cancelled (EXDATE), day +14 is regular.
    let read = events("personal", -1, 15);
    let sync = by_uid(&read.events, "weekly-sync");
    let spans: Vec<_> = sync.iter().map(|e| e.span(&berlin()).unwrap()).collect();
    assert_eq!(
        spans,
        [
            (local(2, 14, 0), local(2, 14, 30)),
            (local(14, 9, 30), local(14, 10, 0)),
        ]
    );
    assert!(sync.iter().all(|e| !e.recurring && !e.transparent));
    assert!(sync.iter().all(|e| e.status == EventStatus::Confirmed));
}

#[test]
fn reads_personal_event_flags() {
    if !full_week() {
        return;
    }
    let read = events("personal", 0, 7);
    let one = |name: &str| {
        let found = by_uid(&read.events, name);
        assert_eq!(found.len(), 1, "{name}");
        found[0].clone()
    };
    let lunch = one("cancelled-lunch");
    assert_eq!(lunch.status, EventStatus::Cancelled);
    assert_eq!(
        lunch.span(&berlin()),
        Some((local(3, 12, 0), local(3, 13, 0)))
    );
    assert_eq!(one("tentative-viewing").status, EventStatus::Tentative);
    let dentist = one("dentist");
    assert_eq!(dentist.status, EventStatus::Confirmed);
    assert!(!dentist.transparent);
    assert_eq!(
        dentist.span(&berlin()),
        Some((local(1, 13, 0), local(1, 14, 0)))
    );
    let gym = one("gym");
    let utc = TimeZone::UTC.to_timestamp(day(4).at(17, 0, 0, 0)).unwrap();
    assert_eq!(gym.start, DateValue::Instant(utc));
    assert!(read.events.iter().all(|e| e.recupero_task.is_none()));
}

#[test]
fn expands_the_working_hours() {
    if !full_week() {
        return;
    }
    // Four blocks a day on days 0 to 4, at the same local time across the
    // change to summer time.
    let read = events("work", 0, 7);
    assert_eq!(read.events.len(), 20);
    let stand_up = by_uid(&read.events, "work-1");
    let starts: Vec<_> = stand_up
        .iter()
        .map(|e| e.span(&berlin()).unwrap().0)
        .collect();
    assert_eq!(starts, (0..5).map(|n| local(n, 8, 0)).collect::<Vec<_>>());
    assert!(read.events.iter().all(|e| !e.recurring));
}

#[test]
fn expands_yearly_birthdays_as_all_day_events() {
    if !full_week() {
        return;
    }
    let read = events("birthdays", 0, 7);
    assert_eq!(read.events.len(), 2);
    for (name, n) in [("birthday-sam", 2), ("birthday-kim", 5)] {
        let found = by_uid(&read.events, name);
        assert_eq!(found.len(), 1, "{name}");
        let e = found[0];
        assert!(!e.recurring, "{name}");
        assert!(e.transparent, "{name}");
        assert_eq!(e.start, DateValue::Date(day(n)));
        assert_eq!(
            e.span(&berlin()),
            Some((local(n, 0, 0), local(n + 1, 0, 0)))
        );
    }
}

#[test]
fn reads_all_day_holidays_and_absences() {
    if !full_week() {
        return;
    }
    let holidays = events("holidays", 0, 14);
    assert_eq!(holidays.events.len(), 2);
    assert!(holidays.events.iter().all(|e| !e.transparent));

    let absences = events("absences", 0, 14);
    let other = &by_uid(&absences.events, "absence-other")[0];
    assert!(other.transparent);
    assert_eq!(
        other.span(&berlin()),
        Some((local(5, 0, 0), local(9, 0, 0)))
    );
    let own = &by_uid(&absences.events, "absence-own")[0];
    assert!(!own.transparent);
    assert_eq!(own.span(&berlin()), Some((local(8, 0, 0), local(10, 0, 0))));

    // Outside the range: nothing.
    assert_eq!(events("absences", 20, 21).events, []);
}

/// Whether the sandbox runs the `baikal-admin-calendar` scenario: its
/// calendar `default` has a time zone Baïkal cannot read, so it fails on
/// every request with `<c:expand>`; `personal` is a normal calendar.
fn admin_calendar() -> bool {
    scenario() == "baikal-admin-calendar"
}

/// A weekly meeting in Berlin (a `TZID` without `VTIMEZONE`) across the
/// change to winter time, with one occurrence moved and one taken out.
const WEEKLY_WITH_EXCEPTIONS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Recupero//Tests//EN\r\n\
    BEGIN:VEVENT\r\nUID:recupero-test-weekly\r\nDTSTAMP:20261001T000000Z\r\n\
    DTSTART;TZID=Europe/Berlin:20261014T090000\r\nDTEND;TZID=Europe/Berlin:20261014T100000\r\n\
    RRULE:FREQ=WEEKLY;BYDAY=WE;COUNT=6\r\nEXDATE;TZID=Europe/Berlin:20261028T090000\r\n\
    SUMMARY:Weekly\r\nEND:VEVENT\r\n\
    BEGIN:VEVENT\r\nUID:recupero-test-weekly\r\nDTSTAMP:20261001T000000Z\r\n\
    RECURRENCE-ID;TZID=Europe/Berlin:20261021T090000\r\n\
    DTSTART;TZID=Europe/Berlin:20261022T140000\r\nDTEND;TZID=Europe/Berlin:20261022T153000\r\n\
    SUMMARY:Weekly (moved)\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

/// The busy spans of `events`, sorted.
fn spans_of(events: &[&Event]) -> Vec<(Timestamp, Timestamp)> {
    let mut spans: Vec<_> = events.iter().filter_map(|e| e.span(&berlin())).collect();
    spans.sort();
    spans
}

#[test]
fn expands_recurring_events_itself_where_the_server_cannot() {
    if !admin_calendar() {
        return;
    }
    let agent = agent();
    let client = client(&agent, &url());
    let calendar = |name: &str| format!("/dav.php/calendars/{}/{name}/", user());
    let from: Timestamp = "2026-10-12T00:00:00Z".parse().unwrap();
    let to: Timestamp = "2026-11-30T00:00:00Z".parse().unwrap();

    let mut read = BTreeMap::new();
    for name in ["personal", "default"] {
        let href = format!("{}recupero-test-weekly.ics", calendar(name));
        let etag = client
            .put(
                &href,
                WEEKLY_WITH_EXCEPTIONS,
                recupero_caldav::Condition::Absent,
            )
            .unwrap()
            .expect("Baïkal sends the ETag of a new object");
        let events = client.events(&calendar(name), from, to);
        client.delete(&href, &etag).unwrap();
        read.insert(name, events.unwrap());
    }

    // `personal` expanded by the server, `default` by Recupero.
    let server = &read["personal"];
    let own = &read["default"];
    assert!(server.fallbacks.is_empty(), "{:?}", server.fallbacks);
    assert!(
        own.fallbacks
            .iter()
            .any(recupero_caldav::Fallback::expansion_broken),
        "{:?}",
        own.fallbacks
    );
    let weekly = |events: &Events| -> Vec<(Timestamp, Timestamp)> {
        let weekly: Vec<&Event> = events
            .events
            .iter()
            .filter(|e| e.uid == "recupero-test-weekly")
            .collect();
        spans_of(&weekly)
    };
    let expected = weekly(server);
    assert_eq!(expected.len(), 5, "6 weeks, one taken out: {expected:?}");
    assert_eq!(weekly(own), expected);
    assert!(own.events.iter().all(|e| !e.recurring));

    // Not asking the server at all reads `default` without a fallback.
    let again = client
        .without_expansion()
        .events(&calendar("default"), from, to)
        .unwrap();
    assert!(again.fallbacks.is_empty(), "{:?}", again.fallbacks);
    assert_eq!(again.events.len(), own.events.len() - 5);
}
