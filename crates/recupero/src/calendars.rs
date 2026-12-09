//! Reads the configured calendars to learn when the user is busy, and the
//! target calendar's blocks.
//!
//! Each read asks for the calendar's change token first. If it changed,
//! only what changed is fetched: the server lists the changes
//! (`sync-collection`), or else the `ETag`s of all events are compared.
//! Everything is fetched again only the first time and when the planning
//! range moves past what was fetched. The server expands recurring events.
//! A failing calendar keeps its last known events and is tried again at
//! the next check.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use recupero_caldav::{Agent, Client, Content, Event, agent, parse_events};
use recupero_config::{Account, Calendar, CalendarStatus, Instance};

use crate::health::Heartbeat;
use crate::worker::now;

/// Fetched beyond the planning range, so that a range that moves on by a
/// day does not need a new fetch.
const MARGIN: SignedDuration = SignedDuration::from_hours(7 * 24);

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
    last_success_at: Option<String>,
    error: Option<String>,
    /// Whether the last read succeeded, so the events are current.
    current: bool,
}

impl Known {
    fn events(&self) -> impl Iterator<Item = &Event> {
        self.objects.values().flat_map(|(_, events)| events)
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
                Ok(()) => {
                    known.last_success_at = Some(now());
                    known.error = None;
                    known.current = true;
                }
                Err(error) => {
                    known.error = Some(error);
                    known.current = false;
                }
            }
            if known.error != before {
                match &known.error {
                    Some(error) => eprintln!("warning: calendar \"{}\": {error}", config.id),
                    None => eprintln!("calendar \"{}\" readable again", config.id),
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

    /// Changes whenever an event that is not one of Recupero's blocks
    /// changes, appears or disappears, in any calendar.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for (id, known) in &self.known {
            for (href, (etag, events)) in &known.objects {
                if events.iter().all(|e| e.recupero_task.is_some()) {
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
                    error: k.error.clone().or_else(|| {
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

    /// Why the busy times may be incomplete, if they may be.
    pub fn error(&self) -> Option<String> {
        let failed: Vec<CalendarStatus> = self
            .status()
            .into_iter()
            .filter(|c| c.error.is_some())
            .collect();
        match failed.as_slice() {
            [] => None,
            [one] => Some(format!(
                "calendar \"{}\": {}",
                one.id,
                one.error.as_deref().unwrap_or_default()
            )),
            many => Some(format!("{} calendars failed", many.len())),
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
            last_success_at: None,
            error: None,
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
) -> Result<(), String> {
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

    let path = known.config.collection.clone();
    let collection = client.collection(&path).map_err(|e| e.to_string())?;
    if !collection.supports_vevent {
        return Err(format!("{path} cannot hold events"));
    }
    let covered = known
        .range
        .is_some_and(|(start, end)| start <= from && end >= to);
    if covered && known.token.is_some() && known.token == collection.change_token {
        return Ok(());
    }

    if let (true, Some((start, end))) = (covered, known.range) {
        // Only what changed.
        let etags: BTreeMap<String, Option<String>> = known
            .objects
            .iter()
            .map(|(href, (etag, _))| (href.clone(), etag.clone()))
            .collect();
        let delta = client
            .delta(
                &path,
                Content::Events { start, end },
                known.sync_token.as_deref(),
                &etags,
            )
            .map_err(|e| e.to_string())?;
        for href in &delta.removed {
            known.objects.remove(href);
        }
        for object in delta.changed {
            match parse_events(&object.href, &object.data) {
                Ok(mut events) => {
                    for e in &mut events {
                        e.etag.clone_from(&object.etag);
                    }
                    known.objects.insert(object.href, (object.etag, events));
                }
                Err(error) => {
                    log_skipped(&known.config, &object.href, &error);
                    known.objects.remove(&object.href);
                }
            }
        }
        known.sync_token = delta.sync_token.or(collection.sync_token);
    } else {
        let end = to.checked_add(MARGIN).unwrap_or(to);
        let read = client.events(&path, from, end).map_err(|e| e.to_string())?;
        for (href, error) in &read.skipped {
            log_skipped(&known.config, href, error);
        }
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
        known.sync_token = collection.sync_token;
    }
    known.token = collection.change_token;
    Ok(())
}

fn log_skipped(config: &Calendar, href: &str, error: &recupero_caldav::ParseError) {
    eprintln!(
        "warning: calendar \"{}\": skipped {}: {error}",
        config.id,
        crate::sync::object_label(href)
    );
}
