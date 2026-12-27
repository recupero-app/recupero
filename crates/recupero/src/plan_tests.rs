//! Planning and writing blocks, against [`Stub`]: blocks are made, moved
//! and deleted.

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::date;
use jiff::tz::TimeZone;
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
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        self.syncer.run(&self.instance, &heartbeat);
        self.scheduler.poll(&self.instance, monday(6), &heartbeat);
        let (plan, _) = self.scheduler.plan(
            &self.instance,
            &self.syncer.tasks(),
            &self.syncer.unread(),
            monday(6),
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
