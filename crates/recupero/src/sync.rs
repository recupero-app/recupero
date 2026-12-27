//! Reads the task sources of the active configuration.
//!
//! Each read asks the server for every task list's change token first. Of a
//! list that changed, only the changed to-dos are fetched: the server lists
//! them (`sync-collection`), or else the `ETag`s of all to-dos are compared.
//! An unchanged list costs one small request. Lists found by discovery are
//! all asked in one: their listing in the calendar home, which is looked up
//! again only after [`DISCOVERY_INTERVAL`] or an error. Each list is read on its own:
//! one that fails, like a source that fails as a whole, keeps its last known
//! to-dos, and so does a single to-do the server fails on. They are tried
//! again at the next check and never stop the worker. Of what was never
//! read, nothing is known: the blocks that may belong to it are left as they
//! are until it is (see [`Syncer::unread`]).

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use recupero_caldav::{
    Agent, Client, Collection, Content, Delta, Fallback, Task, agent, parse_task,
};
use recupero_config::{Account, Instance, SyncStatus, TaskSource, TaskSourceStatus};

use crate::health::Heartbeat;
use crate::redact::{self, log, object_label};
use crate::worker::now;

/// Added to the error of a source that has never been read, in the log and
/// in `status.json`: what that means for the calendar.
const NEVER_READ: &str =
    "not read successfully yet, so the blocks of its to-dos are kept unchanged";
/// The same for a source of which only a part has never been read.
const PARTLY_READ: &str =
    "not read completely yet, so the blocks of to-dos it may still have are kept unchanged";

/// How long the calendar home of an account is taken to stay where it was
/// found. The README names it.
const DISCOVERY_INTERVAL: Duration = Duration::from_hours(1);

/// The calendar home of an account, as last discovered.
struct Home {
    path: String,
    /// When to discover it again.
    until: Instant,
}

/// The to-dos of one task list, as of its change token.
#[derive(Clone, Default)]
struct List {
    /// Whether it was ever read; if not, nothing is known about its to-dos.
    read: bool,
    /// Why the last read failed; the to-dos are then those of an earlier one.
    error: Option<String>,
    /// `None` also while the server fails on an object, so that the next
    /// check asks for it again.
    token: Option<String>,
    sync_token: Option<String>,
    tasks: Vec<Task>,
    /// Objects that could not be read as to-dos, with their `ETag`s.
    skipped: BTreeMap<String, Option<String>>,
    /// Objects the server failed on at the last read. Those read before are
    /// still in `tasks` or `skipped`, as they were.
    failed: BTreeSet<String>,
    /// Requests the server failed on at the last read, and what was done
    /// instead; kept to log only what is new.
    fallbacks: Vec<Fallback>,
    /// Why the server did not tell the changes when last asked to.
    sync_error: Option<String>,
}

impl List {
    fn has(&self, href: &str) -> bool {
        self.skipped.contains_key(href) || self.tasks.iter().any(|t| t.href == href)
    }

    /// Whether it may hold to-dos that have never been read.
    fn unread(&self) -> bool {
        !self.read || self.failed.iter().any(|href| !self.has(href))
    }
}

/// What is known about one task source.
struct Source {
    /// The configuration this state was built for. A changed source or
    /// account starts over.
    account: Account,
    config: TaskSource,
    /// Where a source without a configured list finds its lists. None before
    /// the first discovery and after an error.
    home: Option<Home>,
    /// Task lists by path.
    lists: BTreeMap<String, List>,
    last_success_at: Option<String>,
    error: Option<String>,
}

impl Source {
    fn new(account: &Account, config: &TaskSource) -> Self {
        Self {
            account: account.clone(),
            config: config.clone(),
            home: None,
            lists: BTreeMap::new(),
            last_success_at: None,
            error: None,
        }
    }

    fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.lists.values().flat_map(|l| &l.tasks)
    }

    /// Whether it may hold to-dos that have never been read.
    fn unread(&self) -> bool {
        self.lists.is_empty() || self.lists.values().any(List::unread)
    }

    /// What went wrong at the last read, with what that means; `error` is
    /// the reason if the source failed as a whole.
    fn describe(&self, error: Option<String>) -> Option<String> {
        let mut parts: Vec<String> = error.into_iter().collect();
        if parts.is_empty() {
            for (path, list) in &self.lists {
                // A single configured list needs no name.
                let name = match self.config.collection {
                    Some(_) => String::new(),
                    None => format!("{}: ", list_label(path)),
                };
                if let Some(error) = &list.error {
                    parts.push(format!("{name}{error}"));
                } else if !list.failed.is_empty() {
                    parts.push(format!(
                        "{name}the server fails on {} to-do(s), see the log; those read before are kept",
                        list.failed.len()
                    ));
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        if self.unread() {
            let nothing_read = !self.lists.values().any(|l| l.read);
            parts.push(
                if nothing_read {
                    NEVER_READ
                } else {
                    PARTLY_READ
                }
                .to_owned(),
            );
        }
        Some(parts.join("; "))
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
    /// its list changes, or a source is read completely for the first time.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for (id, source) in &self.sources {
            (id, source.unread()).hash(&mut hasher);
            for task in source.tasks() {
                (id, &task.href, &task.uid, &task.etag, &task.list_color).hash(&mut hasher);
                if task.etag.is_none() {
                    format!("{task:?}").hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    /// Ids of the task sources that have not been read completely since the
    /// start or since their configuration changed: they may have to-dos
    /// nothing is known about, in a list or an object the server failed on.
    pub fn unread(&self) -> BTreeSet<&str> {
        self.sources
            .iter()
            .filter(|(_, s)| s.unread())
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

    /// Reads all task sources of `instance` and reports the result. If the
    /// worker is to stop, the rest is left out, and the result is of no use.
    pub fn run(&mut self, instance: &Instance, heartbeat: &Heartbeat) -> SyncStatus {
        self.sources
            .retain(|id, _| instance.task_sources.iter().any(|s| s.id.as_str() == id));

        for config in &instance.task_sources {
            if heartbeat.stopping() {
                break;
            }
            let Some(account) = instance.accounts.iter().find(|a| a.id() == &config.account) else {
                continue; // validation guarantees the account exists
            };
            let source = self
                .sources
                .entry(config.id.as_str().to_owned())
                .or_insert_with(|| Source::new(account, config));
            if &source.account != account || &source.config != config {
                *source = Source::new(account, config);
            }

            let before = (source.tasks().count(), source.error.clone());
            let read = read(
                &self.agent,
                &self.secrets_dir,
                account,
                config,
                &mut source.home,
                &source.lists,
            );
            source.error = match read {
                Ok(lists) => {
                    source.lists = lists;
                    source.describe(None)
                }
                Err(error) => source.describe(Some(error)),
            };
            if source.error.is_none() {
                source.last_success_at = Some(now());
            } else {
                // Whatever failed, the next check looks for the lists anew.
                source.home = None;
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
                list_count: u32::try_from(s.lists.values().filter(|l| l.read).count())
                    .unwrap_or(u32::MAX),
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

/// Names a task list without its path, which may hold the user name: like
/// [`object_label`], as in `list 3f9a1c2e ("shop…")`.
fn list_label(path: &str) -> String {
    object_label(path).replacen("object", "list", 1)
}

/// Reads one task source: each of its lists on its own, so that one that
/// fails costs the others nothing. A list that failed is as in `known`,
/// with the error. Fails if the lists cannot be told.
fn read(
    agent: &Agent,
    secrets_dir: &Path,
    account: &Account,
    config: &TaskSource,
    home: &mut Option<Home>,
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
        let lists = discovered_lists(&client, home).map_err(|e| e.to_string())?;
        if lists.is_empty() {
            return Err("the account has no task lists".to_owned());
        }
        lists
    };

    Ok(collections
        .into_iter()
        .map(|collection| {
            redact::add_collection(&collection.href, &format!("<tasks:{}>", config.id));
            let known = known.get(&collection.href);
            let list = read_list(&client, config, &collection, known).unwrap_or_else(|error| {
                let mut list = known.cloned().unwrap_or_default();
                list.error = Some(error.to_string());
                list
            });
            (collection.href, colored(list, collection.color.as_ref()))
        })
        .collect())
}

/// The task lists of the account, with their change tokens, listed in the
/// calendar home `home`, which is discovered first if it is not known or
/// was found too long ago.
fn discovered_lists(
    client: &Client,
    home: &mut Option<Home>,
) -> Result<Vec<Collection>, recupero_caldav::Error> {
    let known = match home.take().filter(|h| Instant::now() < h.until) {
        Some(known) => known,
        None => Home {
            path: client.home()?,
            until: Instant::now() + DISCOVERY_INTERVAL,
        },
    };
    let lists = client.task_lists_in(&known.path)?;
    *home = Some(known);
    Ok(lists)
}

/// Reads one task list. If its change token is that of `known`, its to-dos
/// are not fetched again; if it was read before, only what changed is.
fn read_list(
    client: &Client,
    config: &TaskSource,
    collection: &Collection,
    known: Option<&List>,
) -> Result<List, recupero_caldav::Error> {
    let known = known.filter(|l| l.read);
    if let Some(list) = known
        && list.token.is_some()
        && list.token == collection.change_token
    {
        return Ok(List {
            error: None,
            ..list.clone()
        });
    }
    let mut list = known.cloned().unwrap_or_default();
    let delta = if list.read {
        let etags: BTreeMap<String, Option<String>> = list
            .tasks
            .iter()
            .map(|t| (t.href.clone(), t.etag.clone()))
            .chain(list.skipped.clone())
            .collect();
        client.delta(
            &collection.href,
            Content::Todos,
            list.sync_token.as_deref(),
            &etags,
        )?
    } else {
        client.all_todos(&collection.href)?
    };
    log_workarounds(config, &list, &delta);

    let gone: BTreeSet<&str> = delta
        .removed
        .iter()
        .map(String::as_str)
        .chain(delta.changed.iter().map(|o| o.href.as_str()))
        .collect();
    list.tasks.retain(|t| !gone.contains(t.href.as_str()));
    list.skipped.retain(|h, _| !gone.contains(h.as_str()));
    for object in delta.changed {
        match parse_task(&object.href, object.etag.as_deref(), &object.data) {
            Ok(Some(task)) => list.tasks.push(task),
            Ok(None) => {}
            Err(error) => {
                log!(
                    "warning: task source \"{}\": skipped {}: {error}",
                    config.id,
                    object_label(&object.href)
                );
                list.skipped.insert(object.href, object.etag);
            }
        }
    }
    list.tasks.sort_by(|a, b| a.uid.cmp(&b.uid));
    list.failed = delta.failed.into_iter().map(|(href, _)| href).collect();
    list.fallbacks = delta.fallbacks;
    list.sync_error = delta.sync_error.map(|e| e.to_string());
    if list.failed.is_empty() {
        list.token.clone_from(&collection.change_token);
        list.sync_token = delta.sync_token.or_else(|| collection.sync_token.clone());
    } else {
        // The next check asks for the changes since the same point again:
        // what was read is known by its `ETag`, the rest is fetched.
        list.token = None;
    }
    list.read = true;
    list.error = None;
    Ok(list)
}

/// Logs what the server failed on while a list was read, as far as that was
/// not so at the last read, `before`.
fn log_workarounds(config: &TaskSource, before: &List, delta: &Delta) {
    let id = &config.id;
    let sync_error = delta.sync_error.as_ref().map(ToString::to_string);
    if let Some(error) = &sync_error
        && before.sync_error != sync_error
    {
        log!("warning: task source \"{id}\": {error}; all to-dos are compared instead");
    }
    let new: Vec<&Fallback> = delta
        .fallbacks
        .iter()
        .filter(|f| !before.fallbacks.contains(f) && !f.skipped())
        .collect();
    if !new.is_empty() {
        let texts: Vec<String> = new.iter().map(ToString::to_string).collect();
        log!(
            "warning: task source \"{id}\": the server failed on {} request(s): {}",
            new.len(),
            texts.join("; ")
        );
    }
    for (href, reason) in &delta.failed {
        if !before.failed.contains(href) {
            let kept = if before.has(href) {
                "it is kept as last read"
            } else {
                "it was never read"
            };
            log!(
                "warning: task source \"{id}\": {}: {reason}; {kept}",
                object_label(href)
            );
        }
    }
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
    use crate::caldav_stub::Stub;
    use recupero_caldav::test_server::{Reply, Seen};
    use recupero_config::parse;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    /// An account with the discovered lists `/one/` and `/two/`, of two
    /// to-dos each.
    struct Lists {
        stub: Stub,
        _dir: tempfile::TempDir,
        instance: Instance,
        syncer: Syncer,
    }

    impl Lists {
        fn new() -> Self {
            let stub = Stub::start(&[("/one/", "VTODO"), ("/two/", "VTODO")]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("pw"), "x\n").unwrap();
            let lists = Self {
                instance: instance(&stub.url(), "alex", "pw"),
                syncer: Syncer::new(dir.path()),
                _dir: dir,
                stub,
            };
            for (path, uid) in [
                ("/one/", "a"),
                ("/one/", "b"),
                ("/two/", "c"),
                ("/two/", "d"),
            ] {
                lists.put(path, uid, uid);
            }
            lists
        }

        fn put(&self, path: &str, uid: &str, summary: &str) {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
                 UID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:{summary}\r\n\
                 END:VTODO\r\nEND:VCALENDAR\r\n"
            );
            self.stub.put(path, &format!("{uid}.ics"), &ics);
        }

        fn run(&mut self) -> TaskSourceStatus {
            let heartbeat = Heartbeat::new(Duration::from_secs(60));
            let mut status = self.syncer.run(&self.instance, &heartbeat);
            status.sources.remove(0)
        }

        /// The titles of the known to-dos.
        fn titles(&self) -> Vec<String> {
            let tasks = self.syncer.tasks();
            let mut titles: Vec<String> = tasks
                .iter()
                .map(|(_, t)| t.summary.clone().unwrap_or_default())
                .collect();
            titles.sort();
            titles
        }

        fn unread(&self) -> bool {
            !self.syncer.unread().is_empty()
        }
    }

    /// Fails every report on `path` with `status`.
    fn reports_on(path: &'static str, status: u16) -> impl Fn(&Seen) -> Option<Reply> {
        move |seen| (seen.method == "REPORT" && seen.path == path).then(|| Reply::status(status))
    }

    /// Fails every request for the data of the object at `href`.
    fn data_of(href: &'static str) -> impl Fn(&Seen) -> Option<Reply> {
        move |seen| {
            let all = seen.body.contains("calendar-query") && seen.body.contains("calendar-data");
            (all || seen.body.contains(href)).then(|| Reply::status(500))
        }
    }

    #[test]
    fn a_failing_list_keeps_its_to_dos_and_costs_the_others_nothing() {
        let mut lists = Lists::new();
        assert_eq!(lists.run().error, None);
        assert_eq!(lists.titles(), ["a", "b", "c", "d"]);
        let quiet = lists.stub.requests();
        lists.run();
        // The listing of the lists, and nothing for the lists themselves.
        assert_eq!(lists.stub.requests() - quiet, 1);

        lists.put("/one/", "a", "a2");
        lists.put("/two/", "c", "c2");
        lists.stub.fail(reports_on("/one/", 403));
        let status = lists.run();
        assert_eq!(lists.titles(), ["a", "b", "c2", "d"]);
        assert_eq!((status.list_count, status.task_count), (2, 4));
        let error = status.error.unwrap();
        assert!(
            error.starts_with(&format!("{}: ", list_label("/one/"))) && error.contains("HTTP 403"),
            "{error}"
        );
        assert!(!error.contains(&list_label("/two/")), "{error}");
        assert!(!lists.unread(), "all lists were read before");

        lists.stub.recover();
        assert_eq!(lists.run().error, None);
        assert_eq!(lists.titles(), ["a2", "b", "c2", "d"]);
    }

    /// Runs once and returns the requests it took, and how many of them were
    /// discovery: for the principal or its calendar home.
    fn counted_run(lists: &mut Lists) -> (usize, usize) {
        let discovery = Arc::new(AtomicUsize::new(0));
        let seen_discovery = Arc::clone(&discovery);
        lists.stub.fail(move |seen| {
            if seen.body.contains("current-user-principal")
                || seen.body.contains("calendar-home-set")
            {
                seen_discovery.fetch_add(1, Ordering::SeqCst);
            }
            None
        });
        let before = lists.stub.requests();
        assert_eq!(lists.run().error, None);
        lists.stub.recover();
        (
            lists.stub.requests() - before,
            discovery.load(Ordering::SeqCst),
        )
    }

    #[test]
    fn an_idle_check_discovers_nothing_until_the_interval_has_passed() {
        let mut lists = Lists::new();
        assert_eq!(counted_run(&mut lists), (5, 2));
        assert_eq!(counted_run(&mut lists), (1, 0));

        // A new list is found by the listing, without discovery.
        lists.stub.rename("/two/", "/three/");
        let (_, discovery) = counted_run(&mut lists);
        assert_eq!(discovery, 0);
        assert!(lists.syncer.sources["todos"].lists.contains_key("/three/"));

        let home = lists.syncer.sources.get_mut("todos").unwrap().home.as_mut();
        home.unwrap().until = Instant::now();
        assert_eq!(counted_run(&mut lists), (3, 2));
        assert_eq!(counted_run(&mut lists), (1, 0));
    }

    #[test]
    fn a_failed_check_and_a_changed_configuration_discover_anew() {
        let mut lists = Lists::new();
        lists.run();
        lists
            .stub
            .fail(|seen| (seen.method == "PROPFIND").then(|| Reply::status(503)));
        assert!(lists.run().error.is_some());
        lists.stub.recover();
        assert_eq!(counted_run(&mut lists), (3, 2));

        lists.instance = instance(&lists.stub.url(), "robin", "pw");
        assert_eq!(counted_run(&mut lists).1, 2);
    }

    #[test]
    fn a_list_never_read_leaves_the_source_unread() {
        let mut lists = Lists::new();
        lists.stub.fail(reports_on("/one/", 403));
        let status = lists.run();
        assert_eq!(lists.titles(), ["c", "d"]);
        assert_eq!((status.list_count, status.last_success_at), (1, None));
        let error = status.error.unwrap();
        assert!(error.ends_with(PARTLY_READ), "{error}");
        assert!(lists.unread());
        let before = lists.syncer.fingerprint();

        lists.stub.recover();
        assert_eq!(lists.run().error, None);
        assert_eq!(lists.titles(), ["a", "b", "c", "d"]);
        assert!(!lists.unread());
        assert_ne!(lists.syncer.fingerprint(), before);
    }

    #[test]
    fn a_to_do_the_server_fails_on_is_kept_as_it_was() {
        let mut lists = Lists::new();
        lists.run();
        lists.put("/one/", "a", "a2");
        lists.put("/one/", "b", "b2");
        lists.stub.fail(data_of("/one/a.ics"));
        for _ in 0..2 {
            let status = lists.run();
            assert_eq!(lists.titles(), ["a", "b2", "c", "d"]);
            let error = status.error.unwrap();
            assert!(error.starts_with(&list_label("/one/")), "{error}");
            assert!(error.contains("fails on 1 to-do(s)"), "{error}");
            assert!(!lists.unread());
        }

        // Nothing changes on the server, yet the to-do is asked for again.
        lists.stub.recover();
        assert_eq!(lists.run().error, None);
        assert_eq!(lists.titles(), ["a2", "b2", "c", "d"]);

        // One that is gone is not taken for one that failed.
        lists.stub.remove("/one/", "a.ics");
        assert_eq!(lists.run().error, None);
        assert_eq!(lists.titles(), ["b2", "c", "d"]);
    }

    #[test]
    fn a_first_read_the_server_fails_on_finds_the_other_to_dos() {
        let mut lists = Lists::new();
        lists.stub.fail(data_of("/one/a.ics"));
        let status = lists.run();
        assert_eq!(lists.titles(), ["b", "c", "d"]);
        assert!(status.error.unwrap().ends_with(PARTLY_READ));
        assert!(lists.unread(), "one to-do is known to be missing");

        lists.stub.recover();
        assert_eq!(lists.run().error, None);
        assert_eq!(lists.titles(), ["a", "b", "c", "d"]);
        assert!(!lists.unread());
    }

    #[test]
    fn a_query_that_fails_as_such_is_no_error_if_all_to_dos_are_read() {
        let mut lists = Lists::new();
        lists.stub.fail(data_of("no such object"));
        let status = lists.run();
        assert_eq!(status.error, None);
        assert!(status.last_success_at.is_some());
        assert_eq!(lists.titles(), ["a", "b", "c", "d"]);
    }

    #[test]
    fn objects_are_labelled_without_path_or_uid() {
        let href = "/dav.php/calendars/alex/tasks/alex@example.test-0042.ics";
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
