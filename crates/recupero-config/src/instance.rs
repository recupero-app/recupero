use std::collections::HashSet;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::planning::Planning;
use crate::secret::SecretRef;

/// Version of the `instance.json` format this build reads and writes. It is
/// raised only for incompatible changes.
pub const SCHEMA_VERSION: u32 = 1;

/// File name of the configuration inside the configuration directory.
pub const INSTANCE_FILE_NAME: &str = "instance.json";

/// The complete configuration of one Recupero instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    /// Format version of this document.
    #[schemars(range(min = 1))]
    pub schema_version: u32,
    /// IANA time zone used for scheduling, for example `Europe/Berlin`.
    pub timezone: String,
    /// Servers that Recupero connects to.
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// Task lists to read tasks from.
    #[serde(default)]
    pub task_sources: Vec<TaskSource>,
    /// Calendars to read busy times from or to write scheduled events to.
    #[serde(default)]
    pub calendars: Vec<Calendar>,
    /// How the worker keeps in step with the servers.
    #[serde(default)]
    pub sync: SyncSettings,
    /// How tasks are planned into free time.
    #[serde(default)]
    pub planning: Planning,
}

/// Smallest allowed [`SyncSettings::interval_seconds`].
pub const MIN_SYNC_INTERVAL: u32 = 30;
/// Largest allowed [`SyncSettings::interval_seconds`] (one day).
pub const MAX_SYNC_INTERVAL: u32 = 86_400;

/// How the worker keeps in step with the servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncSettings {
    /// Seconds between two reads of the task sources. A changed
    /// configuration is read at once. Lower values notice changes sooner
    /// but cost more energy and server load.
    #[serde(default = "default_sync_interval")]
    #[schemars(range(min = 30, max = 86_400))]
    pub interval_seconds: u32,
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            interval_seconds: default_sync_interval(),
        }
    }
}

fn default_sync_interval() -> u32 {
    300
}

/// Stable identifier of a list entry. The worker uses it to tell which
/// entries a reload added, changed or removed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Id(#[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,62}$"))] String);

impl Id {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn is_valid(&self) -> bool {
        let bytes = self.0.as_bytes();
        (1..=63).contains(&bytes.len())
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A server that Recupero connects to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Account {
    /// A `CalDAV` server.
    Caldav {
        id: Id,
        /// Base URL of the server (`http://` or `https://`). Task lists
        /// are discovered from here; `/.well-known/caldav` is tried too.
        url: String,
        username: String,
        password: SecretRef,
    },
}

impl Account {
    #[must_use]
    pub fn id(&self) -> &Id {
        match self {
            Account::Caldav { id, .. } => id,
        }
    }

    /// The secret this account needs.
    #[must_use]
    pub fn secret(&self) -> &SecretRef {
        match self {
            Account::Caldav { password, .. } => password,
        }
    }
}

/// A task list on an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSource {
    pub id: Id,
    /// Id of the account the task list lives on.
    pub account: Id,
    /// Path of the task list on the server, for example
    /// `/dav.php/calendars/alex/tasks/`. If omitted, the worker reads every
    /// task list it finds on the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
}

/// A calendar on an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Calendar {
    pub id: Id,
    /// Id of the account the calendar lives on.
    pub account: Id,
    /// Path of the collection on the server.
    pub collection: String,
    pub role: CalendarRole,
    /// Which of the calendar's events block time. Cancelled events never
    /// do.
    #[serde(default)]
    pub busy: BusyMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CalendarRole {
    /// Recupero writes scheduled events to this calendar. Its existing
    /// events count as busy time.
    Target,
    /// Recupero only reads this calendar to learn when you are busy.
    Busy,
}

/// Which events of a calendar block time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BusyMode {
    /// An event blocks time unless it is marked as free
    /// (`TRANSP:TRANSPARENT`).
    #[default]
    Auto,
    /// Every event blocks time, for example in a holiday calendar.
    Always,
    /// No event blocks time, for example in a birthday calendar.
    Never,
}

/// Parses and validates an `instance.json` document.
pub fn parse(bytes: &[u8]) -> Result<Instance, ConfigError> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| ConfigError::document(format!("not valid JSON: {e}")))?;

    // Check the version first, so that a newer document is reported as such
    // and not as a list of unknown fields.
    match value.get("schema_version").map(serde_json::Value::as_u64) {
        None => return Err(ConfigError::at("/schema_version", "missing")),
        Some(None | Some(0)) => {
            return Err(ConfigError::at(
                "/schema_version",
                "must be a positive integer",
            ));
        }
        Some(Some(version)) if version > u64::from(SCHEMA_VERSION) => {
            return Err(ConfigError::at(
                "/schema_version",
                format!(
                    "version {version} is newer than this build supports (up to {SCHEMA_VERSION})"
                ),
            ));
        }
        Some(Some(_)) => {}
    }

    let instance: Instance = serde_path_to_error::deserialize(value).map_err(|e| {
        let path = pointer(e.path());
        ConfigError {
            path: (!path.is_empty()).then_some(path),
            message: e.inner().to_string(),
        }
    })?;
    instance.validate()?;
    Ok(instance)
}

fn pointer(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment;
    let mut out = String::new();
    for segment in path {
        match segment {
            Segment::Seq { index } => {
                out.push('/');
                out.push_str(&index.to_string());
            }
            Segment::Map { key } => {
                out.push('/');
                out.push_str(&key.replace('~', "~0").replace('/', "~1"));
            }
            Segment::Enum { .. } | Segment::Unknown => {}
        }
    }
    out
}

impl Instance {
    /// Checks everything the types alone cannot express. Returns the first
    /// problem found.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if jiff::tz::TimeZone::get(&self.timezone).is_err() {
            return Err(ConfigError::at("/timezone", "unknown IANA time zone"));
        }

        let mut accounts = HashSet::new();
        for (i, account) in self.accounts.iter().enumerate() {
            let at = format!("/accounts/{i}");
            check_id(account.id(), &mut accounts, &at)?;
            let Account::Caldav {
                url,
                username,
                password,
                ..
            } = account;
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err(ConfigError::at(
                    format!("{at}/url"),
                    "must start with https:// or http://",
                ));
            }
            if username.is_empty() {
                return Err(ConfigError::at(
                    format!("{at}/username"),
                    "must not be empty",
                ));
            }
            if !password.is_valid() {
                return Err(ConfigError::at(
                    format!("{at}/password/secret_file"),
                    "must be a plain file name without path separators",
                ));
            }
        }

        let mut task_sources = HashSet::new();
        for (i, source) in self.task_sources.iter().enumerate() {
            let at = format!("/task_sources/{i}");
            check_id(&source.id, &mut task_sources, &at)?;
            check_reference(&source.account, &accounts, &at)?;
            if let Some(collection) = &source.collection {
                check_collection(collection, &at)?;
            }
        }

        if !(MIN_SYNC_INTERVAL..=MAX_SYNC_INTERVAL).contains(&self.sync.interval_seconds) {
            return Err(ConfigError::at(
                "/sync/interval_seconds",
                format!("must be between {MIN_SYNC_INTERVAL} and {MAX_SYNC_INTERVAL}"),
            ));
        }

        let mut calendars = HashSet::new();
        for (i, calendar) in self.calendars.iter().enumerate() {
            let at = format!("/calendars/{i}");
            check_id(&calendar.id, &mut calendars, &at)?;
            check_reference(&calendar.account, &accounts, &at)?;
            check_collection(&calendar.collection, &at)?;
        }

        self.planning.validate(&calendars, &task_sources)
    }
}

pub(crate) fn check_id<'a>(
    id: &'a Id,
    seen: &mut HashSet<&'a str>,
    at: &str,
) -> Result<(), ConfigError> {
    if !id.is_valid() {
        return Err(ConfigError::at(
            format!("{at}/id"),
            "must be 1 to 63 characters from a-z, 0-9, '_' and '-', starting with a letter or digit",
        ));
    }
    if !seen.insert(id.as_str()) {
        return Err(ConfigError::at(
            format!("{at}/id"),
            format!("duplicate id \"{id}\""),
        ));
    }
    Ok(())
}

fn check_reference(account: &Id, accounts: &HashSet<&str>, at: &str) -> Result<(), ConfigError> {
    if accounts.contains(account.as_str()) {
        Ok(())
    } else {
        Err(ConfigError::at(
            format!("{at}/account"),
            format!("no account with id \"{account}\""),
        ))
    }
}

fn check_collection(collection: &str, at: &str) -> Result<(), ConfigError> {
    if collection.starts_with('/') {
        Ok(())
    } else {
        Err(ConfigError::at(
            format!("{at}/collection"),
            "must be a path starting with '/'",
        ))
    }
}
