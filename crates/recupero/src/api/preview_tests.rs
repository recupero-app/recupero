//! The life of a preview calendar, against [`Stub`]: made, filled, expired
//! and deleted.

use super::*;
use crate::caldav_stub::Stub;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn call(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: worker\r\nAuthorization: Bearer {KEY}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    (response[9..12].parse().unwrap(), body.to_owned())
}

struct World {
    stub: Stub,
    _dir: tempfile::TempDir,
    shared: Arc<Shared>,
    addr: SocketAddr,
    /// The calendar the preview made, and its id.
    id: String,
    path: String,
}

impl World {
    /// A preview of one to-do of an hour, with its calendar.
    fn previewed() -> Self {
        let stub = Stub::start(&[("/todos/", "VTODO"), ("/calendars/u/main/", "VEVENT")]);
        stub.put(
            "/todos/",
            "report.ics",
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:report\r\n\
             SUMMARY:Report\r\nX-ESTIMATED-DURATION:PT1H\r\n\
             END:VTODO\r\nEND:VCALENDAR\r\n",
        );
        let instance = serde_json::json!({
            "schema_version": 3, "timezone": "UTC",
            "accounts": [{"id": "home", "type": "caldav", "url": stub.url(),
                          "username": "u", "password": {"secret_file": "pw"}}],
            "task_sources": [{"id": "todos", "account": "home", "collection": "/todos/"}],
            "calendars": [{"id": "main", "account": "home",
                           "collection": "/calendars/u/main/", "role": "target"}]
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), "x\n").unwrap();
        std::fs::write(dir.path().join(INSTANCE_FILE_NAME), instance.to_string()).unwrap();
        let shared = Shared::new(
            dir.path().to_owned(),
            dir.path().to_owned(),
            dir.path().to_owned(),
        );
        let addr = serve("127.0.0.1:0".parse().unwrap(), &shared, KEY.to_owned()).unwrap();
        let request = serde_json::json!({"instance": instance, "calendar": true});
        let (status, answer) = call(addr, "POST", "/v1/preview", &request.to_string());
        assert_eq!(status, 200, "{answer}");
        let view: PlanView = serde_json::from_str(&answer).unwrap();
        let calendar = view.preview_calendar.unwrap();
        assert_eq!(calendar.error, None);
        Self {
            stub,
            _dir: dir,
            shared,
            addr,
            id: calendar.id,
            path: calendar.path.unwrap(),
        }
    }

    fn exists(&self) -> bool {
        self.stub.collections().contains(&self.path)
    }
}

#[test]
fn a_preview_calendar_holds_the_planned_blocks_only() {
    let world = World::previewed();

    assert_eq!(world.stub.objects(&world.path).len(), 1);
    assert_eq!(world.stub.objects("/calendars/u/main/").len(), 0);
}

#[test]
fn a_preview_calendar_stays_until_its_time_is_up() {
    let world = World::previewed();

    world.shared.expire_previews(false);

    assert!(world.exists());
}

#[test]
fn an_expired_preview_calendar_is_deleted() {
    let world = World::previewed();
    lock(&world.shared.previews)[0].expires = Instant::now();

    world.shared.expire_previews(false);

    assert!(!world.exists());
    assert_eq!(lock(&world.shared.previews).len(), 0);
}

#[test]
fn a_preview_calendar_is_deleted_on_request_once() {
    let world = World::previewed();
    let path = format!("/v1/preview/{}", world.id);

    let first = call(world.addr, "DELETE", &path, "");
    let second = call(world.addr, "DELETE", &path, "");

    assert!(first.0 < 300, "{}", first.1);
    assert_eq!(second.0, 404);
    assert!(!world.exists());
}
