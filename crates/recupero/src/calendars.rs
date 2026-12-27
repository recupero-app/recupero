//! Reads the configured calendars to learn when the user is busy, and the
//! target calendar's blocks.
//!
//! Each read asks for the calendar's change token first. If it changed,
//! only what changed is fetched: the server lists the changes
//! (`sync-collection`), or else the `ETag`s of all events are compared.
//! Everything is fetched again only the first time and when the planning
//! range moves past what was fetched. The server expands recurring events;
//! where it cannot, Recupero does (see `recupero_caldav::parse_events_in`).
//! A failing calendar keeps its last known events and is tried again at
//! the next check.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use recupero_caldav::{Agent, Client, Content, Event, Fallback, agent, parse_events_in};
use recupero_config::{Account, Calendar, CalendarRole, CalendarStatus, Instance};

use crate::blocks::UID_PREFIX;
use crate::health::Heartbeat;
use crate::redact::log;
use crate::worker::now;

/// Fetched beyond the planning range, so that a range that moves on by a
/// day does not need a new fetch.
const MARGIN: SignedDuration = SignedDuration::from_hours(7 * 24);

/// How long a calendar the server cannot expand recurring events in is
/// read without asking it to; then it is asked again, in case it was fixed.
/// A restart or a change to the calendar's configuration asks at once.
const RETRY_EXPANSION: SignedDuration = SignedDuration::from_hours(24);

/// `status.json` for a calendar the server cannot expand recurring events in.
const EXPANSION_BROKEN: &str = "the server cannot expand recurring events in this calendar (a known issue of Baïkal with calendars created on its administration page); Recupero expands them itself";

/// What is known about one calendar.
struct Known {
    /// The configuration this state was built for; a change starts over.
    account: Account,
    config: Calendar,
    token: Option<String>,
    sync_token: Option<String>,
    /// The range the events were fetched for.
    range: Option<(Timestamp, Timestamp)>,
    /// Events by calendar object (href), with the object's `ETag`.
    objects: BTreeMap<String, (Option<String>, Vec<Event>)>,
    /// Objects that are there but could not be read: the server fails on
    /// them, or their data makes no sense. Of an object read before, the
    /// events are still known if the server fails on it.
    unreadable: BTreeSet<String>,
    last_success_at: Option<String>,
    error: Option<String>,
    /// What the server failed on for the objects as they are known, and
    /// how it was worked around; the events may be incomplete.
    fallbacks: Vec<Fallback>,
    /// Since when the server is known to fail on expanding recurring
    /// events in this calendar. It is then not asked to until
    /// [`RETRY_EXPANSION`] has passed; Recupero expands them itself.
    expansion_broken_at: Option<Timestamp>,
    /// Why the server did not tell the changes when last asked to.
    sync_error: Option<String>,
    /// Whether the last read succeeded, so the events are current.
    current: bool,
}

impl Known {
    fn events(&self) -> impl Iterator<Item = &Event> {
        self.objects.values().flat_map(|(_, events)| events)
    }

    /// Notes how asking for the changes went and returns what to log: a
    /// failure that was not so the last time.
    fn sync_warning(&mut self, error: Option<String>) -> Option<String> {
        let line = error
            .as_ref()
            .filter(|_| error != self.sync_error)
            .map(|error| {
                format!(
                    "warning: calendar \"{}\": {error}; all events are compared instead",
                    self.config.id
                )
            });
        self.sync_error = error;
        line
    }

    /// Whether events may be missing: the last read failed, the server
    /// failed on objects that were given up on, or recurring events count
    /// with their first occurrence only.
    fn incomplete(&self) -> bool {
        self.error.is_some()
            || self.fallbacks.iter().any(Fallback::skipped)
            || self.events().any(|e| e.recurring)
    }
}

pub struct Calendars {
    agent: Agent,
    secrets_dir: PathBuf,
    known: BTreeMap<String, Known>,
}

impl Calendars {
    pub fn new(secrets_dir: &Path) -> Self {
        Self {
            agent: agent(),
            secrets_dir: secrets_dir.to_owned(),
            known: BTreeMap::new(),
        }
    }

    /// Reads every calendar of `instance` for the range `from` to `to`.
    pub fn run(
        &mut self,
        instance: &Instance,
        from: Timestamp,
        to: Timestamp,
        heartbeat: &Heartbeat,
    ) {
        self.known
            .retain(|id, _| instance.calendars.iter().any(|c| c.id.as_str() == id));
        for config in &instance.calendars {
            if heartbeat.stopping() {
                break; // nothing is planned from this read
            }
            let Some(account) = instance.accounts.iter().find(|a| a.id() == &config.account) else {
                continue; // validation guarantees the account exists
            };
            let known = self
                .known
                .entry(config.id.as_str().to_owned())
                .or_insert_with(|| Known::new(account, config));
            if &known.account != account || &known.config != config {
                *known = Known::new(account, config);
            }
            let before = known.error.clone();
            match read(&self.agent, &self.secrets_dir, known, from, to) {
                Ok(fallbacks) => {
                    known.last_success_at = Some(now());
                    known.error = None;
                    known.current = true;
                    if let Some(fallbacks) = fallbacks {
                        if fallbacks != known.fallbacks {
                            // What is new; what is still so was logged before.
                            for f in fallbacks.iter().filter(|f| !known.fallbacks.contains(f)) {
                                log!("warning: calendar \"{}\": {}", config.id, fallback_line(f));
                            }
                            if fallbacks.is_empty() && !known.fallbacks.is_empty() {
                                log!("calendar \"{}\" read without fallbacks again", config.id);
                            }
                        }
                        known.fallbacks = fallbacks;
                    }
                }
                Err(error) => {
                    known.error = Some(error);
                    known.current = false;
                }
            }
            if known.error != before {
                match &known.error {
                    Some(error) => log!("warning: calendar \"{}\": {error}", config.id),
                    None => log!("calendar \"{}\" readable again", config.id),
                }
            }
            heartbeat.beat();
        }
    }

    /// All known events with the id of their calendar.
    pub fn events(&self) -> Vec<(&str, &Event)> {
        self.known
            .iter()
            .flat_map(|(id, k)| k.events().map(move |e| (id.as_str(), e)))
            .collect()
    }

    /// The events of one calendar, if its last read succeeded.
    pub fn current_events(&self, id: &str) -> Option<Vec<&Event>> {
        self.known
            .get(id)
            .filter(|k| k.current)
            .map(|k| k.events().collect())
    }

    /// The objects of one calendar that are there but could not be read, by
    /// href.
    pub fn unreadable(&self, id: &str) -> BTreeSet<String> {
        self.known.get(id).map_or_default(|k| k.unreadable.clone())
    }

    /// Since when the events of one calendar are known, if its last read
    /// succeeded.
    pub fn known_from(&self, id: &str) -> Option<Timestamp> {
        self.known
            .get(id)
            .filter(|k| k.current)
            .and_then(|k| k.range)
            .map(|(start, _)| start)
    }

    /// Changes whenever an event changes, appears or disappears, in any
    /// calendar, except for the blocks in the target collection (under
    /// whatever calendar id), which the ledger keeps. Blocks another
    /// instance wrote elsewhere count.
    pub fn fingerprint(&self) -> u64 {
        let target = self
            .known
            .values()
            .find(|k| k.config.role == CalendarRole::Target);
        let mut hasher = DefaultHasher::new();
        for (id, known) in &self.known {
            let target = target.is_some_and(|t| {
                t.config
                    .same_collection(&t.account, &known.config, &known.account)
            });
            for (href, (etag, events)) in &known.objects {
                if target && events.iter().all(|e| e.recupero_task.is_some()) {
                    continue;
                }
                (id, href, etag).hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    pub fn status(&self) -> Vec<CalendarStatus> {
        self.known
            .iter()
            .map(|(id, k)| {
                let unexpanded = k.events().filter(|e| e.recurring).count();
                CalendarStatus {
                    id: id.clone(),
                    event_count: u32::try_from(k.events().count()).unwrap_or(u32::MAX),
                    last_success_at: k.last_success_at.clone(),
                    error: k.error.clone().or_else(|| fallback_summary(&k.fallbacks)).or_else(|| {
                        (unexpanded > 0).then(|| {
                            format!(
                                "the server did not expand {unexpanded} recurring event(s); only their first occurrence counts"
                            )
                        })
                    }),
                }
            })
            .collect()
    }

    /// Why the busy times may be incomplete, if they may be. A calendar the
    /// server failed on in a way Recupero worked around, such as one it
    /// cannot expand recurring events in, has all its events and does not
    /// count; [`Calendars::status`] still tells of it.
    pub fn error(&self) -> Option<String> {
        let failed: Vec<CalendarStatus> = self
            .status()
            .into_iter()
            .filter(|c| c.error.is_some() && self.known.get(&c.id).is_some_and(Known::incomplete))
            .collect();
        match failed.as_slice() {
            [] => None,
            [one] => Some(format!(
                "calendar \"{}\": {}",
                one.id,
                one.error.as_deref().unwrap_or_default()
            )),
            many => Some(format!(
                "{} calendars failed: {}",
                many.len(),
                many.iter()
                    .map(|c| format!("\"{}\"", c.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

impl Known {
    fn new(account: &Account, config: &Calendar) -> Self {
        Self {
            account: account.clone(),
            config: config.clone(),
            token: None,
            sync_token: None,
            range: None,
            objects: BTreeMap::new(),
            unreadable: BTreeSet::new(),
            last_success_at: None,
            error: None,
            fallbacks: Vec::new(),
            expansion_broken_at: None,
            sync_error: None,
            current: false,
        }
    }
}

fn read(
    agent: &Agent,
    secrets_dir: &Path,
    known: &mut Known,
    from: Timestamp,
    to: Timestamp,
) -> Result<Option<Vec<Fallback>>, String> {
    let Account::Caldav {
        url,
        username,
        password,
        ..
    } = &known.account;
    let password = password
        .resolve(secrets_dir)
        .map_err(|e| format!("cannot read secret file \"{}\": {e}", password.secret_file))?;
    let client = Client::new(agent, url, username, &password).map_err(|e| e.to_string())?;
    // A server known to fail on expansion is not asked to, for a while.
    let started = Timestamp::now();
    let skip_expansion = known
        .expansion_broken_at
        .is_some_and(|t| started.duration_since(t) < RETRY_EXPANSION);
    let retry_expansion = known.expansion_broken_at.is_some() && !skip_expansion;
    let client = if skip_expansion {
        client.without_expansion()
    } else {
        client
    };

    let path = known.config.collection.clone();
    let collection = client
        .collection(&path)
        .map_err(|e| crate::sync::collection_error(&e))?;
    if !collection.supports_vevent {
        return Err(format!("{path} cannot hold events"));
    }
    // To ask about expansion again, everything is read again: the server
    // may have been fixed (such as the calendar's time zone) without the
    // calendar's change token changing.
    let covered = !retry_expansion
        && known
            .range
            .is_some_and(|(start, end)| start <= from && end >= to);
    if covered && known.token.is_some() && known.token == collection.change_token {
        return Ok(None);
    }
    let mut fallbacks: Vec<Fallback> = Vec::new();
    if skip_expansion {
        // Still so; the client did not ask this time.
        fallbacks.extend(
            known
                .fallbacks
                .iter()
                .filter(|f| f.expansion_broken())
                .cloned(),
        );
    }

    // Whether the server failed on one of Recupero's blocks this time.
    let block_failed;
    if let (true, Some((start, end))) = (covered, known.range) {
        let (token, failed) = read_changes(&client, known, &path, (start, end), &mut fallbacks)?;
        block_failed = failed;
        if !block_failed {
            known.sync_token = token.or(collection.sync_token);
        }
    } else {
        let end = to.checked_add(MARGIN).unwrap_or(to);
        let read = client.events(&path, from, end).map_err(|e| e.to_string())?;
        fallbacks.extend(read.fallbacks);
        for (href, error) in &read.skipped {
            if !known.unreadable.contains(href) {
                log_skipped(&known.config, href, error);
            }
        }
        known.unreadable = read.skipped.into_iter().map(|(href, _)| href).collect();
        block_failed = fallbacks
            .iter()
            .any(|f| f.skipped() && f.object.as_deref().is_some_and(is_block));
        known.objects.clear();
        for event in read.events {
            known
                .objects
                .entry(event.href.clone())
                .or_insert_with(|| (event.etag.clone(), Vec::new()))
                .1
                .push(event);
        }
        known.range = Some((from, end));
        known.sync_token = if block_failed {
            None
        } else {
            collection.sync_token
        };
    }
    // Without a change token the next check asks for that block again.
    known.token = if block_failed {
        None
    } else {
        collection.change_token
    };
    if fallbacks.iter().any(Fallback::expansion_broken) {
        if known.expansion_broken_at.is_none() || retry_expansion {
            known.expansion_broken_at = Some(started);
        }
    } else if !skip_expansion {
        known.expansion_broken_at = None;
    }
    Ok(Some(fallbacks))
}

/// Reads what changed in a calendar whose events are known for `range`:
/// the objects the server lists as changed, with what it failed on. Returns
/// the token for the next time and whether the server failed on one of
/// Recupero's blocks.
fn read_changes(
    client: &Client,
    known: &mut Known,
    path: &str,
    (start, end): (Timestamp, Timestamp),
    fallbacks: &mut Vec<Fallback>,
) -> Result<(Option<String>, bool), String> {
    // Only what changed.
    let etags: BTreeMap<String, Option<String>> = known
        .objects
        .iter()
        .map(|(href, (etag, _))| (href.clone(), etag.clone()))
        .collect();
    let delta = client
        .delta(
            path,
            Content::Events { start, end },
            known.sync_token.as_deref(),
            &etags,
        )
        .map_err(|e| e.to_string())?;
    // What the server failed on for objects it did not send again is
    // still so.
    let fetched: BTreeSet<&str> = delta
        .changed
        .iter()
        .map(|o| o.href.as_str())
        .chain(delta.removed.iter().map(String::as_str))
        .chain(delta.failed.iter().map(|(h, _)| h.as_str()))
        .collect();
    fallbacks.extend(
        known
            .fallbacks
            .iter()
            .filter(|f| {
                f.object
                    .as_deref()
                    .is_some_and(|h| known.objects.contains_key(h) && !fetched.contains(h))
            })
            .cloned(),
    );
    fallbacks.extend(delta.fallbacks);
    if let Some(line) = known.sync_warning(delta.sync_error.map(|e| e.to_string())) {
        log!("{line}");
    }
    for href in &delta.removed {
        known.objects.remove(href);
        known.unreadable.remove(href);
    }
    known
        .unreadable
        .extend(delta.failed.iter().map(|(href, _)| href.clone()));
    let block_failed = delta.failed.iter().any(|(href, _)| is_block(href));
    for object in delta.changed {
        match parse_events_in(&object.href, &object.data, start, end) {
            Ok(mut events) => {
                for e in &mut events {
                    e.etag.clone_from(&object.etag);
                }
                known.unreadable.remove(&object.href);
                known.objects.insert(object.href, (object.etag, events));
            }
            Err(error) => {
                known.objects.remove(&object.href);
                if known.unreadable.insert(object.href.clone()) {
                    log_skipped(&known.config, &object.href, &error);
                }
            }
        }
    }
    Ok((delta.sync_token, block_failed))
}

/// Whether the object at `href` has the name of one of Recupero's blocks.
fn is_block(href: &str) -> bool {
    href.rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with(UID_PREFIX))
}

/// A fallback as a log line, naming the object it is about the way the
/// log names objects: by hash and the start of its name, never its path.
fn fallback_line(fallback: &Fallback) -> String {
    match &fallback.object {
        Some(href) => fallback.naming(&crate::redact::object_label(href)),
        None => fallback.to_string(),
    }
}

/// For `status.json`: that the server failed on requests and the events
/// may be incomplete. The log has the details.
fn fallback_summary(fallbacks: &[Fallback]) -> Option<String> {
    let skipped = fallbacks.iter().filter(|f| f.skipped()).count();
    if fallbacks.iter().any(Fallback::expansion_broken) {
        let mut text = EXPANSION_BROKEN.to_owned();
        if skipped > 0 {
            let _ = write!(
                text,
                "; the server also fails on {skipped} calendar object(s), whose events are missing"
            );
        }
        return Some(text);
    }
    match (fallbacks.is_empty(), skipped) {
        (true, _) => None,
        (false, 0) => Some(format!(
            "the server failed on {} request(s); read in another way, see the log",
            fallbacks.len()
        )),
        (false, n) => Some(format!(
            "the server fails on {n} calendar object(s); their events are missing, see the log"
        )),
    }
}

fn log_skipped(config: &Calendar, href: &str, error: &recupero_caldav::ParseError) {
    log!(
        "warning: calendar \"{}\": skipped {}: {error}",
        config.id,
        crate::redact::object_label(href)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caldav_stub::Stub;
    use recupero_caldav::test_server::Reply;
    use recupero_caldav::{DateValue, EventStatus};

    const CONFIG: &str = r#"{
        "schema_version": 1, "timezone": "UTC",
        "accounts": [{"id": "home", "type": "caldav", "url": "https://dav.example.test/",
                      "username": "alex", "password": {"secret_file": "pw"}}],
        "calendars": [
            {"id": "main", "account": "home", "collection": "/c/main/", "role": "target"},
            {"id": "other", "account": "home", "collection": "/c/other/", "role": "busy"},
            {"id": "main-busy", "account": "home", "collection": "/c/main", "role": "busy"}
        ]
    }"#;

    fn block(etag: &str) -> Event {
        let start: Timestamp = "2027-03-29T09:00:00Z".parse().unwrap();
        Event {
            uid: "b".into(),
            href: "/c/b.ics".into(),
            start: DateValue::Instant(start),
            end: Some(DateValue::Instant(start + SignedDuration::from_hours(1))),
            duration: None,
            transparent: false,
            status: EventStatus::Confirmed,
            categories: Vec::new(),
            color: None,
            recupero_task: Some("task-1".into()),
            recupero_hash: None,
            recupero_item: None,
            recupero_travel: None,
            summary: None,
            description: None,
            location: None,
            geo: None,
            recurring: false,
            etag: Some(etag.into()),
        }
    }

    /// Calendars that know `instance`'s calendars, each with no events.
    fn known(instance: &Instance) -> Calendars {
        let mut calendars = Calendars::new(Path::new("."));
        for config in &instance.calendars {
            let account = instance
                .accounts
                .iter()
                .find(|a| a.id() == &config.account)
                .unwrap();
            calendars
                .known
                .insert(config.id.as_str().to_owned(), Known::new(account, config));
        }
        calendars
    }

    fn put(calendars: &mut Calendars, id: &str, event: Event) {
        let known = calendars.known.get_mut(id).unwrap();
        known
            .objects
            .insert(event.href.clone(), (event.etag.clone(), vec![event]));
    }

    #[test]
    fn a_block_changes_the_fingerprint_outside_the_target_only() {
        // Arrange
        let instance = recupero_config::parse(CONFIG.as_bytes()).unwrap();
        let mut calendars = known(&instance);
        let empty = calendars.fingerprint();

        // Act
        put(&mut calendars, "main", block("1"));
        let own = calendars.fingerprint();
        put(&mut calendars, "other", block("1"));
        let foreign = calendars.fingerprint();
        put(&mut calendars, "other", block("2"));
        let moved = calendars.fingerprint();

        // Assert
        assert_eq!(own, empty, "this instance's blocks are kept by its ledger");
        assert_ne!(foreign, own, "another instance's new block counts");
        assert_ne!(moved, foreign, "another instance's changed block counts");
    }

    #[test]
    fn own_blocks_leave_the_fingerprint_under_another_id_for_the_target() {
        // Arrange
        let instance = recupero_config::parse(CONFIG.as_bytes()).unwrap();
        let mut calendars = known(&instance);
        let empty = calendars.fingerprint();

        // Act
        put(&mut calendars, "main-busy", block("1"));
        let listed_again = calendars.fingerprint();

        // Assert
        assert_eq!(listed_again, empty);
    }

    #[test]
    fn a_fallback_on_one_object_names_it_without_its_path() {
        let on_object = Fallback {
            request: "REPORT calendar-multiget with expand",
            status: 500,
            object: Some("/dav.php/calendars/someone/work/broken-event.ics".to_owned()),
            instead: "read it without expansion",
        };
        let line = fallback_line(&on_object);
        let label = crate::redact::object_label("/dav.php/calendars/someone/work/broken-event.ics");
        assert_eq!(
            line,
            format!(
                "REPORT calendar-multiget with expand: HTTP 500 on {label}; read it without expansion"
            )
        );
        assert!(line.contains("\"brok…\""), "{line}");
        assert!(
            !line.contains("/dav.php") && !line.contains("someone"),
            "{line}"
        );

        let general = Fallback {
            request: "REPORT calendar-query with expand",
            status: 500,
            object: None,
            instead: "read by calendar-multiget instead",
        };
        assert_eq!(
            fallback_line(&general),
            "REPORT calendar-query with expand: HTTP 500; read by calendar-multiget instead"
        );
    }

    #[test]
    fn a_skipped_object_counts_as_missing_events() {
        let skipped = Fallback {
            request: "REPORT calendar-multiget",
            status: 500,
            object: Some("/cal/x.ics".to_owned()),
            instead: "skipped",
        };
        assert!(skipped.skipped());
        let summary = fallback_summary(&[skipped]).unwrap();
        assert!(summary.contains("1 calendar object(s)"), "{summary}");
    }

    #[test]
    fn a_failed_sync_collection_of_a_calendar_is_logged_once() {
        let instance = recupero_config::parse(CONFIG.as_bytes()).unwrap();
        let mut calendars = known(&instance);
        let main = calendars.known.get_mut("main").unwrap();
        let failed = Some("HTTP 500".to_owned());

        let line = "warning: calendar \"main\": HTTP 500; all events are compared instead";
        assert_eq!(main.sync_warning(failed.clone()).as_deref(), Some(line));
        assert_eq!(main.sync_warning(failed.clone()), None);
        assert_eq!(main.sync_warning(None), None);
        assert_eq!(main.sync_warning(failed).as_deref(), Some(line));
    }

    #[test]
    fn a_refused_sync_collection_of_a_calendar_is_noted() {
        let stub = Stub::start(&[("/c/main/", "VEVENT")]);
        stub.enable_sync();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), "x\n").unwrap();
        let config = CONFIG.replace("https://dav.example.test/", &stub.url());
        let mut instance = recupero_config::parse(config.as_bytes()).unwrap();
        instance.calendars.truncate(1);
        let mut calendars = Calendars::new(dir.path());
        let heartbeat = Heartbeat::new(std::time::Duration::from_secs(60));
        let from: Timestamp = "2027-03-01T00:00:00Z".parse().unwrap();
        let to = from + SignedDuration::from_hours(24 * 14);
        calendars.run(&instance, from, to, &heartbeat);

        stub.fail(|seen| {
            seen.body
                .contains("sync-collection")
                .then(|| Reply::status(500))
        });
        // A new event changes the calendar, so that the changes are asked for.
        stub.put(
            "/c/main/",
            "e.ics",
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
             UID:e\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:20270302T090000Z\r\n\
             DTEND:20270302T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        calendars.run(&instance, from, to, &heartbeat);

        let main = &calendars.known["main"];
        assert!(main.sync_error.is_some());
        assert_eq!(main.events().count(), 1);
    }
}
