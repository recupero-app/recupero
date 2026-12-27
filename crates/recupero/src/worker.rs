//! The worker: keeps the configuration current and reports its state.
//!
//! The worker loads `instance.json`, reloads it when it changes, keeps the
//! last valid configuration if a new one is rejected, and watches the task
//! sources and calendars for changes (see [`crate::watchdog`]). After a
//! change it plans the open tasks into free time, writes the blocks to the
//! target calendar (`plan.json` and `blocks.json` in the data directory)
//! and writes `status.json`.

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use notify::{RecursiveMode, Watcher};
use recupero_config::{
    Changes, ConfigDiff, ConfigErrorInfo, ConfigState, ConfigStatus, INSTANCE_FILE_NAME, Instance,
    PlanStatus, STATUS_FILE_NAME, STATUS_SCHEMA_VERSION, Status, SyncStatus, WorkerInfo,
    content_hash, diff, parse, write_atomic,
};

use crate::api::{self, Shared};
use crate::api_key;
use crate::health::{self, Heartbeat};
use crate::ntfy::Notifier;
use crate::redact::{self, log};
use crate::schedule::{Scheduler, in_working_hours, settings};
use crate::sync::Syncer;
use crate::watchdog::Watch;

/// How long the directory must be quiet before a change is acted on.
const DEBOUNCE: Duration = Duration::from_millis(500);
/// How long no further to-do may be changed through the API before the
/// changes are acted on: long enough for several sent at once.
const EDIT_DEBOUNCE: Duration = Duration::from_millis(200);
/// Upper bound for waiting on a quiet directory.
const DEBOUNCE_LIMIT: Duration = Duration::from_secs(5);
/// How long stopping may wait for what is under way, such as a request the
/// server does not answer: less than the ten seconds `docker stop` allows.
const STOP_LIMIT: Duration = Duration::from_secs(8);

pub struct Options {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub status_dir: PathBuf,
    pub secrets_dir: PathBuf,
    pub poll_interval: Duration,
    pub health_addr: SocketAddr,
    /// Address of the internal API for the configuration UI; `None`: off.
    pub api_addr: Option<SocketAddr>,
    /// The API's key; made if it is missing and the API is on.
    pub api_key_file: PathBuf,
}

enum Message {
    Changed,
    /// A to-do was changed through the API.
    Edited,
    Shutdown,
}

#[expect(
    clippy::too_many_lines,
    reason = "the worker's main loop, best read in one piece"
)]
pub fn run(options: &Options) -> Result<(), String> {
    log!(
        "recupero worker {} starting (config: {}, data: {}, status: {})",
        recupero_config::VERSION,
        options.config_dir.display(),
        options.data_dir.display(),
        options.status_dir.display(),
    );

    // Healthy as long as the loop has run within three poll intervals.
    let heartbeat = Heartbeat::new(options.poll_interval * 3);
    let addr = health::serve(options.health_addr, heartbeat.clone())
        .map_err(|e| format!("cannot listen on {}: {e}", options.health_addr))?;
    log!("health check listening on http://{addr}/healthz");

    let shared = start_api(options)?;

    let (tx, rx) = mpsc::channel();
    {
        let tx = tx.clone();
        let heartbeat = heartbeat.clone();
        ctrlc::set_handler(move || {
            // Seen between two writes; the message ends the waiting.
            heartbeat.stop();
            let _ = tx.send(Message::Shutdown);
            // Still running after that means a request hangs. The ledger is
            // saved after each write, so ending here loses no more than
            // being killed would.
            thread::sleep(STOP_LIMIT);
            log!("recupero worker stopping: what was under way did not end in time");
            std::process::exit(0);
        })
        .map_err(|e| format!("cannot install signal handler: {e}"))?;
    }
    {
        let tx = tx.clone();
        shared.set_waker(move || {
            let _ = tx.send(Message::Edited);
        });
    }

    // File events make reloads prompt; the poll below is what guarantees
    // them, as events do not arrive on every file system.
    let _watcher = match watch(&options.config_dir, tx) {
        Ok(watcher) => Some(watcher),
        Err(error) => {
            log!(
                "warning: cannot watch {}: {error}; checking every {} s instead",
                options.config_dir.display(),
                options.poll_interval.as_secs()
            );
            None
        }
    };

    let mut loader = Loader::new(
        &options.config_dir,
        &options.status_dir,
        &options.secrets_dir,
    );
    loader.shared = Some(Arc::clone(&shared));
    loader.check();
    let mut syncer = Syncer::new(&options.secrets_dir);
    let mut scheduler = Scheduler::new(&options.secrets_dir, &options.data_dir);
    scheduler.attend(&heartbeat);
    let mut notifier = Notifier::new(&options.secrets_dir, &options.data_dir);
    let mut watch = Watch::default();
    let mut tasks_seen: Option<u64> = None;
    let mut swept = false;

    loop {
        heartbeat.beat();
        if !swept && let Some(active) = &loader.active {
            swept = true;
            sweep_previews(&shared, active.instance.clone());
        }
        // Check the task sources and calendars for changes and plan when
        // due. A failed read is recorded in the status and tried again at
        // the next check; planning goes on with what is known.
        if let Some(instance) = loader.active.as_ref().map(|a| a.instance.clone()) {
            let generation = loader.generation;
            if watch.poll_due(generation, Instant::now()) {
                let status = syncer.run(&instance, &heartbeat);
                let tasks = syncer.fingerprint();
                let tasks_changed = tasks_seen.replace(tasks) != Some(tasks);
                scheduler.forget(shared.take_gone());
                let calendars_changed = scheduler.poll(&instance, Timestamp::now(), &heartbeat);
                if heartbeat.stopping() {
                    break;
                }
                let calendars = scheduler.calendar_error();
                notifier.read(&instance, status.error.as_deref(), calendars.as_deref());
                shared.take_categories(&syncer, &scheduler);
                shared.take_tasks(&instance, &syncer);
                let working = in_working_hours(&settings(&instance), Timestamp::now());
                watch.polled(
                    tasks_changed || calendars_changed,
                    Instant::now(),
                    &instance.sync,
                    working,
                );
                let error_changed = loader.sync.as_ref().map(|s| &s.error) != Some(&status.error);
                loader.sync = Some(status);
                if error_changed {
                    loader.write_status();
                } else if let Some(shared) = &loader.shared {
                    shared.set_status(loader.status());
                }
            }
            if watch.plan_due(generation, Instant::now(), &instance.sync) {
                let (status, _) = scheduler.plan(
                    &instance,
                    &syncer.tasks(),
                    &syncer.unread(),
                    Timestamp::now(),
                );
                let retry = status.writes.as_ref().is_some_and(|w| w.conflicts > 0);
                shared.set_view(scheduler.view(), loader.sync.as_ref());
                let write_error = status.writes.as_ref().and_then(|w| w.error.as_deref());
                notifier.planned(&instance, scheduler.view(), write_error);
                shared.set_ledger(scheduler.ledger());
                loader.plan = Some(status);
                loader.write_status();
                watch.planned(generation, Instant::now(), retry, &instance.sync);
            }
        }
        if heartbeat.stopping() {
            break;
        }

        let wait = if loader.active.is_some() {
            watch.wait(Instant::now(), options.poll_interval)
        } else {
            options.poll_interval
        };
        let instance = loader.active.as_ref().map(|a| &a.instance);
        let wait = notifier.wait(instance, scheduler.view(), wait);
        if !receive(&rx, wait, &mut watch, &mut loader) {
            break;
        }
    }
    shared.expire_previews(true);
    log!("recupero worker stopping");
    Ok(())
}

/// Waits up to `wait` for a message and acts on it and all that follow it
/// closely, so that they lead to one cycle. Returns `false` on shutdown.
fn receive(rx: &Receiver<Message>, wait: Duration, watch: &mut Watch, loader: &mut Loader) -> bool {
    let first = match rx.recv_timeout(wait) {
        Ok(message) => message,
        Err(RecvTimeoutError::Timeout) => {
            loader.check();
            return true;
        }
        Err(RecvTimeoutError::Disconnected) => return false,
    };
    let Some(news) = settle(rx, first) else {
        return false;
    };
    if news.edited {
        watch.edited(Instant::now());
    }
    if news.changed {
        loader.check();
    }
    true
}

/// Preview calendars of a run that was killed are not known to this one:
/// deletes them, in the background.
fn sweep_previews(shared: &Arc<Shared>, instance: Instance) {
    let shared = Arc::clone(shared);
    let spawned = std::thread::Builder::new()
        .name("preview-sweep".into())
        .spawn(move || shared.sweep_previews(&instance));
    if let Err(error) = spawned {
        log!("warning: cannot look for preview calendars left behind: {error}");
    }
}

/// Starts the internal API, if it is on, with its key.
fn start_api(options: &Options) -> Result<Arc<Shared>, String> {
    let shared = Shared::new(
        options.config_dir.clone(),
        options.secrets_dir.clone(),
        options.data_dir.clone(),
    );
    if let Some(addr) = options.api_addr {
        let key = api_key::load_or_create(&options.api_key_file)?;
        let bound =
            api::serve(addr, &shared, key).map_err(|e| format!("cannot listen on {addr}: {e}"))?;
        log!(
            "internal API listening on http://{bound}{}",
            recupero_config::api::API_PREFIX
        );
    }
    Ok(shared)
}

fn watch(dir: &Path, tx: Sender<Message>) -> notify::Result<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // Reading the file causes access events; reacting to those would
        // make the worker trigger itself.
        if event.is_ok_and(|e| !e.kind.is_access()) {
            let _ = tx.send(Message::Changed);
        }
    })?;
    watcher.watch(dir, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

/// What the messages were about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct News {
    /// Something changed in the configuration directory.
    changed: bool,
    /// A to-do was changed through the API.
    edited: bool,
}

/// Takes in `first` and what follows it, until nothing arrives for
/// [`DEBOUNCE`], so that a file written in several steps is read once, or
/// for [`EDIT_DEBOUNCE`] if only to-dos were changed. `None` on shutdown.
fn settle(rx: &Receiver<Message>, first: Message) -> Option<News> {
    let deadline = Instant::now() + DEBOUNCE_LIMIT;
    let mut news = News::default();
    let mut message = first;
    loop {
        match message {
            Message::Changed => news.changed = true,
            Message::Edited => news.edited = true,
            Message::Shutdown => return None,
        }
        if Instant::now() >= deadline {
            return Some(news);
        }
        let quiet = if news.changed {
            DEBOUNCE
        } else {
            EDIT_DEBOUNCE
        };
        message = match rx.recv_timeout(quiet) {
            Ok(message) => message,
            Err(RecvTimeoutError::Timeout) => return Some(news),
            Err(RecvTimeoutError::Disconnected) => return None,
        };
    }
}

/// What the last look at `instance.json` found.
#[derive(PartialEq, Eq)]
enum Seen {
    Missing,
    Unreadable(String),
    Content(String),
}

struct Active {
    instance: Instance,
    hash: String,
    loaded_at: String,
}

/// Loads `instance.json`, holds the active configuration and keeps
/// `status.json` in line with it.
struct Loader {
    instance_path: PathBuf,
    status_path: PathBuf,
    secrets_dir: PathBuf,
    started_at: String,
    seen: Option<Seen>,
    active: Option<Active>,
    /// Counts activations, so that the task sources are read again after
    /// every change.
    generation: u64,
    last_error: Option<ConfigErrorInfo>,
    sync: Option<SyncStatus>,
    plan: Option<PlanStatus>,
    /// Where the internal API takes the status from.
    shared: Option<Arc<Shared>>,
}

impl Loader {
    fn new(config_dir: &Path, status_dir: &Path, secrets_dir: &Path) -> Self {
        Self {
            instance_path: config_dir.join(INSTANCE_FILE_NAME),
            status_path: status_dir.join(STATUS_FILE_NAME),
            secrets_dir: secrets_dir.to_owned(),
            started_at: now(),
            seen: None,
            active: None,
            generation: 0,
            last_error: None,
            sync: None,
            plan: None,
            shared: None,
        }
    }

    /// Looks at `instance.json` and acts if it differs from the last look.
    /// Does nothing otherwise, so an idle worker causes no writes.
    fn check(&mut self) {
        let (seen, bytes) = match fs::read(&self.instance_path) {
            Ok(bytes) => (Seen::Content(content_hash(&bytes)), bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Seen::Missing, Vec::new()),
            Err(e) => (Seen::Unreadable(e.to_string()), Vec::new()),
        };
        if self.seen.as_ref() == Some(&seen) {
            return;
        }

        match &seen {
            Seen::Missing => self.reject(None, None, "instance.json not found".to_owned()),
            Seen::Unreadable(error) => {
                self.reject(None, None, format!("cannot read instance.json: {error}"));
            }
            Seen::Content(hash) if self.active.as_ref().is_some_and(|a| &a.hash == hash) => {
                // The file is back to what is already running.
                log!("configuration matches the active one again");
                self.last_error = None;
            }
            Seen::Content(hash) => match parse(&bytes) {
                Ok(instance) => self.activate(instance, hash.clone()),
                Err(error) => self.reject(Some(hash.clone()), error.path, error.message),
            },
        }
        self.seen = Some(seen);
        self.write_status();
    }

    fn activate(&mut self, instance: Instance, hash: String) {
        let changes = diff(self.active.as_ref().map(|a| &a.instance), &instance);
        // First, so that this very line is masked with the new table.
        redact::set(redact::Redactor::from_instance(
            &instance,
            &self.secrets_dir,
        ));
        log!("configuration loaded ({hash}): {}", describe(&changes));
        // Only a count: the names are in status.json (config.missing_secrets),
        // so nothing that points at a secret ends up in the log.
        let missing = instance
            .secrets()
            .filter(|secret| !self.secrets_dir.join(&secret.secret_file).is_file())
            .count();
        if missing > 0 {
            log!(
                "warning: {missing} secret file(s) not found; see config.missing_secrets in status.json"
            );
        }
        self.active = Some(Active {
            instance,
            hash,
            loaded_at: now(),
        });
        self.generation += 1;
        self.last_error = None;
    }

    fn reject(&mut self, hash: Option<String>, path: Option<String>, message: String) {
        let location = path.as_deref().map_or_default(|p| format!(" at {p}"));
        let consequence = if self.active.is_some() {
            "keeping the last valid configuration"
        } else {
            "waiting for a valid configuration"
        };
        log!("warning: configuration rejected{location}: {message}; {consequence}");
        self.last_error = Some(ConfigErrorInfo {
            at: now(),
            hash,
            message,
            path,
        });
    }

    fn status(&self) -> Status {
        let state = match (&self.active, &self.last_error) {
            (None, _) => ConfigState::Missing,
            (Some(_), Some(_)) => ConfigState::Invalid,
            (Some(_), None) => ConfigState::Ok,
        };
        Status {
            schema_version: STATUS_SCHEMA_VERSION,
            updated_at: now(),
            worker: WorkerInfo {
                version: recupero_config::VERSION.to_owned(),
                started_at: self.started_at.clone(),
            },
            config: ConfigStatus {
                state,
                active_hash: self.active.as_ref().map(|a| a.hash.clone()),
                loaded_at: self.active.as_ref().map(|a| a.loaded_at.clone()),
                last_error: self.last_error.clone(),
                missing_secrets: self.missing_secrets(),
            },
            sync: self.sync.clone(),
            plan: self.plan.clone(),
        }
    }

    /// The secret files the active configuration names that are not there.
    fn missing_secrets(&self) -> Vec<String> {
        let mut missing: Vec<String> = self
            .active
            .iter()
            .flat_map(|a| a.instance.secrets())
            .map(|secret| secret.secret_file.clone())
            .filter(|name| !self.secrets_dir.join(name).is_file())
            .collect();
        missing.sort();
        missing.dedup();
        missing
    }

    fn write_status(&self) {
        let status = redact::status(self.status());
        if let Some(shared) = &self.shared {
            shared.set_status(status.clone());
        }
        let mut json = serde_json::to_vec_pretty(&status).expect("the status serialises to JSON");
        json.push(b'\n');
        if let Err(error) = write_atomic(&self.status_path, &json) {
            log!(
                "warning: cannot write {}: {error}",
                self.status_path.display()
            );
        }
    }
}

pub(crate) fn now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn describe(changes: &ConfigDiff) -> String {
    fn list(out: &mut Vec<String>, name: &str, changes: &Changes) {
        for (verb, ids) in [
            ("added", &changes.added),
            ("changed", &changes.changed),
            ("removed", &changes.removed),
        ] {
            if !ids.is_empty() {
                out.push(format!("{name} {verb}: {}", ids.join(", ")));
            }
        }
    }
    let mut out = Vec::new();
    if changes.timezone_changed {
        out.push("time zone set".to_owned());
    }
    if changes.sync_changed {
        out.push("sync settings set".to_owned());
    }
    if changes.planning_changed {
        out.push("planning settings set".to_owned());
    }
    if changes.notifications_changed {
        out.push("notification settings set".to_owned());
    }
    list(&mut out, "accounts", &changes.accounts);
    list(&mut out, "task sources", &changes.task_sources);
    list(&mut out, "calendars", &changes.calendars);
    if out.is_empty() {
        "no effective changes".to_owned()
    } else {
        out.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"{"schema_version": 1, "timezone": "UTC"}"#;
    const OTHER: &str = r#"{"schema_version": 1, "timezone": "Europe/London"}"#;

    struct Fixture {
        dir: tempfile::TempDir,
        loader: Loader,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            for sub in ["config", "status", "secrets"] {
                fs::create_dir(dir.path().join(sub)).unwrap();
            }
            let loader = Loader::new(
                &dir.path().join("config"),
                &dir.path().join("status"),
                &dir.path().join("secrets"),
            );
            Self { dir, loader }
        }

        fn write(&self, content: &str) {
            fs::write(self.dir.path().join("config/instance.json"), content).unwrap();
        }

        /// Runs a check and returns what the worker reported.
        fn check(&mut self) -> Status {
            self.loader.check();
            let json = fs::read(self.dir.path().join("status/status.json")).unwrap();
            serde_json::from_slice(&json).unwrap()
        }
    }

    #[test]
    fn edits_sent_in_a_burst_lead_to_one_cycle() {
        let (tx, rx) = mpsc::channel();
        let mut fixture = Fixture::new();
        let mut watch = Watch::default();
        let sender = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for _ in 0..3 {
                    tx.send(Message::Edited).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
        };
        assert!(receive(
            &rx,
            DEBOUNCE_LIMIT,
            &mut watch,
            &mut fixture.loader
        ));
        sender.join().unwrap();
        assert!(rx.try_recv().is_err(), "nothing is left for a second cycle");
        assert!(watch.plan_due(0, Instant::now(), &recupero_config::SyncSettings::default()));

        // What else happened meanwhile is not lost.
        fixture.write(VALID);
        tx.send(Message::Edited).unwrap();
        tx.send(Message::Changed).unwrap();
        assert!(receive(
            &rx,
            DEBOUNCE_LIMIT,
            &mut watch,
            &mut fixture.loader
        ));
        assert!(fixture.loader.active.is_some());
        tx.send(Message::Edited).unwrap();
        tx.send(Message::Shutdown).unwrap();
        assert!(!receive(
            &rx,
            DEBOUNCE_LIMIT,
            &mut watch,
            &mut fixture.loader
        ));
    }

    #[test]
    fn waits_idle_without_a_configuration() {
        let mut fixture = Fixture::new();
        let status = fixture.check();
        assert_eq!(status.config.state, ConfigState::Missing);
        assert_eq!(status.config.active_hash, None);
        assert!(status.config.last_error.is_some());
        // The version of the build, for the UI below its menu.
        assert_eq!(status.worker.version, recupero_config::VERSION);
    }

    #[test]
    fn loads_a_valid_configuration() {
        let mut fixture = Fixture::new();
        fixture.write(VALID);
        let status = fixture.check();
        assert_eq!(status.config.state, ConfigState::Ok);
        assert_eq!(
            status.config.active_hash,
            Some(content_hash(VALID.as_bytes()))
        );
        assert_eq!(status.config.last_error, None);
        assert_eq!(status.schema_version, STATUS_SCHEMA_VERSION);
    }

    #[test]
    fn stays_missing_if_the_first_configuration_is_invalid() {
        let mut fixture = Fixture::new();
        fixture.write("{}");
        let status = fixture.check();
        assert_eq!(status.config.state, ConfigState::Missing);
        let error = status.config.last_error.unwrap();
        assert_eq!(error.path.as_deref(), Some("/schema_version"));
        assert_eq!(error.hash, Some(content_hash(b"{}")));
    }

    #[test]
    fn keeps_the_last_valid_configuration() {
        let mut fixture = Fixture::new();
        fixture.write(VALID);
        fixture.check();

        fixture.write(r#"{"schema_version": 1, "timezone": "Nowhere"}"#);
        let status = fixture.check();
        assert_eq!(status.config.state, ConfigState::Invalid);
        assert_eq!(
            status.config.active_hash,
            Some(content_hash(VALID.as_bytes()))
        );
        assert_eq!(
            status.config.last_error.unwrap().path.as_deref(),
            Some("/timezone")
        );
        assert_eq!(
            fixture.loader.active.as_ref().unwrap().instance.timezone,
            "UTC"
        );

        // Deleting the file does not drop the active configuration either.
        fs::remove_file(fixture.dir.path().join("config/instance.json")).unwrap();
        let status = fixture.check();
        assert_eq!(status.config.state, ConfigState::Invalid);
        assert_eq!(
            fixture.loader.active.as_ref().unwrap().instance.timezone,
            "UTC"
        );

        // Restoring the active content clears the error without a reload.
        fixture.write(VALID);
        let status = fixture.check();
        assert_eq!(status.config.state, ConfigState::Ok);
        assert_eq!(status.config.last_error, None);
    }

    #[test]
    fn reloads_a_changed_configuration() {
        let mut fixture = Fixture::new();
        fixture.write(VALID);
        fixture.check();
        fixture.write(OTHER);
        let status = fixture.check();
        assert_eq!(status.config.state, ConfigState::Ok);
        assert_eq!(
            status.config.active_hash,
            Some(content_hash(OTHER.as_bytes()))
        );
        assert_eq!(
            fixture.loader.active.as_ref().unwrap().instance.timezone,
            "Europe/London"
        );
    }

    #[test]
    fn writes_nothing_while_the_file_is_unchanged() {
        let mut fixture = Fixture::new();
        fixture.write(VALID);
        fixture.check();
        let status_path = fixture.dir.path().join("status/status.json");
        fs::remove_file(&status_path).unwrap();
        fixture.loader.check();
        assert!(!status_path.exists());
    }

    #[test]
    fn file_events_reach_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let _watcher = watch(dir.path(), tx).unwrap();
        fs::write(dir.path().join("instance.json"), VALID).unwrap();
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let changed = News {
            changed: true,
            edited: false,
        };
        assert_eq!(settle(&rx, first), Some(changed));
    }
}
