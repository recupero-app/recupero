//! Reads the task sources of the active configuration.
//!
//! Each read asks the server for every task list's change token first. Of a
//! list that changed, only the changed to-dos are fetched: the server lists
//! them (`sync-collection`), or else the `ETag`s of all to-dos are compared.
//! An unchanged list costs one small request. A failing source keeps its
//! last known to-dos and is tried again at the next check; it never stops
//! the worker. Of a source that was never read, nothing is known: its blocks
//! are left as they are until it is (see [`Syncer::unread`]).

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use recupero_caldav::{Agent, Client, Content, Task, agent, parse_task};
use recupero_config::{Account, Instance, SyncStatus, TaskSource, TaskSourceStatus};

use crate::health::Heartbeat;
use crate::redact::{self, log, object_label};
use crate::worker::now;

/// Added to the error of a source that has never been read, in the log and
/// in `status.json`: what that means for the calendar.
const NEVER_READ: &str =
    "not read successfully yet, so the blocks of its to-dos are kept unchanged";

/// The to-dos of one task list, as of its change token.
#[derive(Clone)]
struct List {
    token: Option<String>,
    sync_token: Option<String>,
    tasks: Vec<Task>,
    /// Objects that could not be read as to-dos, with their `ETag`s.
    skipped: BTreeMap<String, Option<String>>,
}

/// What is known about one task source.
struct Source {
    /// The configuration this state was built for. A changed source or
    /// account starts over.
    account: Account,
    config: TaskSource,
    /// Task lists by path.
    lists: BTreeMap<String, List>,
    last_success_at: Option<String>,
    error: Option<String>,
}

impl Source {
    fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.lists.values().flat_map(|l| &l.tasks)
    }
}

pub struct Syncer {
    agent: Agent,
    secrets_dir: PathBuf,
    sources: BTreeMap<String, Source>,
    last_success_at: Option<String>,
}

impl Syncer {
    pub fn new(secrets_dir: &Path) -> Self {
        Self {
            agent: agent(),
            secrets_dir: secrets_dir.to_owned(),
            sources: BTreeMap::new(),
            last_success_at: None,
        }
    }

    /// Changes whenever a to-do changes, appears or disappears, the color of
    /// its list changes, or a source is read for the first time.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for (id, source) in &self.sources {
            (id, source.last_success_at.is_some()).hash(&mut hasher);
            for task in source.tasks() {
                (id, &task.href, &task.uid, &task.etag, &task.list_color).hash(&mut hasher);
                if task.etag.is_none() {
                    format!("{task:?}").hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    /// Ids of the task sources that have not been read successfully since the
    /// start or since their configuration changed: nothing is known about
    /// their to-dos, not even that there are none.
    pub fn unread(&self) -> BTreeSet<&str> {
        self.sources
            .iter()
            .filter(|(_, s)| s.last_success_at.is_none())
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// All known to-dos, completed ones included, with the id of their task
    /// source. Sources that failed keep their last known to-dos.
    pub fn tasks(&self) -> Vec<(&str, &Task)> {
        self.sources
            .iter()
            .flat_map(|(id, s)| s.tasks().map(move |t| (id.as_str(), t)))
            .collect()
    }

    /// Reads all task sources of `instance` and reports the result.
    pub fn run(&mut self, instance: &Instance, heartbeat: &Heartbeat) -> SyncStatus {
        self.sources
            .retain(|id, _| instance.task_sources.iter().any(|s| s.id.as_str() == id));

        for config in &instance.task_sources {
            let Some(account) = instance.accounts.iter().find(|a| a.id() == &config.account) else {
                continue; // validation guarantees the account exists
            };
            let source = self
                .sources
                .entry(config.id.as_str().to_owned())
                .or_insert_with(|| Source {
                    account: account.clone(),
                    config: config.clone(),
                    lists: BTreeMap::new(),
                    last_success_at: None,
                    error: None,
                });
            if &source.account != account || &source.config != config {
                *source = Source {
                    account: account.clone(),
                    config: config.clone(),
                    lists: BTreeMap::new(),
                    last_success_at: None,
                    error: None,
                };
            }

            let before = (source.tasks().count(), source.error.clone());
            match read(
                &self.agent,
                &self.secrets_dir,
                account,
                config,
                &source.lists,
            ) {
                Ok(lists) => {
                    for path in lists.keys() {
                        redact::add_collection(path, &format!("<tasks:{}>", config.id));
                    }
                    source.lists = lists;
                    source.last_success_at = Some(now());
                    source.error = None;
                }
                Err(error) if source.last_success_at.is_none() => {
                    source.error = Some(format!("{error}; {NEVER_READ}"));
                }
                Err(error) => source.error = Some(error),
            }
            log_change(config, source, &before);
            heartbeat.beat();
        }
        self.status()
    }

    fn status(&mut self) -> SyncStatus {
        let sources: Vec<TaskSourceStatus> = self
            .sources
            .iter()
            .map(|(id, s)| TaskSourceStatus {
                id: id.clone(),
                list_count: u32::try_from(s.lists.len()).unwrap_or(u32::MAX),
                task_count: count(s.tasks()),
                open_task_count: count(s.tasks().filter(|t| t.is_open())),
                skipped_count: s
                    .lists
                    .values()
                    .map(|l| u32::try_from(l.skipped.len()).unwrap_or(u32::MAX))
                    .sum(),
                last_success_at: s.last_success_at.clone(),
                error: s.error.clone(),
            })
            .collect();
        let failed: Vec<&TaskSourceStatus> = sources.iter().filter(|s| s.error.is_some()).collect();
        let error = match failed.as_slice() {
            [] => None,
            [one] => Some(format!(
                "task source \"{}\": {}",
                one.id,
                one.error.as_deref().unwrap_or_default()
            )),
            many => Some(format!("{} task sources failed", many.len())),
        };
        let last_sync_at = now();
        if error.is_none() {
            self.last_success_at = Some(last_sync_at.clone());
        }
        SyncStatus {
            last_sync_at,
            last_success_at: self.last_success_at.clone(),
            task_count: sources.iter().map(|s| s.task_count).sum(),
            open_task_count: sources.iter().map(|s| s.open_task_count).sum(),
            error,
            sources,
        }
    }
}

/// The error of reading a configured collection, with a hint when the
/// path names nothing on the server that could be a calendar: a path that
/// is not the whole path on the server, such as "/default" for
/// "/dav.php/calendars/alex/default/".
pub(crate) fn collection_error(error: &recupero_caldav::Error) -> String {
    match error {
        recupero_caldav::Error::Status {
            status: 404 | 405, ..
        } => format!(
            "{error}; no calendar at this path. The path is the whole path on the server, as the connection test lists it, such as /dav.php/calendars/<user>/<calendar>/"
        ),
        _ => error.to_string(),
    }
}

fn count<'a>(tasks: impl Iterator<Item = &'a Task>) -> u32 {
    u32::try_from(tasks.count()).unwrap_or(u32::MAX)
}

/// Logs only what changed, so a quiet worker writes no log lines.
fn log_change(config: &TaskSource, source: &Source, before: &(usize, Option<String>)) {
    let id = &config.id;
    if source.error != before.1 {
        match &source.error {
            Some(error) => log!("warning: task source \"{id}\": {error}"),
            None => log!("task source \"{id}\" readable again"),
        }
    }
    let total = source.tasks().count();
    if source.error.is_none() && (total != before.0 || source.last_success_at.is_none()) {
        let open = source.tasks().filter(|t| t.is_open()).count();
        log!(
            "task source \"{id}\": {total} to-dos ({open} open) in {} list(s)",
            source.lists.len()
        );
    }
}

/// Reads one task source. Lists whose change token is unchanged are taken
/// from `known` without fetching their to-dos again.
#[expect(
    clippy::too_many_lines,
    reason = "one pass over the lists, each read in full, by delta or not at all"
)]
fn read(
    agent: &Agent,
    secrets_dir: &Path,
    account: &Account,
    config: &TaskSource,
    known: &BTreeMap<String, List>,
) -> Result<BTreeMap<String, List>, String> {
    let Account::Caldav {
        url,
        username,
        password,
        ..
    } = account;
    let password = password
        .resolve(secrets_dir)
        .map_err(|e| format!("cannot read secret file \"{}\": {e}", password.secret_file))?;
    let client = Client::new(agent, url, username, &password).map_err(|e| e.to_string())?;

    let collections = if let Some(path) = &config.collection {
        let collection = client.collection(path).map_err(|e| collection_error(&e))?;
        if !collection.supports_vtodo {
            return Err(format!("{path} cannot hold to-dos"));
        }
        vec![collection]
    } else {
        let lists = client.task_lists().map_err(|e| e.to_string())?;
        if lists.is_empty() {
            return Err("the account has no task lists".to_owned());
        }
        lists
    };

    let skipped = |href: &str, error: &recupero_caldav::ParseError| {
        log!(
            "warning: task source \"{}\": skipped {}: {error}",
            config.id,
            object_label(href)
        );
    };
    let mut lists = BTreeMap::new();
    for collection in collections {
        if let Some(list) = known.get(&collection.href) {
            if list.token.is_some() && list.token == collection.change_token {
                lists.insert(
                    collection.href,
                    colored(list.clone(), collection.color.as_ref()),
                );
                continue;
            }
            // Only what changed.
            let mut list = list.clone();
            let etags: BTreeMap<String, Option<String>> = list
                .tasks
                .iter()
                .map(|t| (t.href.clone(), t.etag.clone()))
                .chain(list.skipped.clone())
                .collect();
            let delta = client
                .delta(
                    &collection.href,
                    Content::Todos,
                    list.sync_token.as_deref(),
                    &etags,
                )
                .map_err(|e| e.to_string())?;
            let gone: Vec<&str> = delta
                .removed
                .iter()
                .map(String::as_str)
                .chain(delta.changed.iter().map(|o| o.href.as_str()))
                .collect();
            list.tasks.retain(|t| !gone.contains(&t.href.as_str()));
            list.skipped.retain(|h, _| !gone.contains(&h.as_str()));
            for object in &delta.changed {
                match parse_task(&object.href, object.etag.as_deref(), &object.data) {
                    Ok(Some(task)) => list.tasks.push(task),
                    Ok(None) => {}
                    Err(error) => {
                        skipped(&object.href, &error);
                        list.skipped
                            .insert(object.href.clone(), object.etag.clone());
                    }
                }
            }
            list.tasks.sort_by(|a, b| a.uid.cmp(&b.uid));
            list.token = collection.change_token;
            list.sync_token = delta.sync_token.or(collection.sync_token);
            lists.insert(collection.href, colored(list, collection.color.as_ref()));
            continue;
        }
        let objects = client
            .vtodo_objects(&collection.href)
            .map_err(|e| e.to_string())?;
        let mut list = List {
            token: collection.change_token,
            sync_token: collection.sync_token,
            tasks: Vec::new(),
            skipped: BTreeMap::new(),
        };
        for object in objects {
            match parse_task(&object.href, object.etag.as_deref(), &object.data) {
                Ok(Some(task)) => list.tasks.push(task),
                Ok(None) => {}
                Err(error) => {
                    skipped(&object.href, &error);
                    list.skipped.insert(object.href, object.etag);
                }
            }
        }
        list.tasks.sort_by(|a, b| a.uid.cmp(&b.uid));
        lists.insert(collection.href, colored(list, collection.color.as_ref()));
    }
    Ok(lists)
}

/// The list with its color in each of its to-dos. Also for a list whose
/// change token is the same: a new color does not change it.
fn colored(mut list: List, color: Option<&String>) -> List {
    for task in &mut list.tasks {
        task.list_color = color.cloned();
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use recupero_config::parse;
    use std::time::Duration;

    fn instance(url: &str, username: &str, secret: &str) -> Instance {
        parse(
            format!(
                r#"{{"schema_version": 1, "timezone": "UTC",
                "accounts": [{{"id": "home", "type": "caldav", "url": "{url}",
                    "username": "{username}", "password": {{"secret_file": "{secret}"}}}}],
                "task_sources": [{{"id": "todos", "account": "home"}}],
                "sync": {{"interval_seconds": 60}}}}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn a_failing_source_is_reported_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let mut syncer = Syncer::new(dir.path());
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        let status = syncer.run(
            &instance("http://127.0.0.1:9/", "alex", "missing"),
            &heartbeat,
        );
        assert_eq!(status.task_count, 0);
        assert_eq!(status.last_success_at, None);
        assert_eq!(status.sources.len(), 1);
        let error = status.sources[0].error.as_deref().unwrap();
        assert!(
            error.contains("cannot read secret file \"missing\""),
            "{error}"
        );
        assert!(status.error.unwrap().starts_with("task source \"todos\""));

        // Nothing listens on port 9: a connection error, also not fatal.
        std::fs::write(dir.path().join("pw"), "x\n").unwrap();
        let status = syncer.run(&instance("http://127.0.0.1:9/", "alex", "pw"), &heartbeat);
        let error = status.sources[0].error.as_deref().unwrap();
        assert!(error.contains("connection failed"), "{error}");
    }

    #[test]
    fn objects_are_labelled_without_path_or_uid() {
        let href = "/dav.php/calendars/alex/tasks/alex@example.org-0042.ics";
        let label = object_label(href);
        assert_eq!(label, object_label(href), "stable");
        assert!(label.starts_with("object "), "{label}");
        assert!(label.ends_with("(\"alex…\")"), "{label}");
        assert!(
            !label.contains("example") && !label.contains("calendars"),
            "{label}"
        );
        assert_ne!(
            label,
            object_label("/dav.php/calendars/alex/tasks/alex@other.ics")
        );
        assert!(object_label("/x/ab.ics").ends_with(" (\"ab.i…\")"));
        assert!(object_label("/x/abc").ends_with("(\"abc\")"));
    }

    #[test]
    fn removed_sources_disappear_from_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let mut syncer = Syncer::new(dir.path());
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        syncer.run(
            &instance("http://127.0.0.1:9/", "alex", "missing"),
            &heartbeat,
        );
        let empty = parse(br#"{"schema_version": 1, "timezone": "UTC"}"#).unwrap();
        let status = syncer.run(&empty, &heartbeat);
        assert_eq!(status.sources.len(), 0);
        assert_eq!(status.error, None);
        assert!(status.last_success_at.is_some());
    }

    /// Against a running sandbox; see crates/recupero-caldav/tests/sandbox.rs.
    #[cfg(feature = "sandbox-tests")]
    #[test]
    fn reads_the_sandbox() {
        // The counts below are those of the default scenario.
        if std::env::var("RECUPERO_SANDBOX_SCENARIO").is_ok_and(|s| !s.is_empty() && s != "default")
        {
            return;
        }
        let url = std::env::var("RECUPERO_SANDBOX_URL")
            .ok()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8800/dav.php/".to_owned());
        let required = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| panic!("{name} is not set; see README"))
        };
        let user = required("RECUPERO_SANDBOX_USER");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), required("RECUPERO_SANDBOX_PASSWORD")).unwrap();
        let mut syncer = Syncer::new(dir.path());
        let heartbeat = Heartbeat::new(Duration::from_secs(60));

        let status = syncer.run(&instance(&url, &user, "pw"), &heartbeat);
        assert_eq!(status.error, None, "{status:?}");
        assert_eq!((status.task_count, status.open_task_count), (7, 6));
        assert_eq!(status.sources[0].list_count, 1);

        // A second read with an unchanged change token keeps the to-dos.
        let status = syncer.run(&instance(&url, &user, "pw"), &heartbeat);
        assert_eq!((status.task_count, status.open_task_count), (7, 6));
    }

    #[test]
    fn a_path_that_is_no_calendar_gets_a_hint() {
        let status = |status| recupero_caldav::Error::Status {
            method: "PROPFIND".to_owned(),
            path: "/default".to_owned(),
            status,
        };
        for code in [404, 405] {
            let text = collection_error(&status(code));
            assert!(
                text.starts_with(&format!(
                    "PROPFIND /default: HTTP {code}; no calendar at this path"
                )),
                "{text}"
            );
        }
        assert_eq!(
            collection_error(&status(500)),
            "PROPFIND /default: HTTP 500"
        );
    }
}
