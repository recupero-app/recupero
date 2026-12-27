//! The worker's internal HTTP API for the configuration UI (see
//! [`recupero_config::api`] for the documents). It listens on loopback by
//! default and is never published, only reached by the UI next to the
//! worker. Every request must carry the worker's key (see
//! [`crate::api_key`]), else it is answered with 401 before anything else
//! is looked at. Task titles and category names leave the worker only
//! here, from memory; they are never written to disk or logged.
//!
//! Secrets stay bound to their accounts: a connection test or a preview
//! uses a secret file only with the URL and user name the saved
//! `instance.json` gives it, so whoever reaches the API cannot send a
//! secret to a server of their choosing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use recupero_caldav::{
    Agent, BLOCK_CATEGORY, BlockEvent, Client, Condition, Error, agent, block_ics, parse_task,
    patch_vtodo,
};
use recupero_config::api::{
    API_PREFIX, ApiError, BlocksDeleted, CALDAV_TESTS_PER_MINUTE, CONTROL_CHANGES_PER_MINUTE,
    CaldavError, CaldavResult, CaldavTest, Categories, CollectionInfo, ControlsChange, NewAccount,
    PREVIEW_CALENDAR_MINUTES, PlanView, PreviewCalendar, PreviewRequest, TaskBlock,
};
use recupero_config::api_key::authorizes;
use recupero_config::{Account, INSTANCE_FILE_NAME, Instance, Status, SyncStatus, parse};

use crate::blocks::{Ledger, LedgerBlock};
use crate::health::Heartbeat;
use crate::http::{self, Request, Response};
use crate::redact::log;
use crate::schedule::Scheduler;
use crate::sync::Syncer;
use crate::tasks::{Snapshot, as_patch, property_changes};

/// What the API serves and keeps: the worker's latest status, plan and
/// categories, and the temporary calendars of previews.
pub struct Shared {
    /// Where the saved `instance.json` is, whose accounts alone are used.
    config_dir: PathBuf,
    secrets_dir: PathBuf,
    data_dir: PathBuf,
    agent: Agent,
    status: Mutex<Option<Status>>,
    view: Mutex<Option<PlanView>>,
    categories: Mutex<Option<Categories>>,
    previews: Mutex<Vec<TempCalendar>>,
    /// One preview at a time: each reads all calendars.
    preview: Mutex<()>,
    /// When the connection tests of the last minute were asked for.
    tests: Mutex<VecDeque<Instant>>,
    /// The to-dos as last read, for `/v1/tasks`.
    tasks: Mutex<Option<Snapshot>>,
    /// When the changes of controls of the last minute were asked for.
    changes: Mutex<VecDeque<Instant>>,
    /// The ledger of the target calendar after the last plan, for the
    /// blocks of each to-do.
    ledger: Mutex<Option<Ledger>>,
    /// Hrefs of blocks deleted through the API, for the worker to take in.
    gone: Mutex<BTreeSet<String>>,
    /// Tells the worker that a to-do was changed, so that it reads and
    /// plans at once.
    waker: Mutex<Option<Box<dyn Fn() + Send>>>,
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
    pub fn new(config_dir: PathBuf, secrets_dir: PathBuf, data_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            config_dir,
            secrets_dir,
            data_dir,
            agent: agent(),
            status: Mutex::new(None),
            view: Mutex::new(None),
            categories: Mutex::new(None),
            previews: Mutex::new(Vec::new()),
            preview: Mutex::new(()),
            tests: Mutex::new(VecDeque::new()),
            tasks: Mutex::new(None),
            changes: Mutex::new(VecDeque::new()),
            ledger: Mutex::new(None),
            gone: Mutex::new(BTreeSet::new()),
            waker: Mutex::new(None),
        })
    }

    /// The accounts of the saved `instance.json`, read now: what the UI
    /// saved last, even before the worker has taken it up. None if it is
    /// missing or not valid.
    fn saved_accounts(&self) -> Option<Vec<Account>> {
        let bytes = std::fs::read(self.config_dir.join(INSTANCE_FILE_NAME)).ok()?;
        parse(&bytes).ok().map(|instance| instance.accounts)
    }

    /// Whether another connection test may run at `now`: at most
    /// [`CALDAV_TESTS_PER_MINUTE`] within a minute.
    fn allow_test(&self, now: Instant) -> bool {
        allow(&self.tests, CALDAV_TESTS_PER_MINUTE, now)
    }

    /// Keeps the to-dos `syncer` read last, with the configuration they
    /// were read for.
    pub fn take_tasks(&self, instance: &Instance, syncer: &Syncer) {
        let tasks = syncer
            .tasks()
            .into_iter()
            .map(|(source, task)| (source.to_owned(), task.clone()))
            .collect();
        *lock(&self.tasks) = Some(Snapshot {
            instance: instance.clone(),
            tasks,
        });
    }

    /// Keeps the ledger of the target calendar as the worker left it.
    pub fn set_ledger(&self, ledger: Option<&Ledger>) {
        *lock(&self.ledger) = ledger.cloned();
    }

    /// The hrefs of the blocks deleted through the API since the last call.
    pub fn take_gone(&self) -> BTreeSet<String> {
        std::mem::take(&mut *lock(&self.gone))
    }

    /// What to call when a to-do was changed through the API.
    pub fn set_waker(&self, waker: impl Fn() + Send + 'static) {
        *lock(&self.waker) = Some(Box::new(waker));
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

    /// Keeps the categories of what was read last, see [`categories`].
    pub fn set_categories<'a>(&self, lists: impl IntoIterator<Item = &'a [String]>) {
        *lock(&self.categories) = Some(categories(lists));
    }

    /// Keeps the categories of the to-dos and events `syncer` and
    /// `scheduler` read last.
    pub fn take_categories(&self, syncer: &Syncer, scheduler: &Scheduler) {
        let todos = syncer.tasks();
        self.set_categories(
            todos
                .iter()
                .map(|(_, t)| t.categories.as_slice())
                .chain(scheduler.event_categories()),
        );
    }

    /// Deletes the temporary calendars whose time is up, or all of them.
    pub fn expire_previews(&self, all: bool) {
        // A calendar that could not be deleted stays and is tried again
        // after this.
        const RETRY_AFTER: Duration = Duration::from_mins(10);
        let now = Instant::now();
        let expired: Vec<TempCalendar> = {
            let mut previews = lock(&self.previews);
            let (gone, kept) = previews
                .drain(..)
                .partition(|p: &TempCalendar| all || p.expires <= now);
            *previews = kept;
            gone
        };
        for mut preview in expired {
            if self.delete_calendar(&preview).is_err() {
                preview.expires = now + RETRY_AFTER;
                lock(&self.previews).push(preview);
            }
        }
    }

    fn delete_calendar(&self, preview: &TempCalendar) -> Result<(), String> {
        // The client's own error names the secret file: it stays out of the
        // log, which only says that the account cannot be used.
        let Ok(client) = client(&self.agent, &self.secrets_dir, &preview.account) else {
            log!(
                "warning: cannot delete preview calendar {}: its account cannot be used",
                preview.id
            );
            return Err("its account cannot be used".to_owned());
        };
        match client.delete_collection(&preview.path) {
            Ok(()) => {
                log!("preview calendar {} deleted", preview.id);
                Ok(())
            }
            Err(e) => {
                let cause = log_error(&e);
                log!(
                    "warning: cannot delete preview calendar {}: {cause}",
                    preview.id
                );
                Err(cause)
            }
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
                            Err(e) => log!(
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
            log!("{deleted} preview calendar(s) left behind deleted");
        }
    }
}

/// The distinct categories of `lists`, each the `CATEGORIES` of one to-do
/// or event: names that differ in case only are one, spelt as first seen,
/// ordered without regard to case. Recupero's own category is left out.
pub fn categories<'a>(lists: impl IntoIterator<Item = &'a [String]>) -> Categories {
    let own = BLOCK_CATEGORY.to_lowercase();
    let mut found: BTreeMap<String, &str> = BTreeMap::new();
    for category in lists.into_iter().flatten() {
        let name = category.trim();
        let key = name.to_lowercase();
        if !name.is_empty() && key != own {
            found.entry(key).or_insert(name);
        }
    }
    Categories {
        categories: found.into_values().map(str::to_owned).collect(),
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

/// Serves the API on `addr` to clients that send `key`; returns the bound
/// address. A thread deletes expired preview calendars.
pub fn serve(addr: SocketAddr, shared: &Arc<Shared>, key: String) -> io::Result<SocketAddr> {
    let server = Arc::clone(shared);
    let bound = http::serve(addr, "api", move |request| {
        if !request
            .header("authorization")
            .is_some_and(|header| authorizes(header, &key))
        {
            return error(401, "missing or wrong API key");
        }
        let response = route(&server, &request);
        if let Some(line) = failure_line(&request.method, &request.path, &response) {
            log!("{line}");
        }
        response
    })?;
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

/// The log line for a 5xx answer: the request's method and path and the
/// cause the answer names, never a request's body or headers.
fn failure_line(method: &str, path: &str, response: &Response) -> Option<String> {
    (response.status >= 500).then(|| {
        let cause = serde_json::from_slice::<ApiError>(&response.body)
            .map_or_else(|_| "no cause given".to_owned(), |e| e.error);
        format!(
            "error: API {method} {path} answered {}: {cause}",
            response.status
        )
    })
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
        ("GET", "/categories") => match lock(&shared.categories).as_ref() {
            Some(categories) => Response::json(200, categories),
            None => error(
                503,
                "the worker has not read the task lists and calendars yet",
            ),
        },
        ("POST", "/caldav-test") => {
            if !shared.allow_test(Instant::now()) {
                return error(429, "too many connection tests; try again in a minute");
            }
            // serde's message could quote what was sent, a password too.
            match serde_json::from_slice::<CaldavTest>(&request.body) {
                Ok(test) => caldav_test(shared, &test),
                Err(_) => error(
                    400,
                    "invalid request: send the id of a saved account, or a new account with url, username and password",
                ),
            }
        }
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
                Some(preview) => match shared.delete_calendar(&preview) {
                    Ok(()) => Response::empty(204),
                    Err(cause) => {
                        lock(&shared.previews).push(preview);
                        error(502, format!("cannot delete the preview calendar: {cause}"))
                    }
                },
                None => error(404, "no such preview calendar"),
            }
        }
        ("GET", "/tasks") => match lock(&shared.tasks).as_ref() {
            Some(snapshot) => {
                let mut list = snapshot.list();
                if let Some(ledger) = lock(&shared.ledger).as_ref() {
                    for entry in &mut list.tasks {
                        entry.blocks = task_blocks(ledger, &entry.uid);
                    }
                }
                Response::json(200, &list)
            }
            None => error(503, "the worker has not read the task lists yet"),
        },
        (method, p) if reset_path(p).is_some() => {
            match (method, reset_path(p).and_then(percent_decode)) {
                (_, None) => error(400, "invalid to-do UID in the path"),
                ("POST", Some(uid)) => reset_task(shared, &uid, Timestamp::now()),
                _ => error(405, "method not allowed"),
            }
        }
        (method, p) if p.starts_with("/blocks/") => {
            match (method, percent_decode(&p["/blocks/".len()..])) {
                (_, None) => error(400, "invalid block UID in the path"),
                ("DELETE", Some(uid)) => delete_block(shared, &uid),
                _ => error(405, "method not allowed"),
            }
        }
        (method, p) if controls_path(p).is_some() => {
            match (method, controls_path(p).and_then(percent_decode)) {
                (_, None) => error(400, "invalid to-do UID in the path"),
                ("PUT", Some(uid)) => change_controls(shared, &uid, request),
                _ => error(405, "method not allowed"),
            }
        }
        (_, "/status" | "/plan" | "/categories" | "/caldav-test" | "/preview" | "/tasks") => {
            error(405, "method not allowed")
        }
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

/// The window of [`CALDAV_TESTS_PER_MINUTE`] and
/// [`CONTROL_CHANGES_PER_MINUTE`].
const TEST_WINDOW: Duration = Duration::from_mins(1);

/// Whether another request may run at `now`: at most `limit` within
/// [`TEST_WINDOW`], counted in `times`.
fn allow(times: &Mutex<VecDeque<Instant>>, limit: usize, now: Instant) -> bool {
    let mut times = lock(times);
    while times
        .front()
        .is_some_and(|t| now.duration_since(*t) >= TEST_WINDOW)
    {
        times.pop_front();
    }
    if times.len() >= limit {
        return false;
    }
    times.push_back(now);
    true
}

/// The still encoded `UID` in a path `/tasks/<uid>/controls`.
fn controls_path(path: &str) -> Option<&str> {
    path.strip_prefix("/tasks/")?
        .strip_suffix("/controls")
        .filter(|uid| !uid.is_empty() && !uid.contains('/'))
}

/// Decodes the `%XX` escapes of a path segment.
pub(crate) fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Changes the controls of the open to-do `uid`, if it still has the
/// `ETag` the request names: reads it fresh, changes only the
/// `X-RECUPERO-*` controls asked for and `LAST-MODIFIED`, and writes it
/// back only if nobody changed it meanwhile.
fn change_controls(shared: &Shared, uid: &str, request: &Request) -> Response {
    let Some(if_match) = request.header("if-match") else {
        return error(428, "If-Match with the to-do's ETag is required");
    };
    let change = match serde_json::from_slice::<ControlsChange>(&request.body) {
        Ok(change) => change,
        Err(e) => return error(400, format!("invalid request: {e}")),
    };
    if !allow(&shared.changes, CONTROL_CHANGES_PER_MINUTE, Instant::now()) {
        return error(429, "too many changes; try again in a minute");
    }
    let Some(snapshot) = lock(&shared.tasks).clone() else {
        return error(503, "the worker has not read the task lists yet");
    };
    let Some((source, task)) = snapshot.open(uid) else {
        return error(404, "no such open to-do");
    };
    let changes = match property_changes(&snapshot.instance, &task.controls, &change) {
        Ok(changes) => changes,
        Err(e) => return Response::json(400, &e),
    };
    let Some(account) = snapshot
        .instance
        .task_sources
        .iter()
        .find(|s| s.id.as_str() == source)
        .and_then(|s| {
            snapshot
                .instance
                .accounts
                .iter()
                .find(|a| a.id() == &s.account)
        })
    else {
        return error(404, "no such open to-do");
    };
    let Ok(client) = client(&shared.agent, &shared.secrets_dir, account) else {
        return error(502, "the to-do's account cannot be used");
    };
    let object = match client.get(&task.href) {
        Ok(Some(object)) => object,
        Ok(None) => return error(404, "the to-do is gone"),
        Err(e) => return error(502, format!("cannot read the to-do: {}", log_error(&e))),
    };
    let Some(etag) = object.etag.clone() else {
        return error(
            502,
            "the server sends no ETag, so the to-do cannot be changed safely",
        );
    };
    if etag != if_match {
        return error(409, "the to-do was changed meanwhile; read it again");
    }
    if changes.is_empty() {
        return entry_response(shared, &snapshot, uid);
    }
    let patched = match patch_vtodo(&object.data, &as_patch(&changes), Timestamp::now()) {
        Ok(patched) => patched,
        Err(e) => return error(502, format!("cannot change the to-do: {e}")),
    };
    let new_etag = match client.put(&task.href, &patched, Condition::Matches(&etag)) {
        Ok(Some(etag)) => Some(etag),
        Ok(None) => client.etag(&task.href).ok().flatten(),
        Err(e) if e.is_precondition_failed() => {
            return error(409, "the to-do was changed meanwhile; read it again");
        }
        Err(e) => return error(502, format!("cannot write the to-do: {}", log_error(&e))),
    };
    log!(
        "controls of a to-do changed: {} propert(ies)",
        changes.len()
    );
    let updated = match parse_task(&task.href, new_etag.as_deref(), &patched) {
        Ok(Some(mut updated)) => {
            updated.list_color.clone_from(&task.list_color);
            updated
        }
        _ => return error(502, "cannot read the changed to-do"),
    };
    let snapshot = {
        let mut tasks = lock(&shared.tasks);
        if let Some(current) = tasks.as_mut() {
            current.replace(updated);
        }
        tasks.clone().unwrap_or(snapshot)
    };
    if let Some(wake) = lock(&shared.waker).as_ref() {
        wake();
    }
    entry_response(shared, &snapshot, uid)
}

/// The still encoded `UID` in a path `/tasks/<uid>/reset`.
fn reset_path(path: &str) -> Option<&str> {
    path.strip_prefix("/tasks/")?
        .strip_suffix("/reset")
        .filter(|uid| !uid.is_empty() && !uid.contains('/'))
}

/// The blocks of the to-do `uid` in `ledger`, in time order.
fn task_blocks(ledger: &Ledger, uid: &str) -> Vec<TaskBlock> {
    let mut blocks: Vec<&LedgerBlock> = ledger.blocks.iter().filter(|b| b.task == uid).collect();
    blocks.sort_by_key(|b| (b.start, b.end));
    blocks
        .into_iter()
        .map(|b| TaskBlock {
            uid: b.uid.clone(),
            item: b.item.clone(),
            travel: b.travel.clone(),
            start: b.start.to_string(),
            end: b.end.to_string(),
            fixed: b.fixed,
        })
        .collect()
}

/// Reschedules one block: deletes it from the target calendar, so that
/// its time is planned anew, as if the user had deleted it there.
fn delete_block(shared: &Shared, uid: &str) -> Response {
    let block = lock(&shared.ledger)
        .as_ref()
        .and_then(|l| l.blocks.iter().find(|b| b.uid == uid).cloned());
    let Some(block) = block else {
        return error(404, "no such block");
    };
    match delete_blocks(shared, &[block]) {
        Ok(_) => Response::empty(204),
        Err(response) => response,
    }
}

/// Resets the open to-do `uid`: deletes its blocks that have begun at
/// `now`, so that none of their time counts as done and it is planned
/// anew in full.
fn reset_task(shared: &Shared, uid: &str, now: Timestamp) -> Response {
    let open = lock(&shared.tasks)
        .as_ref()
        .is_some_and(|s| s.open(uid).is_some());
    if !open {
        return error(404, "no such open to-do");
    }
    let begun: Vec<LedgerBlock> = lock(&shared.ledger)
        .as_ref()
        .map_or_default(|l| l.begun(uid, now).cloned().collect());
    match delete_blocks(shared, &begun) {
        Ok(deleted) => Response::json(200, &BlocksDeleted { deleted }),
        Err(response) => response,
    }
}

/// Deletes `blocks` from the target calendar, each only if it still has
/// the `ETag` the ledger knows, and tells the worker. Stops at the first
/// that fails; those deleted until then stay deleted.
fn delete_blocks(shared: &Shared, blocks: &[LedgerBlock]) -> Result<u32, Response> {
    let Some(instance) = lock(&shared.tasks).as_ref().map(|s| s.instance.clone()) else {
        return Err(error(503, "the worker has not read the task lists yet"));
    };
    if instance.writing.dry_run {
        return Err(error(
            409,
            "writing is off (dry run): Recupero deletes no blocks",
        ));
    }
    if !allow(&shared.changes, CONTROL_CHANGES_PER_MINUTE, Instant::now()) {
        return Err(error(429, "too many changes; try again in a minute"));
    }
    let Some(account) = instance
        .target()
        .and_then(|t| instance.accounts.iter().find(|a| a.id() == &t.account))
    else {
        return Err(error(409, "no target calendar is configured"));
    };
    let Ok(client) = client(&shared.agent, &shared.secrets_dir, account) else {
        return Err(error(502, "the target calendar's account cannot be used"));
    };
    let mut deleted = 0;
    let mut outcome = Ok(());
    for block in blocks {
        let Some(etag) = &block.etag else {
            outcome = Err(error(
                409,
                "the block has no ETag, so it cannot be deleted safely; delete it in the calendar",
            ));
            break;
        };
        match client.delete(&block.href, etag) {
            Ok(()) => {
                lock(&shared.gone).insert(block.href.clone());
                deleted += 1;
            }
            Err(e) if e.is_precondition_failed() => {
                outcome = Err(error(409, "the block was changed meanwhile; read it again"));
                break;
            }
            Err(e) => {
                outcome = Err(error(
                    502,
                    format!("cannot delete the block: {}", log_error(&e)),
                ));
                break;
            }
        }
    }
    if deleted > 0 {
        log!("{deleted} block(s) deleted on request, to be planned anew");
        if let Some(wake) = lock(&shared.waker).as_ref() {
            wake();
        }
    }
    outcome.map(|()| deleted)
}

fn entry_response(shared: &Shared, snapshot: &Snapshot, uid: &str) -> Response {
    match snapshot.entry(uid) {
        Some(mut entry) => {
            if let Some(ledger) = lock(&shared.ledger).as_ref() {
                entry.blocks = task_blocks(ledger, uid);
            }
            Response::json(200, &entry)
        }
        None => error(404, "no such open to-do"),
    }
}

/// Tests a saved account with its own URL, user name and secret file, or
/// a new one with the password sent for this test, and answers with a
/// summary only.
fn caldav_test(shared: &Shared, test: &CaldavTest) -> Response {
    let result = match (&test.account, &test.new_account) {
        (Some(id), None) => {
            let Some(account) = shared
                .saved_accounts()
                .and_then(|accounts| accounts.into_iter().find(|a| a.id() == id))
            else {
                return error(
                    422,
                    format!(
                        "the saved configuration has no account \"{id}\"; save it first or test it as a new account"
                    ),
                );
            };
            let Account::Caldav {
                url,
                username,
                password,
                ..
            } = &account;
            let result = match password.resolve(&shared.secrets_dir) {
                Ok(secret) => match Client::new(&shared.agent, url, username, &secret) {
                    Ok(client) => summary(&client),
                    Err(e) => failed(category(&e), false),
                },
                Err(_) => failed(CaldavError::SecretUnavailable, false),
            };
            log!("connection test of a saved account: {}", outcome(&result));
            result
        }
        (None, Some(new)) => {
            if let Err(e) = check_new_account(new) {
                return Response::json(422, &e);
            }
            // The password is used for this client only and dropped with it.
            let result = match Client::new(&shared.agent, &new.url, &new.username, &new.password) {
                Ok(client) => summary(&client),
                Err(e) => failed(category(&e), false),
            };
            log!("connection test of a new account: {}", outcome(&result));
            result
        }
        _ => {
            return error(
                400,
                "send either the id of a saved account or a new account",
            );
        }
    };
    Response::json(200, &result)
}

/// Checks a new account's URL and user name as the configuration would.
fn check_new_account(new: &NewAccount) -> Result<(), ApiError> {
    let problem = |path: &str, message: &str| ApiError {
        error: message.to_owned(),
        path: Some(path.to_owned()),
    };
    if !(new.url.starts_with("https://") || new.url.starts_with("http://")) {
        return Err(problem(
            "/new_account/url",
            "must start with https:// or http://",
        ));
    }
    if new.username.is_empty() {
        return Err(problem("/new_account/username", "must not be empty"));
    }
    if new.password.is_empty() {
        return Err(problem("/new_account/password", "must not be empty"));
    }
    Ok(())
}

/// Connects and lists the calendars: what the server sent is reduced to
/// whether it answered, whether it took the credentials, and the
/// calendars' paths, names and kinds.
fn summary(client: &Client<'_>) -> CaldavResult {
    if let Err(e) = client.home() {
        return failed(category(&e), reachable(&e));
    }
    match client.calendars() {
        Ok(collections) => CaldavResult {
            reachable: true,
            auth_ok: true,
            error: None,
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
            auth_ok: true,
            ..failed(category(&e), true)
        },
    }
}

fn failed(error: CaldavError, reachable: bool) -> CaldavResult {
    CaldavResult {
        reachable,
        auth_ok: false,
        error: Some(error),
        collections: Vec::new(),
    }
}

/// Whether the server answered over HTTP before `error`.
fn reachable(error: &Error) -> bool {
    matches!(
        error,
        Error::Status { .. } | Error::Redirect(_) | Error::Protocol(_)
    )
}

/// What kind of failure `error` is, for the UI.
fn category(error: &Error) -> CaldavError {
    match error {
        Error::Url(_) => CaldavError::InvalidUrl,
        Error::Transport(_) => CaldavError::Unreachable,
        Error::Tls(_) => CaldavError::Tls,
        Error::Redirect(_) => CaldavError::RedirectRefused,
        Error::Status {
            status: 401 | 403, ..
        } => CaldavError::AuthFailed,
        Error::Status {
            status: 404 | 405 | 501,
            ..
        }
        | Error::Protocol(_) => CaldavError::NotCaldav,
        Error::Status { .. } => CaldavError::ServerError,
    }
}

/// A connection test's outcome for the log: a fixed word, nothing the
/// server sent and nothing of the credentials.
fn outcome(result: &CaldavResult) -> &'static str {
    match result.error {
        None => "ok",
        Some(CaldavError::SecretUnavailable) => "secret_unavailable",
        Some(CaldavError::InvalidUrl) => "invalid_url",
        Some(CaldavError::Unreachable) => "unreachable",
        Some(CaldavError::Tls) => "tls",
        Some(CaldavError::AuthFailed) => "auth_failed",
        Some(CaldavError::RedirectRefused) => "redirect_refused",
        Some(CaldavError::NotCaldav) => "not_caldav",
        Some(CaldavError::ServerError) => "server_error",
    }
}

/// Whether every account of `instance` is one of `saved`, unchanged, so a
/// preview uses each secret only where the saved configuration does.
fn bound_to_saved(instance: &Instance, saved: Option<&[Account]>) -> Result<(), ApiError> {
    for (i, account) in instance.accounts.iter().enumerate() {
        if !saved.is_some_and(|saved| saved.contains(account)) {
            return Err(ApiError {
                error: format!(
                    "account \"{}\" is not saved like this; save it before the preview",
                    account.id()
                ),
                path: Some(format!("/accounts/{i}")),
            });
        }
    }
    Ok(())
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
    if let Err(e) = bound_to_saved(&instance, shared.saved_accounts().as_deref()) {
        return Response::json(422, &e);
    }
    let heartbeat = Heartbeat::new(Duration::from_hours(1));
    let mut syncer = Syncer::new(&shared.secrets_dir);
    let sync = syncer.run(&instance, &heartbeat);
    let mut scheduler = Scheduler::preview(&shared.secrets_dir, &shared.data_dir);
    let now = Timestamp::now();
    scheduler.poll(&instance, now, &heartbeat);
    scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), now);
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
    log!("preview calendar {id} created");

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
            color: None,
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
    use jiff::SignedDuration;
    use recupero_caldav::test_server::{Reply, TestServer, basic, password};
    use recupero_config::api::{SplitMode, TaskEntry, TaskList};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn call(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
        let (status, _, body) = call_with(
            addr,
            &format!("Authorization: Bearer {KEY}\r\n"),
            method,
            path,
            body,
        );
        (status, body)
    }

    /// Sends a request with the header lines `headers`; returns the status,
    /// the response's head and its body.
    fn call_with(
        addr: SocketAddr,
        headers: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> (u16, String, String) {
        // In one write: a server that refuses a header closes without reading
        // what comes after it, and bytes still arriving then reset the
        // connection before the answer is read.
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: worker\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response[9..12].parse().unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap_or_default();
        (status, head.to_owned(), body.to_owned())
    }

    fn start() -> (tempfile::TempDir, Arc<Shared>, SocketAddr) {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(
            dir.path().to_owned(),
            dir.path().to_owned(),
            dir.path().to_owned(),
        );
        let addr = serve("127.0.0.1:0".parse().unwrap(), &shared, KEY.to_owned()).unwrap();
        (dir, shared, addr)
    }

    #[test]
    fn only_requests_with_the_key_are_served() {
        // Arrange
        let (_dir, shared, addr) = start();
        shared.set_categories([&["Work".to_owned()][..]]);
        let wrong = KEY.replace('0', "1");

        for headers in [
            String::new(),
            format!("Authorization: Bearer {wrong}\r\n"),
            format!("Authorization: Basic {KEY}\r\n"),
            format!("Authorization: {KEY}\r\n"),
            "Authorization: Bearer \r\n".to_owned(),
        ] {
            for (method, path) in [
                ("GET", "/v1/categories"),
                ("POST", "/v1/preview"),
                ("GET", "/v1/nothing-here"),
                ("GET", "/elsewhere"),
            ] {
                // Act
                let (status, head, body) = call_with(addr, &headers, method, path, "");

                // Assert
                assert_eq!(status, 401, "{headers:?} {method} {path}");
                assert!(head.contains("\r\nWWW-Authenticate: Bearer\r\n"), "{head}");
                let error: ApiError = serde_json::from_str(&body).unwrap();
                assert_eq!(error.error, "missing or wrong API key");
                assert!(!body.contains(KEY));
            }
        }
        let (status, _, body) = call_with(
            addr,
            &format!("authorization: bearer {KEY}\r\n"),
            "GET",
            "/v1/categories",
            "",
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, "{\"categories\":[\"Work\"]}\n");
    }

    #[test]
    fn two_authorization_headers_are_refused() {
        let (_dir, _shared, addr) = start();
        let (status, _, _) = call_with(
            addr,
            &format!("Authorization: Bearer {KEY}\r\nAuthorization: Bearer x\r\n"),
            "GET",
            "/v1/status",
            "",
        );
        assert_eq!(status, 400);
    }

    /// Saves `instance.json` with `accounts` and writes the secret files.
    fn save(dir: &tempfile::TempDir, accounts: &serde_json::Value, secrets: &[(&str, &str)]) {
        let instance = serde_json::json!({
            "schema_version": 3,
            "timezone": "UTC",
            "accounts": accounts,
        });
        std::fs::write(dir.path().join(INSTANCE_FILE_NAME), instance.to_string()).unwrap();
        for (name, secret) in secrets {
            std::fs::write(dir.path().join(name), format!("{secret}\n")).unwrap();
        }
    }

    fn account(id: &str, url: &str, secret_file: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "caldav",
            "id": id,
            "url": url,
            "username": "u",
            "password": {"secret_file": secret_file},
        })
    }

    fn test(addr: SocketAddr, request: &serde_json::Value) -> (u16, String) {
        call(addr, "POST", "/v1/caldav-test", &request.to_string())
    }

    #[test]
    fn caldav_test_uses_a_saved_account_with_its_own_secret() {
        let saved = password();
        let (dir, _shared, addr) = start();
        let server = TestServer::caldav("u", &saved);
        save(
            &dir,
            &serde_json::json!([account("home", &server.url(), "home_pw")]),
            &[("home_pw", &saved)],
        );
        let (status, answer) = test(addr, &serde_json::json!({"account": "home"}));
        assert_eq!(status, 200, "{answer}");
        let result: CaldavResult = serde_json::from_str(&answer).unwrap();
        assert!(result.reachable && result.auth_ok, "{answer}");
        assert_eq!(result.error, None);
        let names: Vec<_> = result.collections.iter().map(|c| c.name.clone()).collect();
        assert_eq!(names, [Some("Tasks".to_owned()), Some("Work".to_owned())]);
        assert!(result.collections[0].tasks && result.collections[1].events);
        assert!(!answer.contains(&saved));
        assert!(
            server
                .seen()
                .iter()
                .all(|s| s.authorization.as_deref() == Some(basic("u", &saved).as_str()))
        );

        // A saved account whose secret file is missing.
        save(
            &dir,
            &serde_json::json!([account("home", &server.url(), "gone")]),
            &[],
        );
        let (_, answer) = test(addr, &serde_json::json!({"account": "home"}));
        let result: CaldavResult = serde_json::from_str(&answer).unwrap();
        assert_eq!(result.error, Some(CaldavError::SecretUnavailable));
        assert!(!answer.contains("gone"), "{answer}");
    }

    #[test]
    fn a_url_cannot_be_paired_with_another_secret() {
        let (home_pw, other_pw) = (password(), password());
        let (dir, _shared, addr) = start();
        let home = TestServer::caldav("u", &home_pw);
        let thief = TestServer::start(|_| Reply::status(200));
        save(
            &dir,
            &serde_json::json!([account("home", &home.url(), "home_pw")]),
            &[("home_pw", &home_pw), ("other_pw", &other_pw)],
        );
        // The old request shape, a URL next to an id, a secret file in a
        // new account, both kinds at once: refused before anything else.
        for request in [
            serde_json::json!({"account": account("home", &thief.url(), "other_pw")}),
            serde_json::json!({"account": "home", "url": thief.url()}),
            serde_json::json!({"new_account": {"url": thief.url(), "username": "u", "password": {"secret_file": "home_pw"}}}),
            serde_json::json!({"account": "home", "new_account": {"url": thief.url(), "username": "u", "password": "x"}}),
        ] {
            let (status, answer) = test(addr, &request);
            assert!(matches!(status, 400 | 422), "{request}: {status} {answer}");
        }
        let (status, _) = test(addr, &serde_json::json!({"account": "thief"}));
        assert_eq!(status, 422);

        // A preview may not change a saved account or add one.
        for (accounts, at) in [
            (
                serde_json::json!([account("home", &thief.url(), "home_pw")]),
                "/accounts/0",
            ),
            (
                serde_json::json!([
                    account("home", &home.url(), "home_pw"),
                    account("other", &thief.url(), "other_pw")
                ]),
                "/accounts/1",
            ),
        ] {
            let body = serde_json::json!({"instance": {"schema_version": 3, "timezone": "UTC", "accounts": accounts}});
            let (status, answer) = call(addr, "POST", "/v1/preview", &body.to_string());
            assert_eq!(status, 422, "{answer}");
            let e: ApiError = serde_json::from_str(&answer).unwrap();
            assert_eq!(e.path.as_deref(), Some(at));
        }
        assert!(thief.seen().is_empty(), "{:?}", thief.seen());

        // The saved account itself is fine for a preview.
        let body = serde_json::json!({"instance": {"schema_version": 3, "timezone": "UTC", "accounts": [account("home", &home.url(), "home_pw")]}});
        let (status, answer) = call(addr, "POST", "/v1/preview", &body.to_string());
        assert_eq!(status, 200, "{answer}");
    }

    #[test]
    fn a_new_account_is_tested_with_a_one_off_password() {
        let typed = password();
        let (dir, _shared, addr) = start();
        let server = TestServer::caldav("u", &typed);
        let new = |password: &str| serde_json::json!({"new_account": {"url": server.url(), "username": "u", "password": password}});
        let (status, answer) = test(addr, &new(&typed));
        assert_eq!(status, 200, "{answer}");
        let result: CaldavResult = serde_json::from_str(&answer).unwrap();
        assert!(result.auth_ok && result.error.is_none(), "{answer}");
        assert!(!answer.contains(&typed));

        let (_, answer) = test(addr, &new(&password()));
        let result: CaldavResult = serde_json::from_str(&answer).unwrap();
        assert!(result.reachable && !result.auth_ok);
        assert_eq!(result.error, Some(CaldavError::AuthFailed));

        // Nothing of it is kept: no file appears.
        let files: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(files.is_empty(), "{files:?}");

        let (status, answer) = test(
            addr,
            &serde_json::json!({"new_account": {"url": "ftp://x/", "username": "u", "password": "p"}}),
        );
        assert_eq!(status, 422);
        assert!(answer.contains("/new_account/url"), "{answer}");
    }

    #[test]
    fn caldav_test_answers_with_a_summary_only() {
        let (_dir, _shared, addr) = start();
        let leaky = TestServer::start(|_| Reply {
            status: 500,
            headers: vec![("X-Internal".to_owned(), "server-detail".to_owned())],
            body: "stack trace with server-detail".to_owned(),
        });
        let foreign = TestServer::start(|_| Reply::status(200));
        let target = format!("{}/x/", foreign.url());
        let redirecting = TestServer::start(move |_| Reply::redirect(302, &target));
        for (url, expected, reachable) in [
            (leaky.url(), CaldavError::ServerError, true),
            (redirecting.url(), CaldavError::RedirectRefused, true),
            (
                "http://127.0.0.1:9/".to_owned(),
                CaldavError::Unreachable,
                false,
            ),
        ] {
            let request =
                serde_json::json!({"new_account": {"url": url, "username": "u", "password": "p"}});
            let (status, answer) = test(addr, &request);
            assert_eq!(status, 200, "{answer}");
            let result: CaldavResult = serde_json::from_str(&answer).unwrap();
            assert_eq!(result.error, Some(expected), "{answer}");
            assert_eq!(result.reachable, reachable, "{answer}");
            assert!(!answer.contains("server-detail") && !answer.contains("127.0.0.1"));
        }
        assert_eq!(foreign.seen(), Vec::new());
    }

    #[test]
    fn connection_tests_are_rate_limited() {
        let (_dir, shared, addr) = start();
        for _ in 0..CALDAV_TESTS_PER_MINUTE {
            assert_eq!(test(addr, &serde_json::json!({"account": "none"})).0, 422);
        }
        let (status, answer) = test(addr, &serde_json::json!({"account": "none"}));
        assert_eq!(status, 429, "{answer}");

        let now = Instant::now();
        let shared2 = Shared::new(
            shared.config_dir.clone(),
            shared.secrets_dir.clone(),
            shared.data_dir.clone(),
        );
        for _ in 0..CALDAV_TESTS_PER_MINUTE {
            assert!(shared2.allow_test(now));
        }
        assert!(!shared2.allow_test(now + Duration::from_secs(59)));
        assert!(shared2.allow_test(now + TEST_WINDOW));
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
    fn categories_are_distinct_without_regard_to_case_and_leave_out_recupero() {
        // Arrange
        let todo = vec!["Projekte".to_owned(), " Anrufe ".to_owned()];
        let event = vec![
            "ANRUFE".to_owned(),
            "Recupero".to_owned(),
            "ärger".to_owned(),
            String::new(),
        ];
        let block = vec!["RECUPERO".to_owned()];
        let other = vec!["Ärger".to_owned(), "besprechung".to_owned()];

        // Act
        let found = categories([
            todo.as_slice(),
            event.as_slice(),
            block.as_slice(),
            other.as_slice(),
        ]);

        // Assert
        assert_eq!(
            found.categories,
            ["Anrufe", "besprechung", "Projekte", "ärger"]
        );
        assert_eq!(categories([]).categories, Vec::<String>::new());
    }

    #[test]
    fn serves_the_categories_once_read() {
        // Arrange
        let (_dir, shared, addr) = start();
        let unread = call(addr, "GET", "/v1/categories", "").0;
        let found = vec!["Kunde".to_owned(), "Anrufe".to_owned()];

        // Act
        shared.set_categories([found.as_slice()]);
        let (status, body) = call(addr, "GET", "/v1/categories", "");

        // Assert
        assert_eq!(unread, 503);
        assert_eq!(status, 200, "{body}");
        let answer: Categories = serde_json::from_str(&body).unwrap();
        assert_eq!(answer.categories, ["Anrufe", "Kunde"]);
        assert_eq!(call(addr, "POST", "/v1/categories", "").0, 405);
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
    fn a_handler_error_makes_a_log_line() {
        let failed = error(502, "cannot write the to-do: PUT: HTTP 500");
        assert_eq!(
            failure_line("PUT", "/v1/tasks/a/controls", &failed).as_deref(),
            Some(
                "error: API PUT /v1/tasks/a/controls answered 502: cannot write the to-do: PUT: HTTP 500"
            )
        );
        assert_eq!(failure_line("GET", "/v1/plan", &error(404, "x")), None);
    }

    #[test]
    fn a_failed_delete_of_a_preview_calendar_can_be_repeated() {
        // Arrange: the server refuses the first delete.
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let server = TestServer::start(move |_| {
            Reply::status(
                if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    500
                } else {
                    204
                },
            )
        });
        let (dir, shared, addr) = start();
        std::fs::write(dir.path().join("pw"), password()).unwrap();
        lock(&shared.previews).push(TempCalendar {
            id: "ff".to_owned(),
            account: serde_json::from_value(account("home", &server.url(), "pw")).unwrap(),
            path: "/cal/u/recupero-preview-ff/".to_owned(),
            expires: Instant::now() + Duration::from_hours(1),
        });

        // Act
        let (first, answer) = call(addr, "DELETE", "/v1/preview/ff", "");
        let (second, _) = call(addr, "DELETE", "/v1/preview/ff", "");

        // Assert
        assert_eq!((first, second), (502, 204), "{answer}");
        assert!(answer.contains("HTTP 500"), "{answer}");
        assert_eq!(call(addr, "DELETE", "/v1/preview/ff", "").0, 404);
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

    /// As Baïkal: the calendars `/cal/admin-*/` were created on its
    /// administration page, so every request with `<c:expand>` on them
    /// fails; `/cal/gone-*/` do not exist. Each calendar holds one event,
    /// tomorrow at 09:00 UTC, whose `SUMMARY` is the calendar's name.
    fn baikal_with_admin_calendars(expected: String) -> TestServer {
        let tomorrow = Timestamp::now()
            .checked_add(jiff::SignedDuration::from_hours(24))
            .unwrap()
            .strftime("%Y%m%d")
            .to_string();
        TestServer::start(move |seen| {
            if seen.authorization.as_deref() != Some(expected.as_str()) {
                return Reply::status(401);
            }
            let path = seen.path.as_str();
            let Some(name) = path.strip_prefix("/cal/").and_then(|p| p.strip_suffix('/')) else {
                return Reply::status(404);
            };
            if name.starts_with("gone-") {
                return Reply::status(404);
            }
            if seen.method == "PROPFIND" {
                return Reply::multistatus(&format!(
                    r#"<d:response><d:href>{path}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                ));
            }
            if name.starts_with("admin-") && seen.body.contains("<c:expand") {
                return Reply::status(500);
            }
            let href = format!("{path}event.ics");
            if seen.body.contains("calendar-multiget") && !seen.body.contains(&href) {
                return Reply::multistatus("");
            }
            Reply::multistatus(&format!(
                "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>\"1\"</d:getetag><c:calendar-data>BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{name}\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:{tomorrow}T090000Z\r\nDTEND:{tomorrow}T100000Z\r\nSUMMARY:{name}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
            ))
        })
    }

    fn preview_of_calendars(addr: SocketAddr, url: &str, names: &[&str]) -> PlanView {
        let calendars: Vec<serde_json::Value> = names
            .iter()
            .map(|name| {
                serde_json::json!({
                    "id": name,
                    "account": "home",
                    "collection": format!("/cal/{name}/"),
                    "role": "busy",
                })
            })
            .collect();
        let body = serde_json::json!({"instance": {
            "schema_version": 3,
            "timezone": "UTC",
            "accounts": [account("home", url, "home_pw")],
            "calendars": calendars,
        }});
        let (status, answer) = call(addr, "POST", "/v1/preview", &body.to_string());
        assert_eq!(status, 200, "{answer}");
        serde_json::from_str(&answer).unwrap()
    }

    #[test]
    fn preview_shows_calendars_the_server_cannot_expand_without_failing_them() {
        // Arrange
        let secret = password();
        let (dir, _shared, addr) = start();
        let server = baikal_with_admin_calendars(basic("u", &secret));
        save(
            &dir,
            &serde_json::json!([account("home", &server.url(), "home_pw")]),
            &[("home_pw", &secret)],
        );

        // Act
        let view = preview_of_calendars(addr, &server.url(), &["admin-a", "admin-b", "plain"]);

        // Assert
        assert_eq!(view.errors, Vec::<String>::new());
        let mut busy: Vec<(&str, Option<&str>)> = view
            .busy
            .iter()
            .map(|b| (b.calendar.as_str(), b.title.as_deref()))
            .collect();
        busy.sort_unstable();
        assert_eq!(
            busy,
            [
                ("admin-a", Some("admin-a")),
                ("admin-b", Some("admin-b")),
                ("plain", Some("plain")),
            ]
        );
        assert!(
            server
                .seen()
                .iter()
                .any(|s| s.path == "/cal/admin-a/" && s.body.contains("calendar-multiget")),
            "read without expansion"
        );
    }

    #[test]
    fn preview_names_the_calendars_that_failed() {
        // Arrange
        let secret = password();
        let (dir, _shared, addr) = start();
        let server = baikal_with_admin_calendars(basic("u", &secret));
        save(
            &dir,
            &serde_json::json!([account("home", &server.url(), "home_pw")]),
            &[("home_pw", &secret)],
        );

        // Act
        let one = preview_of_calendars(addr, &server.url(), &["admin-a", "gone-a"]);
        let two = preview_of_calendars(addr, &server.url(), &["admin-a", "gone-a", "gone-b"]);

        // Assert
        assert_eq!(one.errors.len(), 1, "{:?}", one.errors);
        assert!(
            one.errors[0].starts_with("calendar \"gone-a\": "),
            "{:?}",
            one.errors
        );
        assert_eq!(two.errors, ["2 calendars failed: \"gone-a\", \"gone-b\""]);
        assert_eq!(two.busy.len(), 1, "{:?}", two.busy);
    }

    /// Like [`call`], with the header lines `headers` added.
    fn call_headers(
        addr: SocketAddr,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let mut lines = format!("Authorization: Bearer {KEY}\r\n");
        for (name, value) in headers {
            lines.push_str(name);
            lines.push_str(": ");
            lines.push_str(value);
            lines.push_str("\r\n");
        }
        let (status, _, body) = call_with(addr, &lines, method, path, body);
        (status, body)
    }

    const TODO: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//App//EN\r\nBEGIN:VTODO\r\n\
        UID:t@1\r\nSUMMARY:Tax return\r\nX-OTHER-APP;X-P=\"a:b\":keep me\r\n\
        DESCRIPTION:A long description that an app folded over more than one\r\n  line\r\n\
        X-RECUPERO-SPLIT:TRUE\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
        END:VTODO\r\nEND:VCALENDAR\r\n";

    /// A to-do on a server that keeps one object and counts its versions
    /// in its `ETag`; `None` is a server that sends no `ETag`.
    fn todo_server(etags: bool) -> (TestServer, Arc<Mutex<(String, u32)>>) {
        let state = Arc::new(Mutex::new((TODO.to_owned(), 1)));
        let held = Arc::clone(&state);
        let server = TestServer::start(move |seen| {
            let mut state = held.lock().unwrap();
            let etag = |n: u32| vec![("ETag".to_owned(), format!("\"v{n}\""))];
            match seen.method.as_str() {
                "GET" => Reply {
                    status: 200,
                    headers: if etags { etag(state.1) } else { Vec::new() },
                    body: state.0.clone(),
                },
                "PUT" => {
                    state.0.clone_from(&seen.body);
                    state.1 += 1;
                    Reply {
                        status: 204,
                        headers: etag(state.1),
                        body: String::new(),
                    }
                }
                _ => Reply::status(405),
            }
        });
        (server, state)
    }

    /// The API with a snapshot of the one to-do of `server`.
    fn start_with_todo(server: &TestServer) -> (tempfile::TempDir, Arc<Shared>, SocketAddr) {
        let (dir, shared, addr) = start();
        std::fs::write(dir.path().join("pw"), "secret\n").unwrap();
        let instance = parse(
            serde_json::json!({
                "schema_version": 2, "timezone": "UTC",
                "accounts": [account("acc", &server.url(), "pw")],
                "task_sources": [{"id": "todos", "account": "acc", "collection": "/calendars/u/tasks/"}],
                "planning": {"contexts": [
                    {"id": "work", "default": true,
                     "hours": {"mon": {"windows": [{"start": "08:00", "end": "18:00"}]}}}
                ]}
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let task = parse_task("/calendars/u/tasks/t.ics", Some("\"v1\""), TODO)
            .unwrap()
            .unwrap();
        *lock(&shared.tasks) = Some(Snapshot {
            instance,
            tasks: vec![("todos".to_owned(), task)],
        });
        (dir, shared, addr)
    }

    const CONTROLS: &str = "/v1/tasks/t%401/controls";

    #[test]
    fn lists_the_open_to_dos_with_their_controls() {
        let (_dir, _shared, addr) = start();
        assert_eq!(call(addr, "GET", "/v1/tasks", "").0, 503);
        let (server, _) = todo_server(true);
        let (_dir, _shared, addr) = start_with_todo(&server);
        let (status, body) = call(addr, "GET", "/v1/tasks", "");
        assert_eq!(status, 200, "{body}");
        let list: TaskList = serde_json::from_str(&body).unwrap();
        assert_eq!(list.tasks.len(), 1);
        assert_eq!(list.tasks[0].uid, "t@1");
        assert_eq!(list.tasks[0].etag.as_deref(), Some("\"v1\""));
        assert_eq!(list.tasks[0].controls.split, Some(SplitMode::Allowed));
        assert_eq!(call(addr, "POST", "/v1/tasks", "").0, 405);
        assert!(server.seen().is_empty(), "listing reads from memory");
    }

    #[test]
    fn changes_only_the_controls_asked_for_and_wakes_the_worker() {
        let (server, state) = todo_server(true);
        let (_dir, shared, addr) = start_with_todo(&server);
        let woken = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&woken);
        shared.set_waker(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let body = r#"{"exclude": true, "split": null, "context": "work"}"#;
        let (status, answer) = call_headers(addr, "PUT", CONTROLS, &[("If-Match", "\"v1\"")], body);
        assert_eq!(status, 200, "{answer}");
        let entry: TaskEntry = serde_json::from_str(&answer).unwrap();
        assert_eq!(entry.etag.as_deref(), Some("\"v2\""));
        assert_eq!(entry.controls.exclude, Some(true));
        assert_eq!(entry.controls.split, None);
        assert!(entry.effective.excluded);
        assert_eq!(woken.load(Ordering::SeqCst), 1);

        let written = state.lock().unwrap().0.clone();
        let stamp = written
            .lines()
            .find(|l| l.starts_with("LAST-MODIFIED:"))
            .unwrap()
            .to_owned();
        let expected = TODO
            .replace("X-RECUPERO-SPLIT:TRUE\r\n", "")
            .replace(
                "END:VALARM\r\nEND:VTODO",
                &format!(
                    "END:VALARM\r\nX-RECUPERO-EXCLUDE:TRUE\r\nX-RECUPERO-CONTEXT:work\r\n{stamp}\r\nEND:VTODO"
                ),
            );
        assert_eq!(written, expected);
        // The snapshot holds the change, so the next request sees it.
        let list: TaskList = serde_json::from_str(&call(addr, "GET", "/v1/tasks", "").1).unwrap();
        assert_eq!(list.tasks[0].etag.as_deref(), Some("\"v2\""));
        let methods: Vec<String> = server.seen().into_iter().map(|s| s.method).collect();
        assert_eq!(methods, ["GET", "PUT"]);
    }

    #[test]
    fn always_split_is_written_and_read_back() {
        let (server, state) = todo_server(true);
        let (_dir, _shared, addr) = start_with_todo(&server);
        let put = |body: &str| call_headers(addr, "PUT", CONTROLS, &[("If-Match", "\"v1\"")], body);

        let refused = put(r#"{"split": "sometimes"}"#);
        let (status, answer) = put(r#"{"split": "always"}"#);

        assert!((400..500).contains(&refused.0), "{}", refused.1);
        assert_eq!(status, 200, "{answer}");
        let entry: TaskEntry = serde_json::from_str(&answer).unwrap();
        assert_eq!(entry.controls.split, Some(SplitMode::Always));
        assert_eq!(entry.effective.split, SplitMode::Always);
        let written = state.lock().unwrap().0.clone();
        assert!(
            written.contains("\r\nX-RECUPERO-SPLIT:ALWAYS\r\n"),
            "{written}"
        );
    }

    #[test]
    fn an_estimate_is_written_read_back_and_removed() {
        let (server, state) = todo_server(true);
        let (_dir, _shared, addr) = start_with_todo(&server);
        let (status, answer) = call_headers(
            addr,
            "PUT",
            CONTROLS,
            &[("If-Match", "\"v1\"")],
            r#"{"estimate_minutes": 150}"#,
        );
        assert_eq!(status, 200, "{answer}");
        let entry: TaskEntry = serde_json::from_str(&answer).unwrap();
        assert_eq!(entry.controls.estimate_minutes, Some(150));
        assert_eq!(entry.effective.estimate_minutes, 150);
        assert_eq!(
            entry.effective.estimate_source,
            recupero_config::api::EstimateOrigin::Recupero
        );
        assert!(
            state
                .lock()
                .unwrap()
                .0
                .contains("\r\nX-RECUPERO-ESTIMATE:PT2H30M\r\n")
        );

        let (status, answer) = call_headers(
            addr,
            "PUT",
            CONTROLS,
            &[("If-Match", "\"v2\"")],
            r#"{"estimate_minutes": null}"#,
        );
        assert_eq!(status, 200, "{answer}");
        let entry: TaskEntry = serde_json::from_str(&answer).unwrap();
        assert_eq!(entry.controls.estimate_minutes, None);
        assert_eq!(
            entry.effective.estimate_source,
            recupero_config::api::EstimateOrigin::Default
        );
        assert!(!state.lock().unwrap().0.contains("X-RECUPERO-ESTIMATE"));
    }

    #[test]
    fn a_change_needs_the_current_etag_and_valid_values() {
        let (server, state) = todo_server(true);
        let (_dir, _shared, addr) = start_with_todo(&server);
        let put = |headers: &[(&str, &str)], path: &str, body: &str| {
            call_headers(addr, "PUT", path, headers, body).0
        };
        let current = [("If-Match", "\"v1\"")];
        assert_eq!(put(&[], CONTROLS, "{}"), 428);
        assert_eq!(put(&[("If-Match", "\"v0\"")], CONTROLS, "{}"), 409);
        assert_eq!(put(&current, CONTROLS, r#"{"context": "nope"}"#), 400);
        assert_eq!(put(&current, CONTROLS, r#"{"summary": "x"}"#), 400);
        assert_eq!(put(&current, "/v1/tasks/nope/controls", "{}"), 404);
        assert_eq!(put(&current, "/v1/tasks/t%4/controls", "{}"), 400);
        assert_eq!(call(addr, "GET", CONTROLS, "").0, 405);
        assert_eq!(state.lock().unwrap().1, 1, "nothing written");
        // Nothing to change: answered without a write.
        assert_eq!(put(&current, CONTROLS, "{}"), 200);
        assert_eq!(state.lock().unwrap().1, 1, "nothing written");
    }

    #[test]
    fn a_to_do_without_an_etag_is_not_changed() {
        let (server, state) = todo_server(false);
        let (_dir, _shared, addr) = start_with_todo(&server);
        let (status, _) = call_headers(
            addr,
            "PUT",
            CONTROLS,
            &[("If-Match", "\"v1\"")],
            r#"{"exclude": true}"#,
        );
        assert_eq!(status, 502);
        assert_eq!(state.lock().unwrap().1, 1);
    }

    #[test]
    fn changes_of_controls_are_rate_limited() {
        let (server, _) = todo_server(true);
        let (_dir, _shared, addr) = start_with_todo(&server);
        for _ in 0..CONTROL_CHANGES_PER_MINUTE {
            let status = call_headers(addr, "PUT", CONTROLS, &[("If-Match", "\"v0\"")], "{}").0;
            assert_eq!(status, 409);
        }
        let status = call_headers(addr, "PUT", CONTROLS, &[("If-Match", "\"v0\"")], "{}").0;
        assert_eq!(status, 429);
    }

    const BLOCKS: &str = "/calendars/u/blocks/";

    /// A target calendar that deletes every block but `stale`, which was
    /// changed meanwhile (412).
    fn blocks_server() -> TestServer {
        TestServer::start(|seen| match seen.method.as_str() {
            "DELETE" if seen.path.ends_with("stale.ics") => Reply::status(412),
            "DELETE" => Reply::status(204),
            _ => Reply::status(405),
        })
    }

    fn ledger_block(uid: &str, task: &str, start: Timestamp, end: Timestamp) -> LedgerBlock {
        LedgerBlock {
            uid: uid.to_owned(),
            href: format!("{BLOCKS}{uid}.ics"),
            etag: Some("\"b1\"".to_owned()),
            task: task.to_owned(),
            item: None,
            start,
            end,
            fixed: false,
            sequence: 0,
            hash: String::new(),
            written: None,
            travel: None,
            source: None,
            run: None,
        }
    }

    /// The API with the to-do `t@1`, a target calendar on `server` and a
    /// ledger with one past, one running and one future block of the to-do
    /// and a past block of another one.
    fn start_with_blocks(
        server: &TestServer,
        dry_run: bool,
    ) -> (tempfile::TempDir, Arc<Shared>, SocketAddr, Arc<AtomicU64>) {
        let (dir, shared, addr) = start();
        std::fs::write(dir.path().join("pw"), "secret\n").unwrap();
        let instance = parse(
            serde_json::json!({
                "schema_version": 2, "timezone": "UTC",
                "accounts": [account("acc", &server.url(), "pw")],
                "task_sources": [{"id": "todos", "account": "acc", "collection": "/calendars/u/tasks/"}],
                "calendars": [{"id": "blocks", "account": "acc", "collection": BLOCKS, "role": "target"}],
                "writing": {"dry_run": dry_run}
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let task = parse_task("/calendars/u/tasks/t.ics", Some("\"v1\""), TODO)
            .unwrap()
            .unwrap();
        *lock(&shared.tasks) = Some(Snapshot {
            instance,
            tasks: vec![("todos".to_owned(), task)],
        });
        let now = Timestamp::now();
        let hours = |h: i64| now.checked_add(SignedDuration::from_hours(h)).unwrap();
        let mut ledger = Ledger::new("acc", BLOCKS);
        ledger.blocks = vec![
            ledger_block("recupero-past", "t@1", hours(-26), hours(-25)),
            ledger_block("recupero-running", "t@1", hours(-1), hours(1)),
            ledger_block("recupero-future", "t@1", hours(25), hours(26)),
            ledger_block("recupero-other", "other", hours(-26), hours(-25)),
            ledger_block("stale", "t@2", hours(30), hours(31)),
        ];
        shared.set_ledger(Some(&ledger));
        let woken = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&woken);
        shared.set_waker(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        (dir, shared, addr, woken)
    }

    fn deleted_paths(server: &TestServer) -> Vec<String> {
        server
            .seen()
            .into_iter()
            .filter(|s| s.method == "DELETE")
            .map(|s| s.path)
            .collect()
    }

    #[test]
    fn lists_the_blocks_of_each_to_do() {
        let server = blocks_server();
        let (_dir, _shared, addr, _) = start_with_blocks(&server, false);
        let list: TaskList = serde_json::from_str(&call(addr, "GET", "/v1/tasks", "").1).unwrap();
        let uids: Vec<&str> = list.tasks[0]
            .blocks
            .iter()
            .map(|b| b.uid.as_str())
            .collect();
        assert_eq!(
            uids,
            ["recupero-past", "recupero-running", "recupero-future"]
        );
    }

    #[test]
    fn reschedules_a_block_by_deleting_it_and_wakes_the_worker() {
        let server = blocks_server();
        let (_dir, shared, addr, woken) = start_with_blocks(&server, false);

        let (status, answer) = call(addr, "DELETE", "/v1/blocks/recupero-past", "");

        assert_eq!(status, 204, "{answer}");
        assert_eq!(
            deleted_paths(&server),
            [format!("{BLOCKS}recupero-past.ics")]
        );
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        assert_eq!(
            shared.take_gone(),
            BTreeSet::from([format!("{BLOCKS}recupero-past.ics")])
        );
        assert_eq!(shared.take_gone(), BTreeSet::new());
    }

    #[test]
    fn an_unknown_or_changed_block_is_not_deleted() {
        let server = blocks_server();
        let (_dir, shared, addr, woken) = start_with_blocks(&server, false);

        assert_eq!(call(addr, "DELETE", "/v1/blocks/nope", "").0, 404);
        assert_eq!(call(addr, "DELETE", "/v1/blocks/stale", "").0, 409);
        assert_eq!(call(addr, "GET", "/v1/blocks/stale", "").0, 405);
        assert_eq!(call(addr, "DELETE", "/v1/blocks/%zz", "").0, 400);

        assert_eq!(woken.load(Ordering::SeqCst), 0);
        assert_eq!(shared.take_gone(), BTreeSet::new());
    }

    #[test]
    fn resetting_a_to_do_deletes_its_blocks_that_have_begun() {
        let server = blocks_server();
        let (_dir, shared, addr, woken) = start_with_blocks(&server, false);

        let (status, answer) = call(addr, "POST", "/v1/tasks/t%401/reset", "");

        assert_eq!(status, 200, "{answer}");
        let deleted: BlocksDeleted = serde_json::from_str(&answer).unwrap();
        assert_eq!(deleted.deleted, 2);
        let past = format!("{BLOCKS}recupero-past.ics");
        let running = format!("{BLOCKS}recupero-running.ics");
        assert_eq!(deleted_paths(&server), [past.clone(), running.clone()]);
        assert_eq!(shared.take_gone(), BTreeSet::from([past, running]));
        assert_eq!(woken.load(Ordering::SeqCst), 1);

        assert_eq!(call(addr, "POST", "/v1/tasks/other/reset", "").0, 404);
        assert_eq!(call(addr, "GET", "/v1/tasks/t%401/reset", "").0, 405);
    }

    #[test]
    fn nothing_is_deleted_in_a_dry_run() {
        let server = blocks_server();
        let (_dir, _shared, addr, _) = start_with_blocks(&server, true);

        assert_eq!(call(addr, "DELETE", "/v1/blocks/recupero-past", "").0, 409);
        assert_eq!(call(addr, "POST", "/v1/tasks/t%401/reset", "").0, 409);

        assert_eq!(deleted_paths(&server), Vec::<String>::new());
    }

    /// Changes the controls of a to-do of its own in the sandbox (any
    /// scenario): reads it with the worker's sync, changes it through the
    /// API, checks what the server holds, and that a change by someone else
    /// in between is refused. Changes the sandbox's data.
    #[cfg(feature = "sandbox-tests")]
    #[test]
    fn changes_controls_in_the_sandbox() {
        use recupero_caldav::{Client, Condition};

        use crate::health::Heartbeat;

        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let required =
            |name: &str| env(name).unwrap_or_else(|| panic!("{name} is not set; see README"));
        let url = required("RECUPERO_SANDBOX_URL");
        let user = required("RECUPERO_SANDBOX_USER");
        let password = required("RECUPERO_SANDBOX_PASSWORD");
        let (dir, shared, addr) = start();
        std::fs::write(dir.path().join("pw"), &password).unwrap();
        let base = url.trim_end_matches('/');
        let rest = base.split_once("://").map_or(base, |(_, r)| r);
        let root = rest.find('/').map_or("", |i| &rest[i..]);
        let tasks_path = format!("{root}/calendars/{user}/tasks/");
        let instance = parse(
            serde_json::json!({
                "schema_version": 2, "timezone": "Europe/Berlin",
                "accounts": [{"id": "sandbox", "type": "caldav", "url": url,
                              "username": user, "password": {"secret_file": "pw"}}],
                "task_sources": [{"id": "tasks", "account": "sandbox", "collection": tasks_path}],
                "planning": {
                    "contexts": [
                        {"id": "work", "default": true,
                         "hours": {"mon": {"windows": [{"start": "08:00", "end": "18:00"}]}}},
                        {"id": "home",
                         "hours": {"sat": {"windows": [{"start": "10:00", "end": "16:00"}]}}}
                    ]
                }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();

        let uid = "recupero-controls@test";
        let href = format!("{tasks_path}recupero-controls.ics");
        let original = TODO.replace("UID:t@1", &format!("UID:{uid}"));
        let agent = recupero_caldav::agent();
        let client = Client::new(&agent, &url, &user, &password).unwrap();
        match client.etag(&href).unwrap() {
            Some(etag) => client.put(&href, &original, Condition::Matches(&etag)),
            None => client.put(&href, &original, Condition::Absent),
        }
        .unwrap();

        let heartbeat = Heartbeat::new(std::time::Duration::from_secs(60));
        let mut syncer = crate::sync::Syncer::new(dir.path());
        let sync = syncer.run(&instance, &heartbeat);
        assert_eq!(sync.error, None, "{sync:?}");
        shared.take_tasks(&instance, &syncer);
        let list: TaskList = serde_json::from_str(&call(addr, "GET", "/v1/tasks", "").1).unwrap();
        let entry = list.tasks.iter().find(|t| t.uid == uid).unwrap();
        let etag = entry.etag.clone().unwrap();
        assert_eq!(entry.controls.split, Some(SplitMode::Allowed));

        let path = "/v1/tasks/recupero-controls%40test/controls";
        let body = r#"{"context": "home", "split": null, "min_part_minutes": 45, "estimate_minutes": 150, "window": {"start": "09:00", "end": "12:00"}}"#;
        let (status, answer) = call_headers(addr, "PUT", path, &[("If-Match", &etag)], body);
        assert_eq!(status, 200, "{answer}");
        let changed: TaskEntry = serde_json::from_str(&answer).unwrap();
        assert_eq!(changed.effective.context, "home");
        assert_ne!(changed.etag.as_deref(), Some(etag.as_str()));

        let stored = client.get(&href).unwrap().unwrap();
        let data = stored.data.replace("\r\n ", "");
        for kept in [
            "SUMMARY:Tax return",
            "X-OTHER-APP;X-P=\"a:b\":keep me",
            "TRIGGER:-PT15M",
            "X-RECUPERO-CONTEXT:home",
            "X-RECUPERO-MIN-PART:PT45M",
            "X-RECUPERO-ESTIMATE:PT2H30M",
            "X-RECUPERO-WINDOW:0900-1200",
            "LAST-MODIFIED:",
        ] {
            assert!(data.contains(kept), "{kept} in {data}");
        }
        assert!(!data.contains("X-RECUPERO-SPLIT"), "{data}");

        // Someone else changes the to-do: the old ETag no longer works.
        let theirs = stored
            .data
            .replace("SUMMARY:Tax return", "SUMMARY:Tax return 2026");
        client
            .put(
                &href,
                &theirs,
                Condition::Matches(stored.etag.as_deref().unwrap()),
            )
            .unwrap();
        let stale = changed.etag.unwrap();
        let (status, answer) = call_headers(
            addr,
            "PUT",
            path,
            &[("If-Match", &stale)],
            r#"{"exclude": true}"#,
        );
        assert_eq!(status, 409, "{answer}");
        let now = client.get(&href).unwrap().unwrap();
        assert!(!now.data.contains("X-RECUPERO-EXCLUDE"), "nothing written");

        let etag = client.etag(&href).unwrap().unwrap();
        client.delete(&href, &etag).unwrap();
    }
}

#[cfg(test)]
mod preview_tests;
