//! Stopping the worker: `docker stop` sends SIGTERM to the process and
//! kills it ten seconds later.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

fn kill(signal: &str, pid: u32) {
    let status = Command::new("sh")
        .args(["-c", &format!("kill -{signal} {pid}")])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn sigterm_stops_the_worker_while_the_server_does_not_answer() {
    // Arrange: a CalDAV server that takes connections and says nothing.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let (asked, request) = mpsc::channel();
    thread::spawn(move || {
        let mut open = Vec::new();
        for stream in server.incoming() {
            open.push(stream);
            let _ = asked.send(());
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    for name in ["config", "data", "status", "secrets"] {
        fs::create_dir(path(name)).unwrap();
    }
    fs::write(path("secrets/pw"), "x\n").unwrap();
    let config = format!(
        r#"{{"schema_version": 1, "timezone": "UTC",
            "accounts": [{{"id": "home", "type": "caldav", "url": "{url}",
                           "username": "alex", "password": {{"secret_file": "pw"}}}}],
            "task_sources": [{{"id": "tasks", "account": "home"}}],
            "calendars": [{{"id": "main", "account": "home", "collection": "/c/main/",
                            "role": "target"}}]}}"#
    );
    fs::write(path("config/instance.json"), config).unwrap();
    let mut worker = Command::new(env!("CARGO_BIN_EXE_recupero"))
        .args([
            "worker",
            "--health-addr",
            "127.0.0.1:0",
            "--api-addr",
            "off",
        ])
        .arg("--config-dir")
        .arg(path("config"))
        .arg("--data-dir")
        .arg(path("data"))
        .arg("--status-dir")
        .arg(path("status"))
        .arg("--secrets-dir")
        .arg(path("secrets"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = worker.id();
    let log = BufReader::new(worker.stderr.take().unwrap()).lines();
    let log = thread::spawn(move || log.map_while(Result::ok).collect::<Vec<_>>());
    request
        .recv_timeout(Duration::from_secs(20))
        .expect("the worker asks the server");

    // Act
    kill("TERM", pid);
    let (done, exited) = mpsc::channel();
    thread::spawn(move || done.send(worker.wait()));
    let status = exited.recv_timeout(Duration::from_secs(10));

    // Assert
    if status.is_err() {
        kill("KILL", pid);
    }
    let status = status.expect("stopped within ten seconds").unwrap();
    assert!(status.success());
    let log = log.join().unwrap();
    assert!(
        log.iter()
            .any(|l| l.starts_with("recupero worker stopping"))
    );
}
