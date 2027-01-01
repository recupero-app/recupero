//! Planning and writing blocks, against [`Stub`]: blocks are made, moved
//! and deleted.

use std::time::Duration;

use jiff::civil::date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_caldav::{Event, parse_events};
use recupero_config::{Instance, PlanStatus, parse};
use serde_json::json;

use crate::caldav_stub::Stub;
use crate::health::Heartbeat;
use crate::schedule::Scheduler;
use crate::sync::Syncer;

struct World {
    stub: Stub,
    /// Holds the secret file and the worker's data.
    _dir: tempfile::TempDir,
    instance: Instance,
    syncer: Syncer,
    scheduler: Scheduler,
}

fn todo(status: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
         UID:report\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:Report\r\n\
         X-ESTIMATED-DURATION:PT1H\r\nSTATUS:{status}\r\n\
         END:VTODO\r\nEND:VCALENDAR\r\n"
    )
}

/// Monday 4 January 2027.
fn monday(hour: i8) -> Timestamp {
    TimeZone::UTC
        .to_timestamp(date(2027, 1, 4).at(hour, 0, 0, 0))
        .unwrap()
}

impl World {
    /// One open to-do of an hour and an empty target calendar.
    fn new() -> Self {
        let stub = Stub::start(&[("/todos/", "VTODO"), ("/cal/", "VEVENT")]);
        stub.put("/todos/", "report.ics", &todo("NEEDS-ACTION"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), "x\n").unwrap();
        let instance = parse(
            json!({
                "schema_version": 1, "timezone": "UTC",
                "accounts": [{"id": "home", "type": "caldav", "url": stub.url(),
                              "username": "alex", "password": {"secret_file": "pw"}}],
                "task_sources": [{"id": "todos", "account": "home", "collection": "/todos/"}],
                "calendars": [{"id": "main", "account": "home",
                               "collection": "/cal/", "role": "target"}]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        Self {
            syncer: Syncer::new(dir.path()),
            scheduler: Scheduler::new(dir.path(), dir.path()),
            stub,
            _dir: dir,
            instance,
        }
    }

    /// One turn of the worker: read, then plan and write.
    fn run(&mut self) -> PlanStatus {
        self.run_at(monday(6))
    }

    fn run_at(&mut self, now: Timestamp) -> PlanStatus {
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        self.syncer.run(&self.instance, &heartbeat);
        self.scheduler.poll(&self.instance, now, &heartbeat);
        let (plan, _) = self.scheduler.plan(
            &self.instance,
            &self.syncer.tasks(),
            &self.syncer.unread(),
            now,
        );
        assert_eq!(plan.writes.as_ref().unwrap().error, None);
        plan
    }

    /// The blocks in the target calendar; the other events are those the
    /// test put there.
    fn blocks(&self) -> Vec<Event> {
        self.stub
            .objects("/cal/")
            .iter()
            .flat_map(|(href, (_, ics))| parse_events(href, ics).unwrap())
            .filter(|e| e.recupero_task.is_some())
            .collect()
    }

    fn span(event: &Event) -> (Timestamp, Timestamp) {
        event.span(&TimeZone::UTC).unwrap()
    }
}

#[test]
fn an_open_to_do_gets_a_block() {
    let mut world = World::new();

    let plan = world.run();

    let blocks = world.blocks();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert_eq!(blocks[0].recupero_task.as_deref(), Some("report"));
    let (start, end) = World::span(&blocks[0]);
    assert_eq!(end.duration_since(start).as_mins(), 60);
    assert_eq!(plan.writes.unwrap().created, 1);
}

#[test]
fn a_block_moves_when_an_appointment_takes_its_time() {
    let mut world = World::new();
    world.run();
    let (start, end) = World::span(&world.blocks()[0]);
    let stamp = |t: Timestamp| t.strftime("%Y%m%dT%H%M%SZ").to_string();
    world.stub.put(
        "/cal/",
        "meeting.ics",
        &format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:meeting\r\n\
             DTSTART:{}\r\nDTEND:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            stamp(start),
            stamp(end)
        ),
    );

    let plan = world.run();

    let blocks = world.blocks();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    let (new_start, new_end) = World::span(&blocks[0]);
    assert!(new_end <= start || new_start >= end, "{blocks:?}");
    assert_eq!(plan.writes.unwrap().updated, 1);
}

#[test]
fn the_block_of_a_completed_to_do_is_deleted() {
    let mut world = World::new();
    world.run();
    world.stub.put("/todos/", "report.ics", &todo("COMPLETED"));

    let plan = world.run();

    assert_eq!(world.blocks().len(), 0);
    assert_eq!(plan.writes.unwrap().deleted, 1);
}

#[test]
fn a_to_do_still_open_when_its_day_is_over_is_booked_again() {
    let mut world = World::new();
    world.run();
    let first = World::span(&world.blocks()[0]);

    // The block has ended, the day has not.
    world.run_at(monday(23));
    assert_eq!(world.blocks().len(), 1);

    // Just after midnight, and again later: one new block, which stays.
    let midnight = monday(0) + SignedDuration::from_hours(24);
    for minutes in [0, 15] {
        world.run_at(midnight + SignedDuration::from_mins(minutes));
        let mut spans: Vec<_> = world.blocks().iter().map(World::span).collect();
        spans.sort();
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert_eq!(spans[0], first, "the past block stays");
        assert!(spans[1].0 >= midnight, "{spans:?}");
        assert_eq!(spans[1].1.duration_since(spans[1].0).as_mins(), 60);
    }

    // Done: nothing is left to book.
    world.stub.put("/todos/", "report.ics", &todo("COMPLETED"));
    world.run_at(midnight + SignedDuration::from_mins(30));
    let spans: Vec<_> = world.blocks().iter().map(World::span).collect();
    assert_eq!(spans, [first]);
}

#[test]
fn without_the_setting_an_open_to_do_is_not_booked_again() {
    let mut world = World::new();
    world.instance.planning.rebook_unfinished = false;
    world.run();

    world.run_at(monday(0) + SignedDuration::from_hours(30));

    assert_eq!(world.blocks().len(), 1);
}
