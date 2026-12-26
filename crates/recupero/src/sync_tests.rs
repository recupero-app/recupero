//! The delta paths of the task synchronisation, against [`Stub`].

use std::time::Duration;

use recupero_config::{Instance, SyncStatus, parse};
use serde_json::json;

use crate::caldav_stub::Stub;
use crate::health::Heartbeat;
use crate::sync::Syncer;

struct World {
    stub: Stub,
    /// Holds the secret file for as long as the world lives.
    _dir: tempfile::TempDir,
    instance: Instance,
    syncer: Syncer,
}

fn todo(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
         UID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:{summary}\r\n\
         END:VTODO\r\nEND:VCALENDAR\r\n"
    )
}

impl World {
    /// A task list with the to-dos `a`, `b` and `c`, read once.
    fn read_once(sync_tokens: bool) -> Self {
        let stub = Stub::start(&[("/todos/", "VTODO")]);
        if sync_tokens {
            stub.enable_sync();
        }
        for uid in ["a", "b", "c"] {
            stub.put("/todos/", &format!("{uid}.ics"), &todo(uid, uid));
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), "x\n").unwrap();
        let instance = parse(
            json!({
                "schema_version": 1, "timezone": "UTC",
                "accounts": [{"id": "home", "type": "caldav", "url": stub.url(),
                              "username": "alex", "password": {"secret_file": "pw"}}],
                "task_sources": [{"id": "todos", "account": "home", "collection": "/todos/"}]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let mut world = Self {
            syncer: Syncer::new(dir.path()),
            stub,
            _dir: dir,
            instance,
        };
        let status = world.read();
        assert_eq!((status.error, status.task_count), (None, 3));
        world
    }

    fn read(&mut self) -> SyncStatus {
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        self.syncer.run(&self.instance, &heartbeat)
    }

    /// `UID` and summary of the known to-dos, sorted.
    fn known(&self) -> Vec<(String, String)> {
        let mut known: Vec<(String, String)> = self
            .syncer
            .tasks()
            .iter()
            .map(|(_, t)| (t.uid.clone(), t.summary.clone().unwrap_or_default()))
            .collect();
        known.sort();
        known
    }

    /// How often the server was sent a request whose body holds `text`.
    fn asked(&self, text: &str) -> usize {
        self.stub
            .seen()
            .iter()
            .filter(|s| s.body.contains(text))
            .count()
    }
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|&(uid, summary)| (uid.to_owned(), summary.to_owned()))
        .collect()
}

/// Changes `a`, deletes `b`, adds `d` and leaves `c` alone.
fn edit(world: &World) {
    world.stub.put("/todos/", "a.ics", &todo("a", "new"));
    world.stub.remove("/todos/", "b.ics");
    world.stub.put("/todos/", "d.ics", &todo("d", "d"));
}

#[test]
fn a_delta_by_sync_token_brings_changed_new_and_removed_to_dos() {
    let mut world = World::read_once(true);
    edit(&world);

    let status = world.read();

    assert_eq!(status.error, None);
    assert_eq!(
        world.known(),
        pairs(&[("a", "new"), ("c", "c"), ("d", "d")])
    );
    assert_eq!(world.asked("sync-collection"), 1);
}

#[test]
fn a_delta_by_etags_brings_changed_new_and_removed_to_dos() {
    let mut world = World::read_once(false);
    edit(&world);

    let status = world.read();

    assert_eq!(status.error, None);
    assert_eq!(
        world.known(),
        pairs(&[("a", "new"), ("c", "c"), ("d", "d")])
    );
    assert_eq!(world.asked("sync-collection"), 0);
}

#[test]
fn an_unchanged_list_is_not_fetched_again() {
    let mut world = World::read_once(true);
    let before = world.stub.seen().len();

    world.read();

    let requests = world.stub.seen().split_off(before);
    assert!(
        requests.iter().all(|r| r.method == "PROPFIND"),
        "{requests:?}"
    );
}

#[test]
fn a_to_do_that_no_longer_parses_is_counted_as_skipped() {
    let mut world = World::read_once(true);
    world.stub.put(
        "/todos/",
        "a.ics",
        "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
    );

    let status = world.read();

    assert_eq!(status.sources[0].skipped_count, 1);
    assert_eq!(world.known(), pairs(&[("b", "b"), ("c", "c")]));
}
