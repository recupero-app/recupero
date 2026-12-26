//! A whole turn of the worker, run as in production against [`Stub`]: it
//! plans at the start, and a to-do changed through the API makes it plan
//! again.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::caldav_stub::{Objects, Stub};
use crate::worker::{Options, run};

/// Longer than a loaded runner needs; a working worker is done far sooner.
const PATIENCE: Duration = Duration::from_secs(60);

fn free_port() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

fn request(addr: SocketAddr, head: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    write!(
        stream,
        "{head}\r\nHost: worker\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    (response[9..12].parse().unwrap(), body.to_owned())
}

#[test]
fn an_edit_through_the_api_is_planned_at_once() {
    // Arrange: a worker whose next poll is a day away.
    let stub = Stub::start(&[("/todos/", "VTODO"), ("/cal/", "VEVENT")]);
    stub.put(
        "/todos/",
        "report.ics",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:report\r\n\
         SUMMARY:Report\r\nX-ESTIMATED-DURATION:PT1H\r\n\
         END:VTODO\r\nEND:VCALENDAR\r\n",
    );
    let dir = tempfile::tempdir().unwrap();
    let instance = json!({
        "schema_version": 1, "timezone": "UTC",
        "accounts": [{"id": "home", "type": "caldav", "url": stub.url(),
                      "username": "alex", "password": {"secret_file": "pw"}}],
        "task_sources": [{"id": "todos", "account": "home", "collection": "/todos/"}],
        "calendars": [{"id": "main", "account": "home",
                       "collection": "/cal/", "role": "target"}],
        "sync": {"interval_seconds": 86400, "quiet_interval_seconds": 86400,
                 "debounce_seconds": 0}
    });
    std::fs::write(dir.path().join("instance.json"), instance.to_string()).unwrap();
    std::fs::write(dir.path().join("pw"), "x\n").unwrap();
    let api = free_port();
    let options = Options {
        config_dir: dir.path().to_owned(),
        data_dir: dir.path().to_owned(),
        status_dir: dir.path().to_owned(),
        secrets_dir: dir.path().to_owned(),
        poll_interval: Duration::from_secs(1),
        health_addr: "127.0.0.1:0".parse().unwrap(),
        api_addr: Some(api),
        api_key_file: dir.path().join("api-key"),
    };
    // The worker runs until the test process ends.
    thread::spawn(move || run(&options));
    assert!(
        stub.wait_for("/cal/", PATIENCE, |blocks| blocks.len() == 1),
        "no block at the start"
    );
    let key = std::fs::read_to_string(dir.path().join("api-key")).unwrap();
    let auth = format!("Authorization: Bearer {}", key.trim());
    let etag = format!("\"{}\"", stub.objects("/todos/")["/todos/report.ics"].0);

    // Act
    let (status, answer) = request(
        api,
        &format!("PUT /v1/tasks/report/controls HTTP/1.1\r\n{auth}\r\nIf-Match: {etag}"),
        r#"{"exclude": true}"#,
    );

    // Assert
    assert_eq!(status, 200, "{answer}");
    assert!(
        stub.wait_for("/cal/", PATIENCE, Objects::is_empty),
        "the block of the excluded to-do stayed"
    );
}
