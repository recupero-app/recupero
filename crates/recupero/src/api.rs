//! The worker's internal HTTP API for the configuration UI (see
//! [`recupero_config::api`] for the documents). It has no authentication:
//! it listens on loopback by default and is never published, only reached
//! by the UI next to the worker. Task titles leave the worker only here,
//! from memory; they are never written to disk or logged.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use recupero_caldav::{Agent, BlockEvent, Client, Condition, Error, agent, block_ics};
use recupero_config::api::{
    API_PREFIX, ApiError, CaldavResult, CaldavTest, CollectionInfo, PREVIEW_CALENDAR_MINUTES,
    PlanView, PreviewCalendar, PreviewRequest,
};
use recupero_config::{Account, Instance, Status, SyncStatus, parse};

use crate::health::Heartbeat;
use crate::http::{self, Request, Response};
use crate::schedule::Scheduler;
use crate::sync::Syncer;

/// What the API serves and keeps: the worker's latest status and plan, and
/// the temporary calendars of previews.
pub struct Shared {
    secrets_dir: PathBuf,
    data_dir: PathBuf,
    agent: Agent,
    status: Mutex<Option<Status>>,
    view: Mutex<Option<PlanView>>,
    previews: Mutex<Vec<TempCalendar>>,
    /// One preview at a time: each reads all calendars.
    preview: Mutex<()>,
}

struct TempCalendar {
    id: String,
    account: Account,
    path: String,
    expires: Instant,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub fn new(secrets_dir: PathBuf, data_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            secrets_dir,
            data_dir,
            agent: agent(),
            status: Mutex::new(None),
            view: Mutex::new(None),
            previews: Mutex::new(Vec::new()),
            preview: Mutex::new(()),
        })
    }

    pub fn set_status(&self, status: Status) {
        *lock(&self.status) = Some(status);
    }

    /// Keeps the latest plan, with the error of the last read of the task
    /// sources first among its errors.
    pub fn set_view(&self, view: Option<&PlanView>, sync: Option<&SyncStatus>) {
        let mut view = view.cloned();
        if let (Some(view), Some(error)) = (view.as_mut(), sync.and_then(|s| s.error.clone())) {
            view.errors.insert(0, error);
        }
        *lock(&self.view) = view;
    }

    /// Deletes the temporary calendars whose time is up, or all of them.
    pub fn expire_previews(&self, all: bool) {
        let now = Instant::now();
        let expired: Vec<TempCalendar> = {
            let mut previews = lock(&self.previews);
            let (gone, kept) = previews
                .drain(..)
                .partition(|p: &TempCalendar| all || p.expires <= now);
            *previews = kept;
            gone
        };
        for preview in expired {
            self.delete_calendar(&preview);
        }
    }

    fn delete_calendar(&self, preview: &TempCalendar) {
        // The client's own error names the secret file: it stays out of the
        // log, which only says that the account cannot be used.
        let Ok(client) = client(&self.agent, &self.secrets_dir, &preview.account) else {
            eprintln!(
                "warning: cannot delete preview calendar {}: its account cannot be used",
                preview.id
            );
            return;
        };
        match client.delete_collection(&preview.path) {
            Ok(()) => eprintln!("preview calendar {} deleted", preview.id),
            Err(e) => eprintln!(
                "warning: cannot delete preview calendar {}: {}",
                preview.id,
                log_error(&e)
            ),
        }
    }

    /// Deletes the preview calendars on the accounts of `instance` that
    /// this worker does not know: those an earlier run left behind when it
    /// was killed or crashed. Runs while no preview does.
    pub fn sweep_previews(&self, instance: &Instance) {
        let _running = lock(&self.preview);
        let known: Vec<String> = lock(&self.previews).iter().map(|p| p.id.clone()).collect();
        let mut deleted = 0;
        for account in &instance.accounts {
            // The worker reports accounts it cannot reach elsewhere.
            let Ok(client) = client(&self.agent, &self.secrets_dir, account) else {
                continue;
            };
            let Ok(calendars) = client.calendars() else {
                continue;
            };
            for calendar in calendars {
                match preview_id(&calendar.href) {
                    Some(id) if !known.iter().any(|k| k == id) => {
                        match client.delete_collection(&calendar.href) {
                            Ok(()) => deleted += 1,
                            Err(e) => eprintln!(
                                "warning: cannot delete a preview calendar left behind: {}",
                                log_error(&e)
                            ),
                        }
                    }
                    _ => {}
                }
            }
        }
        if deleted > 0 {
            eprintln!("{deleted} preview calendar(s) left behind deleted");
        }
    }
}

/// The name of every preview calendar starts with this.
const PREVIEW_PREFIX: &str = "recupero-preview-";

/// The id of a preview calendar, from its path.
fn preview_id(path: &str) -> Option<&str> {
    let name = path.trim_end_matches('/').rsplit('/').next()?;
    name.strip_prefix(PREVIEW_PREFIX)
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// An error for the log: without the paths on the server.
fn log_error(error: &Error) -> String {
    match error {
        Error::Status { method, status, .. } => format!("{method}: HTTP {status}"),
        e => e.to_string(),
    }
}

/// Serves the API on `addr`; returns the bound address. A thread deletes
/// expired preview calendars.
pub fn serve(addr: SocketAddr, shared: &Arc<Shared>) -> io::Result<SocketAddr> {
    let server = Arc::clone(shared);
    let bound = http::serve(addr, "api", move |request| route(&server, &request))?;
    let cleaner = Arc::clone(shared);
    thread::Builder::new()
        .name("preview-cleanup".into())
        .spawn(move || {
            loop {
                thread::sleep(CLEANUP_INTERVAL);
                cleaner.expire_previews(false);
            }
        })?;
    Ok(bound)
}

/// How often expired preview calendars are looked for.
const CLEANUP_INTERVAL: Duration = Duration::from_secs(15);

fn error(status: u16, message: impl Into<String>) -> Response {
    Response::json(
        status,
        &ApiError {
            error: message.into(),
            path: None,
        },
    )
}

fn route(shared: &Shared, request: &Request) -> Response {
    let Some(path) = request.path.strip_prefix(API_PREFIX) else {
        return error(404, "not found");
    };
    match (request.method.as_str(), path) {
        ("GET", "/status") => match lock(&shared.status).as_ref() {
            Some(status) => Response::json(200, status),
            None => error(503, "the worker has not reported yet"),
        },
        ("GET", "/plan") => match lock(&shared.view).as_ref() {
            Some(view) => Response::json(200, view),
            None => error(404, "nothing planned yet"),
        },
        ("POST", "/caldav-test") => match serde_json::from_slice::<CaldavTest>(&request.body) {
            Ok(test) => Response::json(200, &caldav_test(shared, &test.account)),
            Err(e) => error(400, format!("invalid request: {e}")),
        },
        ("POST", "/preview") => match serde_json::from_slice::<PreviewRequest>(&request.body) {
            Ok(preview) => run_preview(shared, &preview),
            Err(e) => error(400, format!("invalid request: {e}")),
        },
        ("DELETE", p) if p.starts_with("/preview/") => {
            let id = &p["/preview/".len()..];
            let found = {
                let mut previews = lock(&shared.previews);
                previews
                    .iter()
                    .position(|t| t.id == id)
                    .map(|i| previews.remove(i))
            };
            match found {
                Some(preview) => {
                    shared.delete_calendar(&preview);
                    Response::empty(204)
                }
                None => error(404, "no such preview calendar"),
            }
        }
        (_, "/status" | "/plan" | "/caldav-test" | "/preview") => error(405, "method not allowed"),
        _ => error(404, "not found"),
    }
}

/// A client for `account`, with its password from the secrets directory.
fn client<'a>(
    agent: &'a Agent,
    secrets_dir: &std::path::Path,
    account: &Account,
) -> Result<Client<'a>, String> {
    let Account::Caldav {
        url,
        username,
        password,
        ..
    } = account;
    let secret = password
        .resolve(secrets_dir)
        .map_err(|e| format!("cannot read secret file \"{}\": {e}", password.secret_file))?;
    Client::new(agent, url, username, &secret).map_err(|e| e.to_string())
}

/// Checks the account as the configuration would (URL, user name, secret
/// file name), then connects and lists its calendars.
fn caldav_test(shared: &Shared, account: &Account) -> CaldavResult {
    let check = serde_json::json!({
        "schema_version": recupero_config::SCHEMA_VERSION,
        "timezone": "UTC",
        "accounts": [account],
    });
    if let Err(e) = parse(check.to_string().as_bytes()) {
        return failed(e.message);
    }
    let client = match client(&shared.agent, &shared.secrets_dir, account) {
        Ok(client) => client,
        Err(e) => return failed(e),
    };
    let home = match client.home() {
        Ok(home) => home,
        Err(e) => return failed(describe(&e)),
    };
    match client.calendars() {
        Ok(collections) => CaldavResult {
            ok: true,
            error: None,
            home: Some(home),
            collections: collections
                .into_iter()
                .map(|c| CollectionInfo {
                    path: c.href,
                    name: c.display_name,
                    tasks: c.supports_vtodo,
                    events: c.supports_vevent,
                })
                .collect(),
        },
        Err(e) => CaldavResult {
            home: Some(home),
            ..failed(describe(&e))
        },
    }
}

fn failed(message: String) -> CaldavResult {
    CaldavResult {
        ok: false,
        error: Some(message),
        ..CaldavResult::default()
    }
}

fn describe(error: &Error) -> String {
    match error {
        Error::Status { status: 401, .. } => {
            "the server refused the user name or password (HTTP 401)".to_owned()
        }
        e => e.to_string(),
    }
}

fn run_preview(shared: &Shared, request: &PreviewRequest) -> Response {
    // A preview that panicked leaves the lock poisoned, not taken.
    let _running = match shared.preview.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return error(409, "another preview is running"),
    };
    let instance = match parse(request.instance.to_string().as_bytes()) {
        Ok(instance) => instance,
        Err(e) => {
            return Response::json(
                422,
                &ApiError {
                    error: e.message,
                    path: e.path,
                },
            );
        }
    };
    let heartbeat = Heartbeat::new(Duration::from_hours(1));
    let mut syncer = Syncer::new(&shared.secrets_dir);
    let sync = syncer.run(&instance, &heartbeat);
    let mut scheduler = Scheduler::preview(&shared.secrets_dir, &shared.data_dir);
    let now = Timestamp::now();
    scheduler.poll(&instance, now, &heartbeat);
    scheduler.plan(&instance, &syncer.tasks(), now);
    let Some(mut view) = scheduler.view().cloned() else {
        return error(500, "the preview produced no plan");
    };
    if let Some(e) = sync.error {
        view.errors.insert(0, e);
    }
    if request.calendar {
        view.preview_calendar = Some(preview_calendar(shared, &instance, &view, now));
    }
    Response::json(200, &view)
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{:x}{:x}",
        nanos & 0xffff_ffff_ffff,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Writes the planned blocks of `view` into a new calendar on the target
/// calendar's account, if the server can create one.
fn preview_calendar(
    shared: &Shared,
    instance: &Instance,
    view: &PlanView,
    now: Timestamp,
) -> PreviewCalendar {
    let id = new_id();
    let fail = |message: String| PreviewCalendar {
        id: id.clone(),
        path: None,
        expires_at: None,
        error: Some(message),
    };
    let Some(target) = instance.target() else {
        return fail("the configuration has no target calendar".to_owned());
    };
    let Some(account) = instance.accounts.iter().find(|a| a.id() == &target.account) else {
        return fail("the target calendar's account is missing".to_owned());
    };
    let client = match client(&shared.agent, &shared.secrets_dir, account) {
        Ok(client) => client,
        Err(e) => return fail(e),
    };
    let home = match client.home() {
        Ok(home) => home,
        Err(e) => return fail(describe(&e)),
    };
    let path = format!("{}/{PREVIEW_PREFIX}{id}/", home.trim_end_matches('/'));
    if let Err(e) = client.make_calendar(&path, "Recupero preview") {
        return fail(match e {
            Error::Status { status, .. } => {
                format!("the server cannot create a calendar (MKCALENDAR: HTTP {status})")
            }
            e => e.to_string(),
        });
    }
    let expires = Instant::now() + Duration::from_mins(u64::from(PREVIEW_CALENDAR_MINUTES));
    lock(&shared.previews).push(TempCalendar {
        id: id.clone(),
        account: account.clone(),
        path: path.clone(),
        expires,
    });
    eprintln!("preview calendar {id} created");

    let mut error = None;
    for (n, block) in view.blocks.iter().enumerate() {
        let (Ok(start), Ok(end)) = (block.start.parse(), block.end.parse()) else {
            continue;
        };
        let uid = format!("{PREVIEW_PREFIX}{id}-{n}");
        let ics = block_ics(&BlockEvent {
            uid: &uid,
            task_uid: &block.task,
            item: block.item.as_deref(),
            travel: block.travel.as_deref(),
            summary: &block.title,
            description: None,
            start,
            end,
            sequence: 0,
            stamp: now,
            hash: "",
        });
        if let Err(e) = client.put(&format!("{path}{uid}.ics"), &ics, Condition::Absent) {
            error = Some(describe(&e));
            break;
        }
    }
    let expires_at = now
        .checked_add(jiff::SignedDuration::from_mins(i64::from(
            PREVIEW_CALENDAR_MINUTES,
        )))
        .unwrap_or(now);
    PreviewCalendar {
        id,
        path: Some(path),
        expires_at: Some(expires_at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn call(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: worker\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response[9..12].parse().unwrap();
        let body = response
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        (status, body)
    }

    fn start() -> (tempfile::TempDir, Arc<Shared>, SocketAddr) {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(dir.path().to_owned(), dir.path().to_owned());
        let addr = serve("127.0.0.1:0".parse().unwrap(), &shared).unwrap();
        (dir, shared, addr)
    }

    #[test]
    fn serves_status_and_plan_once_known() {
        let (_dir, shared, addr) = start();
        assert_eq!(call(addr, "GET", "/v1/status", "").0, 503);
        assert_eq!(call(addr, "GET", "/v1/plan", "").0, 404);
        let view = PlanView {
            timezone: "UTC".into(),
            ..PlanView::default()
        };
        shared.set_view(Some(&view), None);
        let (status, body) = call(addr, "GET", "/v1/plan", "");
        assert_eq!(status, 200);
        assert!(body.contains("\"timezone\":\"UTC\""), "{body}");
        assert_eq!(call(addr, "POST", "/v1/plan", "").0, 405);
        assert_eq!(call(addr, "GET", "/v2/plan", "").0, 404);
    }

    #[test]
    fn caldav_test_reports_a_missing_secret_and_bad_input() {
        let (_dir, _shared, addr) = start();
        let body = r#"{"account":{"type":"caldav","id":"home","url":"http://127.0.0.1:9/","username":"u","password":{"secret_file":"missing"}}}"#;
        let (status, answer) = call(addr, "POST", "/v1/caldav-test", body);
        assert_eq!(status, 200);
        let result: CaldavResult = serde_json::from_str(&answer).unwrap();
        assert!(!result.ok);
        assert!(result.error.unwrap().contains("secret file \"missing\""));

        let bad = r#"{"account":{"type":"caldav","id":"home","url":"ftp://x/","username":"u","password":{"secret_file":"pw"}}}"#;
        let (_, answer) = call(addr, "POST", "/v1/caldav-test", bad);
        assert!(answer.contains("https://"), "{answer}");
        assert_eq!(call(addr, "POST", "/v1/caldav-test", "{").0, 400);
    }

    #[test]
    fn recognises_preview_calendars_by_name_only() {
        assert_eq!(
            preview_id("/dav.php/calendars/u/recupero-preview-1a2b/"),
            Some("1a2b")
        );
        assert_eq!(preview_id("recupero-preview-ff"), Some("ff"));
        assert_eq!(preview_id("/cal/u/recupero-preview-/"), None);
        assert_eq!(preview_id("/cal/u/recupero-preview-work/"), None);
        assert_eq!(preview_id("/cal/u/recupero-preview-1a/x/"), None);
        assert_eq!(preview_id("/cal/u/default/"), None);
        let id = new_id();
        assert_eq!(preview_id(&format!("/c/{PREVIEW_PREFIX}{id}/")), Some(&*id));
    }

    #[test]
    fn a_poisoned_preview_lock_does_not_block_previews() {
        let (_dir, shared, addr) = start();
        let poisoner = Arc::clone(&shared);
        let _ = thread::spawn(move || {
            let _guard = poisoner.preview.lock().unwrap();
            panic!("poison the lock");
        })
        .join();
        assert!(shared.preview.is_poisoned());
        let body = r#"{"instance":{"schema_version":3,"timezone":"UTC"}}"#;
        assert_eq!(call(addr, "POST", "/v1/preview", body).0, 200);
    }

    #[test]
    fn preview_rejects_an_invalid_configuration_with_its_path() {
        let (_dir, _shared, addr) = start();
        let body = r#"{"instance":{"schema_version":3,"timezone":"Mars/Base"}}"#;
        let (status, answer) = call(addr, "POST", "/v1/preview", body);
        assert_eq!(status, 422);
        let e: ApiError = serde_json::from_str(&answer).unwrap();
        assert_eq!(e.path.as_deref(), Some("/timezone"));
    }

    #[test]
    fn preview_without_sources_plans_nothing() {
        let (_dir, _shared, addr) = start();
        let body =
            r#"{"instance":{"schema_version":3,"timezone":"Europe/Berlin"},"calendar":true}"#;
        let (status, answer) = call(addr, "POST", "/v1/preview", body);
        assert_eq!(status, 200, "{answer}");
        let view: PlanView = serde_json::from_str(&answer).unwrap();
        assert_eq!(view.blocks.len(), 0);
        assert_eq!(view.timezone, "Europe/Berlin");
        let calendar = view.preview_calendar.unwrap();
        assert!(calendar.error.unwrap().contains("no target calendar"));
        assert_eq!(call(addr, "DELETE", "/v1/preview/nope", "").0, 404);
    }
}
