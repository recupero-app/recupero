//! Calls to the worker's internal API (see [`recupero_config::api`]).

use std::time::Duration;

use recupero_config::shown_version;
use serde::{Deserialize, Serialize};
use ureq::Agent;

/// Largest answer taken from the worker.
const MAX_ANSWER: u64 = 16 * 1024 * 1024;

pub struct Worker {
    base: String,
    agent: Agent,
}

/// An answer: status code and JSON body.
pub type Answer = (u16, Vec<u8>);

impl Worker {
    /// `base` is the worker's API address, `http://host:port`.
    pub fn new(base: &str) -> Result<Self, String> {
        if !base.starts_with("http://") {
            return Err("the worker URL must start with http://".to_owned());
        }
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(5)))
            // A preview reads every calendar and plans.
            .timeout_global(Some(Duration::from_mins(3)))
            .build()
            .new_agent();
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            agent,
        })
    }

    /// Sends one request to `/v1<path>`; blocks.
    pub fn call(&self, method: &str, path: &str, body: Option<&[u8]>) -> Result<Answer, String> {
        let url = format!("{}{}{path}", self.base, recupero_config::api::API_PREFIX);
        let result = match (method, body) {
            ("GET", _) => self.agent.get(&url).call(),
            ("DELETE", _) => self.agent.delete(&url).call(),
            ("POST", body) => self
                .agent
                .post(&url)
                .header("Content-Type", "application/json")
                .send(body.unwrap_or_default()),
            _ => return Err(format!("unsupported method {method}")),
        };
        let mut response = result.map_err(|e| format!("the worker is not reachable: {e}"))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_vec()
            .map_err(|e| format!("cannot read the worker's answer: {e}"))?;
        Ok((status, body))
    }
}

/// The part of the worker's status the UI shows below its menu: its
/// version, and when the worker last confirmed its status. Everything else
/// is left unread.
#[derive(Deserialize)]
struct StatusVersion {
    updated_at: String,
    worker: WorkerVersion,
}

#[derive(Deserialize)]
struct WorkerVersion {
    version: String,
}

/// The worker's version, asked for live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerVersionInfo {
    pub version: String,
    /// When the worker last confirmed its status (RFC 3339, UTC), so that
    /// a stale answer can be told apart.
    pub reported_at: String,
}

impl Worker {
    /// The worker's version from its live status, if it answers within
    /// [`VERSION_TIMEOUT`] with one that can be shown and a valid time.
    pub fn version(&self) -> Option<WorkerVersionInfo> {
        let url = format!("{}{}/status", self.base, recupero_config::api::API_PREFIX);
        let mut response = self
            .agent
            .get(&url)
            .config()
            .timeout_global(Some(VERSION_TIMEOUT))
            .build()
            .call()
            .ok()?;
        if response.status() != 200 {
            return None;
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_vec()
            .ok()?;
        let status: StatusVersion = serde_json::from_slice(&body).ok()?;
        let reported_at: jiff::Timestamp = status.updated_at.parse().ok()?;
        Some(WorkerVersionInfo {
            version: shown_version(&status.worker.version)?.to_owned(),
            reported_at: reported_at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
        })
    }
}

/// How long the worker may take to give its version.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A worker that answers one request with `status` and `body`.
    fn worker_answering(status: u16, body: &'static str) -> Worker {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        Worker::new(&format!("http://{addr}")).unwrap()
    }

    #[test]
    fn takes_the_version_from_the_workers_status() {
        // Arrange
        let worker = worker_answering(
            200,
            r#"{"schema_version":2,"updated_at":"2026-12-11T10:05:00.123Z","worker":{"version":"edge (fd52d75)","started_at":"2026-12-11T10:00:00Z"}}"#,
        );

        // Act
        let version = worker.version();

        // Assert
        assert_eq!(
            version,
            Some(WorkerVersionInfo {
                version: "edge (fd52d75)".to_owned(),
                reported_at: "2026-12-11T10:05:00Z".to_owned(),
            })
        );
    }

    #[test]
    fn a_missing_or_odd_version_is_unknown() {
        for (status, body) in [
            (503, r#"{"error":"the worker has not reported yet"}"#),
            (
                200,
                r#"{"updated_at":"2026-12-11T10:05:00Z","worker":{"version":""}}"#,
            ),
            (
                200,
                r#"{"updated_at":"yesterday","worker":{"version":"0.1.0"}}"#,
            ),
            (200, r#"{"worker":{"version":"0.1.0"}}"#),
            (200, r#"{"worker":{"version":"0.1.0\n<script>"}}"#),
            (200, r#"{"version":"0.1.0"}"#),
            (200, r#"{"status":"ok"}"#),
            (200, "not json"),
        ] {
            assert_eq!(worker_answering(status, body).version(), None, "{body}");
        }
        // Nothing listens there.
        assert_eq!(Worker::new("http://127.0.0.1:9").unwrap().version(), None);
    }
}
