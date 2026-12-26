//! Stopping the server: `docker stop` sends SIGTERM to the process.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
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
fn sigterm_stops_the_server_within_two_seconds_with_connections_open() {
    // Arrange: a running server with an idle kept-alive connection and one
    // that has sent nothing yet, as a browser leaves them open.
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    fs::create_dir(path("site")).unwrap();
    fs::write(path("site/index.html"), "<!doctype html>").unwrap();
    fs::write(path("api-key"), "k".repeat(64)).unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_recupero-web"))
        .args(["serve", "--addr", "127.0.0.1:0", "--auth", "none"])
        .arg("--site-dir")
        .arg(path("site"))
        .arg("--config-dir")
        .arg(path("config"))
        .arg("--state-dir")
        .arg(path("state"))
        .arg("--api-key-file")
        .arg(path("api-key"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = server.id();
    // Kept until the end: the server still writes to it while stopping.
    let mut log = BufReader::new(server.stderr.take().unwrap()).lines();
    let addr = log
        .by_ref()
        .find_map(|line| {
            line.unwrap()
                .split_once("listening on http://")
                .map(|(_, addr)| addr.to_owned())
        })
        .expect("the server reports its address");
    let _silent = TcpStream::connect(&addr).unwrap();
    let mut kept_alive = TcpStream::connect(&addr).unwrap();
    // The port of `--addr` is 0, so no `Host` is allowed; the health check
    // answers any.
    write!(
        kept_alive,
        "GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n"
    )
    .unwrap();
    let mut answer = [0; 15];
    kept_alive.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK");

    // Act
    kill("TERM", pid);
    let (done, exited) = mpsc::channel();
    thread::spawn(move || done.send(server.wait()));
    let status = exited.recv_timeout(Duration::from_secs(2));

    // Assert
    if status.is_err() {
        kill("KILL", pid);
    }
    let status = status.expect("stopped within two seconds").unwrap();
    assert!(status.success(), "{status}");
    assert!(log.any(|line| line.unwrap() == "recupero-web stopping"));
}
