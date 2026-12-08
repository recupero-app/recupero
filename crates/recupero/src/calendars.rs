//! Reads the configured calendars to learn when the user is busy.
//!
//! Each read asks for the calendar's change token first and fetches its
//! events only if the calendar changed or the planning range moved past
//! what was fetched. The server expands recurring events. A failing
//! calendar keeps its last known events and is tried again at the next
//! interval.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use recupero_caldav::{Agent, Client, Event, agent};
use recupero_config::{Account, Calendar, CalendarStatus, Instance};

use crate::health::Heartbeat;
use crate::sync::object_label;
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
    /// The range the events were fetched for.
    range: Option<(Timestamp, Timestamp)>,
    events: Vec<Event>,
    /// Recurring events the server returned unexpanded.
    unexpanded: usize,
    last_success_at: Option<String>,
    error: Option<String>,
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
                }
                Err(error) => known.error = Some(error),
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
            .flat_map(|(id, k)| k.events.iter().map(move |e| (id.as_str(), e)))
            .collect()
    }

    pub fn status(&self) -> Vec<CalendarStatus> {
        self.known
            .iter()
            .map(|(id, k)| CalendarStatus {
                id: id.clone(),
                event_count: u32::try_from(k.events.len()).unwrap_or(u32::MAX),
                last_success_at: k.last_success_at.clone(),
                error: k.error.clone().or_else(|| {
                    (k.unexpanded > 0).then(|| {
                        format!(
                            "the server did not expand {} recurring event(s); only their first occurrence counts",
                            k.unexpanded
                        )
                    })
                }),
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
            range: None,
            events: Vec::new(),
            unexpanded: 0,
            last_success_at: None,
            error: None,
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

    let path = &known.config.collection;
    let collection = client.collection(path).map_err(|e| e.to_string())?;
    if !collection.supports_vevent {
        return Err(format!("{path} cannot hold events"));
    }
    let covered = known
        .range
        .is_some_and(|(start, end)| start <= from && end >= to);
    if covered && known.token.is_some() && known.token == collection.change_token {
        return Ok(());
    }

    let end = to.checked_add(MARGIN).unwrap_or(to);
    let read = client.events(path, from, end).map_err(|e| e.to_string())?;
    for (href, error) in &read.skipped {
        eprintln!(
            "warning: calendar \"{}\": skipped {}: {error}",
            known.config.id,
            object_label(href)
        );
    }
    known.unexpanded = read.events.iter().filter(|e| e.recurring).count();
    known.events = read.events;
    known.token = collection.change_token;
    known.range = Some((from, end));
    Ok(())
}
