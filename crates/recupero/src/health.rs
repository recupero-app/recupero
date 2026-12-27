//! The worker's only network endpoint: `GET /healthz`.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Proof of life of the worker loop. The loop beats on every pass; the
/// endpoint reports healthy as long as the last beat is recent. It also
/// tells the loop, wherever it is, that the worker is to stop.
#[derive(Clone)]
pub struct Heartbeat {
    /// When the worker started. Ages are measured from here with the
    /// monotonic clock, so that setting the system time changes nothing.
    started: Instant,
    /// The last beat, in milliseconds after `started`.
    last: Arc<AtomicU64>,
    max_age: Duration,
    stopping: Arc<AtomicBool>,
}

impl Heartbeat {
    pub fn new(max_age: Duration) -> Self {
        Self {
            started: Instant::now(),
            last: Arc::new(AtomicU64::new(0)),
            max_age,
            stopping: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn beat(&self) {
        self.last.store(self.now(), Ordering::Relaxed);
    }

    /// Asks the loop to stop at the next point where nothing is half done.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Relaxed)
    }

    pub fn is_alive(&self) -> bool {
        let last = Duration::from_millis(self.last.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(last) <= self.max_age
    }

    fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Binds the endpoint and serves it on a background thread. Returns the
/// bound address.
pub fn serve(addr: SocketAddr, heartbeat: Heartbeat) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr)?;
    let bound = listener.local_addr()?;
    thread::Builder::new()
        .name("health".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                // A failed health request only concerns its client.
                let _ = respond(stream, &heartbeat);
            }
        })?;
    Ok(bound)
}

fn respond(mut stream: TcpStream, heartbeat: &Heartbeat) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut buffer = [0; 512];
    let mut len = 0;
    // The request line is all that matters; read until its end.
    while len < buffer.len() && !buffer[..len].contains(&b'\n') {
        match stream.read(&mut buffer[len..])? {
            0 => break,
            n => len += n,
        }
    }
    let (status, body) = if !buffer[..len].starts_with(b"GET /healthz ") {
        ("404 Not Found", "not found\n")
    } else if heartbeat.is_alive() {
        ("200 OK", "ok\n")
    } else {
        ("503 Service Unavailable", "worker loop is stalled\n")
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Asks the worker listening on `addr` whether it is healthy.
pub fn check(mut addr: SocketAddr) -> io::Result<()> {
    // The worker may listen on all interfaces; reach it via loopback.
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => addr.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => addr.set_ip(Ipv6Addr::LOCALHOST.into()),
        _ => {}
    }
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    stream.take(1024).read_to_string(&mut response)?;
    let status_line = response.lines().next().unwrap_or_default();
    if status_line.starts_with("HTTP/1.1 200 ") {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "unexpected response: {status_line}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(addr: SocketAddr, line: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(stream, "{line}\r\n\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn reports_healthy_while_the_loop_beats() {
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        let addr = serve("127.0.0.1:0".parse().unwrap(), heartbeat).unwrap();
        check(addr).unwrap();
        assert!(request(addr, "GET /healthz HTTP/1.1").starts_with("HTTP/1.1 200 "));
        assert!(request(addr, "GET /status HTTP/1.1").starts_with("HTTP/1.1 404 "));
        assert!(request(addr, "POST /healthz HTTP/1.1").starts_with("HTTP/1.1 404 "));
    }

    #[test]
    fn reports_unhealthy_when_the_loop_stalls() {
        let heartbeat = Heartbeat::new(Duration::from_millis(50));
        let addr = serve("127.0.0.1:0".parse().unwrap(), heartbeat.clone()).unwrap();
        thread::sleep(Duration::from_millis(60));
        assert!(check(addr).is_err());
        assert!(request(addr, "GET /healthz HTTP/1.1").starts_with("HTTP/1.1 503 "));
        heartbeat.beat();
        assert!(heartbeat.is_alive());
    }
}
