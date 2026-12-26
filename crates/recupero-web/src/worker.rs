//! Calls to the worker's internal API (see [`recupero_config::api`]), each
//! with the worker's key (see [`recupero_config::api_key`]).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use recupero_config::api_key::{bearer, read_key};
use recupero_config::shown_version;
use serde::{Deserialize, Serialize};
use ureq::http::Response;
use ureq::{Agent, Body};

/// Largest answer taken from the worker.
const MAX_ANSWER: u64 = 16 * 1024 * 1024;

/// How long the worker may take to answer a read: it answers from memory.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a change or a connection test may take: the worker talks to the
/// `CalDAV` server.
const CHANGE_TIMEOUT: Duration = Duration::from_mins(1);

/// How long a preview may take: it reads every calendar and plans.
const PREVIEW_TIMEOUT: Duration = Duration::from_mins(3);

fn timeout_for(method: &str, path: &str) -> Duration {
    match (method, path) {
        ("GET", _) => READ_TIMEOUT,
        ("POST", "/preview") => PREVIEW_TIMEOUT,
        _ => CHANGE_TIMEOUT,
    }
}

pub struct Worker {
    base: String,
    agent: Agent,
    /// [`READ_TIMEOUT`]; shorter in tests.
    read_timeout: Duration,
    key_file: PathBuf,
    /// The key as last read; read again when the worker refuses it.
    key: Mutex<Option<String>>,
}

/// An answer: status code and JSON body.
pub type Answer = (u16, Vec<u8>);

impl Worker {
    /// `base` is the worker's API address, `http://host:port`; `key_file`
    /// the file the worker keeps its key in. It is read at the first call,
    /// so the worker may make it after the UI has started.
    pub fn new(base: &str, key_file: &Path) -> Result<Self, String> {
        if !base.starts_with("http://") {
            return Err("the worker URL must start with http://".to_owned());
        }
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(5)))
            .build()
            .new_agent();
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            agent,
            read_timeout: READ_TIMEOUT,
            key_file: key_file.to_owned(),
            key: Mutex::new(None),
        })
    }

    /// The key: as last read, or read from its file now if `fresh` or if
    /// none was read yet. The error names the file, never the key.
    fn key(&self, fresh: bool) -> Result<String, String> {
        let mut key = self.key.lock().unwrap_or_else(PoisonError::into_inner);
        if let (false, Some(key)) = (fresh, key.as_ref()) {
            return Ok(key.clone());
        }
        let read = read_key(&self.key_file).map_err(|e| {
            format!(
                "cannot read the worker's API key {}: {e}",
                self.key_file.display()
            )
        })?;
        *key = Some(read.clone());
        Ok(read)
    }

    /// Sends a request with `send`, which gets the `Authorization` value.
    /// If the worker refuses the key, the key file is read once more: the
    /// worker makes a new key when its file was deleted and it restarted.
    /// A refusal is an error here, never a 401 passed on: to the browser,
    /// 401 means that its own session has ended.
    fn authorized(
        &self,
        send: impl Fn(&str) -> Result<Response<Body>, ureq::Error>,
    ) -> Result<Response<Body>, String> {
        let unreachable = |e: ureq::Error| format!("the worker is not reachable: {e}");
        let key = self.key(false)?;
        let response = send(&bearer(&key)).map_err(unreachable)?;
        if response.status() != 401 {
            return Ok(response);
        }
        let fresh = self.key(true)?;
        if fresh != key {
            let response = send(&bearer(&fresh)).map_err(unreachable)?;
            if response.status() != 401 {
                return Ok(response);
            }
        }
        Err(format!(
            "the worker refused the API key in {}: the UI and the worker must share that file",
            self.key_file.display()
        ))
    }

    /// Sends one request to `/v1<path>`; blocks.
    pub fn call(&self, method: &str, path: &str, body: Option<&[u8]>) -> Result<Answer, String> {
        self.call_if_match(method, path, body, None)
            .map(|reply| (reply.status, reply.body))
    }

    /// Like [`Worker::call`], with `If-Match` sent along if given, and
    /// with the `ETag` of the answer, if it has one. `PUT` too.
    pub fn call_if_match(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        if_match: Option<&str>,
    ) -> Result<Reply, String> {
        let url = format!("{}{}{path}", self.base, recupero_config::api::API_PREFIX);
        if !matches!(method, "GET" | "DELETE" | "POST" | "PUT") {
            return Err(format!("unsupported method {method}"));
        }
        let timeout = match timeout_for(method, path) {
            READ_TIMEOUT => self.read_timeout,
            other => other,
        };
        let content = body.unwrap_or_default();
        let mut response = self.authorized(|authorization| match method {
            "GET" => self
                .agent
                .get(&url)
                .header("Authorization", authorization)
                .config()
                .timeout_global(Some(timeout))
                .build()
                .call(),
            "DELETE" => self
                .agent
                .delete(&url)
                .header("Authorization", authorization)
                .config()
                .timeout_global(Some(timeout))
                .build()
                .call(),
            _ => {
                let mut request = if method == "PUT" {
                    self.agent.put(&url)
                } else {
                    self.agent.post(&url)
                };
                request = request
                    .header("Authorization", authorization)
                    .header("Content-Type", "application/json");
                if let (true, Some(if_match)) = (method == "PUT", if_match) {
                    request = request.header("If-Match", if_match);
                }
                request
                    .config()
                    .timeout_global(Some(timeout))
                    .build()
                    .send(content)
            }
        })?;
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_vec()
            .map_err(|e| format!("cannot read the worker's answer: {e}"))?;
        Ok(Reply { status, body, etag })
    }
}

/// An answer with its `ETag`, if it has one.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    pub etag: Option<String>,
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
            .authorized(|authorization| {
                self.agent
                    .get(&url)
                    .header("Authorization", authorization)
                    .config()
                    .timeout_global(Some(VERSION_TIMEOUT))
                    .build()
                    .call()
            })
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
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const NEW_KEY: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    /// A worker that takes the key in `accepted` and answers every request
    /// that carries it with `status` and `body`, others with 401. Keeps the
    /// `Authorization` value of every request in `seen`.
    struct FakeWorker {
        accepted: Arc<Mutex<String>>,
        seen: Arc<Mutex<Vec<String>>>,
        /// Request line, `If-Match` (empty if none) and body of every request.
        requests: Arc<Mutex<Vec<(String, String, String)>>>,
        url: String,
    }

    fn fake_worker(status: u16, body: &'static str) -> FakeWorker {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(Mutex::new(KEY.to_owned()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (key, log, all) = (
            Arc::clone(&accepted),
            Arc::clone(&seen),
            Arc::clone(&requests),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let (mut authorization, mut if_match, mut length) =
                    (String::new(), String::new(), 0);
                let mut reader = BufReader::new(&stream);
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let Some((name, value)) = line.trim_end().split_once(':') else {
                        break;
                    };
                    if name.eq_ignore_ascii_case("authorization") {
                        value.trim().clone_into(&mut authorization);
                    }
                    if name.eq_ignore_ascii_case("if-match") {
                        value.trim().clone_into(&mut if_match);
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut content = vec![0; length];
                reader.read_exact(&mut content).unwrap();
                all.lock().unwrap().push((
                    request_line.trim_end().to_owned(),
                    if_match,
                    String::from_utf8(content).unwrap(),
                ));
                let ok = authorization == bearer(&key.lock().unwrap());
                log.lock().unwrap().push(authorization);
                let (status, body) = if ok {
                    (status, body)
                } else {
                    (401, r#"{"error":"missing or wrong API key"}"#)
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nETag: \"w1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        FakeWorker {
            accepted,
            seen,
            requests,
            url: format!("http://{addr}"),
        }
    }

    /// A client of `worker` with `key` in its key file.
    fn client(worker: &FakeWorker, key: &str) -> (tempfile::TempDir, PathBuf, Worker) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key");
        std::fs::write(&file, format!("{key}\n")).unwrap();
        let client = Worker::new(&worker.url, &file).unwrap();
        (dir, file, client)
    }

    fn worker_answering(status: u16, body: &'static str) -> (tempfile::TempDir, Worker) {
        let worker = fake_worker(status, body);
        let (dir, _, client) = client(&worker, KEY);
        (dir, client)
    }

    #[test]
    fn sends_the_key_with_every_call() {
        // Arrange
        let worker = fake_worker(200, r#"{"categories":[]}"#);
        let (_dir, _, client) = client(&worker, KEY);

        // Act
        let get = client.call("GET", "/categories", None).unwrap();
        let post = client.call("POST", "/preview", Some(b"{}")).unwrap();

        // Assert
        assert_eq!(get, (200, br#"{"categories":[]}"#.to_vec()));
        assert_eq!(post.0, 200);
        assert_eq!(*worker.seen.lock().unwrap(), vec![bearer(KEY), bearer(KEY)]);
    }

    #[test]
    fn only_the_preview_waits_long() {
        assert_eq!(timeout_for("GET", "/status"), READ_TIMEOUT);
        assert_eq!(timeout_for("GET", "/plan"), READ_TIMEOUT);
        assert_eq!(timeout_for("GET", "/tasks"), READ_TIMEOUT);
        assert_eq!(timeout_for("POST", "/preview"), PREVIEW_TIMEOUT);
        assert_eq!(timeout_for("DELETE", "/preview/x"), CHANGE_TIMEOUT);
        assert!(READ_TIMEOUT <= Duration::from_secs(10));
    }

    #[test]
    fn a_silent_worker_fails_a_read_within_the_read_timeout() {
        // Arrange: the connection is taken and never answered.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key");
        std::fs::write(&file, KEY).unwrap();
        let mut client = Worker::new(&url, &file).unwrap();
        client.read_timeout = Duration::from_millis(200);
        let begin = std::time::Instant::now();

        // Act
        let error = client.call("GET", "/status", None).unwrap_err();

        // Assert
        assert!(error.contains("not reachable"), "{error}");
        assert!(
            begin.elapsed() < Duration::from_secs(5),
            "{:?}",
            begin.elapsed()
        );
        drop(listener);
    }

    #[test]
    fn a_put_carries_if_match_and_its_answer_the_etag() {
        // Arrange
        let worker = fake_worker(200, r#"{"uid":"t@1"}"#);
        let (_dir, _, client) = client(&worker, KEY);

        // Act
        let reply = client
            .call_if_match(
                "PUT",
                "/tasks/t%401/controls",
                Some(br#"{"split":true}"#),
                Some("\"v1\""),
            )
            .unwrap();

        // Assert
        assert_eq!(
            reply,
            Reply {
                status: 200,
                body: br#"{"uid":"t@1"}"#.to_vec(),
                etag: Some("\"w1\"".to_owned()),
            }
        );
        assert_eq!(
            *worker.requests.lock().unwrap(),
            vec![(
                "PUT /v1/tasks/t%401/controls HTTP/1.1".to_owned(),
                "\"v1\"".to_owned(),
                r#"{"split":true}"#.to_owned(),
            )]
        );
    }

    #[test]
    fn reads_a_new_key_once_the_worker_refuses_the_old() {
        // Arrange
        let worker = fake_worker(200, "{}");
        let (_dir, file, client) = client(&worker, KEY);
        assert_eq!(client.call("GET", "/status", None).unwrap().0, 200);
        // The worker's key file was deleted and the worker restarted.
        std::fs::write(&file, NEW_KEY).unwrap();
        *worker.accepted.lock().unwrap() = NEW_KEY.to_owned();

        // Act
        let answer = client.call("GET", "/status", None).unwrap();
        let next = client.call("GET", "/status", None).unwrap();

        // Assert
        assert_eq!((answer.0, next.0), (200, 200));
        assert_eq!(
            *worker.seen.lock().unwrap(),
            vec![bearer(KEY), bearer(KEY), bearer(NEW_KEY), bearer(NEW_KEY)]
        );
    }

    #[test]
    fn a_refused_key_is_an_error_not_a_401() {
        // Arrange
        let worker = fake_worker(200, "{}");
        *worker.accepted.lock().unwrap() = NEW_KEY.to_owned();
        let (_dir, _, client) = client(&worker, KEY);

        // Act
        let error = client.call("GET", "/status", None).unwrap_err();

        // Assert
        assert!(error.contains("refused the API key"), "{error}");
        assert!(!error.contains(KEY), "{error}");
        // The file holds the same key: it is not sent twice.
        assert_eq!(*worker.seen.lock().unwrap(), vec![bearer(KEY)]);
        assert_eq!(client.version(), None);
    }

    #[test]
    fn without_a_key_file_nothing_is_sent_until_it_is_there() {
        // Arrange
        let worker = fake_worker(200, "{}");
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key");
        let client = Worker::new(&worker.url, &file).unwrap();

        // Act
        let error = client.call("GET", "/status", None).unwrap_err();
        std::fs::write(&file, KEY).unwrap();
        let answer = client.call("GET", "/status", None).unwrap();

        // Assert
        assert!(
            error.contains("cannot read the worker's API key"),
            "{error}"
        );
        assert_eq!(answer.0, 200);
        assert_eq!(*worker.seen.lock().unwrap(), vec![bearer(KEY)]);
    }

    #[test]
    fn takes_the_version_from_the_workers_status() {
        // Arrange
        let (_dir, worker) = worker_answering(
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
            assert_eq!(worker_answering(status, body).1.version(), None, "{body}");
        }
        // Nothing listens there.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key");
        std::fs::write(&file, KEY).unwrap();
        assert_eq!(
            Worker::new("http://127.0.0.1:9", &file).unwrap().version(),
            None
        );
    }
}
