//! Integration tests against a running sandbox
//! (github.com/recupero-app/sandbox, default scenario). Built only with
//! the `sandbox-tests` feature:
//!
//! ```sh
//! cargo test -p recupero-caldav --features sandbox-tests --test sandbox
//! ```
//!
//! The test account comes from `RECUPERO_SANDBOX_USER` and
//! `RECUPERO_SANDBOX_PASSWORD`; in CI the sandbox action provides both.
//! `RECUPERO_SANDBOX_URL` overrides the `CalDAV` URL (default
//! `http://127.0.0.1:8800/dav.php/`). If `RECUPERO_SANDBOX_SEED_DATE` is
//! set to the sandbox's seed date (`YYYY-MM-DD`), the dates are checked too;
//! `fixtures_match_the_sandbox` needs it.

mod common;

use jiff::{SignedDuration, civil};
use recupero_caldav::{Agent, Client, DateValue, Error, TaskStatus, agent};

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

#[test]
fn discovers_the_task_list_only() {
    let agent = agent();
    let client = client(&agent, &url());
    let lists = client.task_lists().unwrap();
    let hrefs: Vec<&str> = lists.iter().map(|c| c.href.as_str()).collect();
    assert_eq!(hrefs, ["/dav.php/calendars/alex/tasks/"]);
    assert!(lists[0].change_token.is_some());
}

#[test]
fn discovers_from_the_server_root() {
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
fn reads_the_seeded_tasks() {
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
    let agent = agent();
    let client = client(&agent, &url());
    let personal = client
        .collection("/dav.php/calendars/alex/personal/")
        .unwrap();
    assert!(!personal.supports_vtodo);
    assert!(client.collection("/dav.php/calendars/alex/nope/").is_err());
}

/// The copies in `fixtures/` must mean the same as the sandbox's default
/// scenario, so that the unit tests keep testing what the sandbox serves.
/// Catches a changed scenario, at the latest when Dependabot raises the
/// sandbox pin.
#[test]
fn fixtures_match_the_sandbox() {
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
