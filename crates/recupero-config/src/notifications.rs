use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::secret::SecretRef;

/// Largest allowed [`NtfyEvents::block_soon_minutes`].
pub const MAX_BLOCK_SOON_MINUTES: u32 = 120;

/// Push notifications about the plan. Off unless a channel is set up and
/// enabled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Notifications {
    /// Notifications through an ntfy server (<https://ntfy.sh>).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ntfy: Option<Ntfy>,
}

impl Notifications {
    /// Whether nothing is set, so that the section can be left out.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ntfy.is_none()
    }

    /// The ntfy settings, if notifications through ntfy are on.
    #[must_use]
    pub fn active_ntfy(&self) -> Option<&Ntfy> {
        self.ntfy.as_ref().filter(|n| n.enabled)
    }
}

/// An ntfy server and topic the worker publishes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ntfy {
    /// Send notifications.
    #[serde(default)]
    pub enabled: bool,
    /// Base URL of the ntfy server, for example `http://ntfy:80` or
    /// `https://ntfy.sh`.
    pub url: String,
    /// Topic to publish to.
    #[schemars(regex(pattern = r"^[A-Za-z0-9_-]{1,64}$"))]
    pub topic: String,
    /// Access token, sent as `Authorization: Bearer`. Leave out for a
    /// topic that needs none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<SecretRef>,
    /// Priority of the notifications; errors are sent one level higher.
    #[serde(default)]
    pub priority: NtfyPriority,
    /// Put the titles of tasks and blocks into the notifications. Off:
    /// they name the kind of problem only.
    #[serde(default = "yes")]
    pub include_titles: bool,
    /// Which events notify.
    #[serde(default)]
    pub events: NtfyEvents,
}

fn yes() -> bool {
    true
}

/// Priority of an ntfy message.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum NtfyPriority {
    Min,
    Low,
    #[default]
    Default,
    High,
    Urgent,
}

impl NtfyPriority {
    /// ntfy's number for the priority, 1 to 5.
    #[must_use]
    pub fn level(self) -> u8 {
        match self {
            Self::Min => 1,
            Self::Low => 2,
            Self::Default => 3,
            Self::High => 4,
            Self::Urgent => 5,
        }
    }
}

/// Which events notify. Each one notifies once when it starts, not on
/// every planning run.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one switch per kind of event, as in instance.json"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NtfyEvents {
    /// A task with a due date finds no time before it.
    #[serde(default = "yes")]
    pub no_time: bool,
    /// A task is planned, but ends after its due date.
    #[serde(default = "yes")]
    pub late: bool,
    /// A task without a due date is put off past the planning horizon.
    #[serde(default)]
    pub deferred: bool,
    /// The other conflicts: a block moved by hand overlaps a busy time or
    /// travel time, or a block was changed on the server while Recupero
    /// wrote it.
    #[serde(default)]
    pub other_conflicts: bool,
    /// Reading the task lists or calendars or writing the blocks fails,
    /// and when it works again.
    #[serde(default = "yes")]
    pub errors: bool,
    /// A block starts within `block_soon_minutes`.
    #[serde(default)]
    pub block_soon: bool,
    /// Minutes before a block's start for `block_soon`.
    #[serde(default = "default_block_soon_minutes")]
    #[schemars(range(min = 1, max = 120))]
    pub block_soon_minutes: u32,
}

impl Default for NtfyEvents {
    fn default() -> Self {
        Self {
            no_time: true,
            late: true,
            deferred: false,
            other_conflicts: false,
            errors: true,
            block_soon: false,
            block_soon_minutes: default_block_soon_minutes(),
        }
    }
}

fn default_block_soon_minutes() -> u32 {
    5
}

impl Notifications {
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        let Some(ntfy) = &self.ntfy else {
            return Ok(());
        };
        let at = "/notifications/ntfy";
        let url = ntfy.url.as_str();
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"));
        if !rest.is_some_and(|r| {
            let host = r.split('/').next().unwrap_or_default();
            !host.is_empty() && !r.contains(['?', '#', '@']) && !r.chars().any(char::is_whitespace)
        }) {
            return Err(ConfigError::at(
                format!("{at}/url"),
                "must be an http:// or https:// URL without query, fragment or user name",
            ));
        }
        let topic = ntfy.topic.as_str();
        if topic.is_empty()
            || topic.len() > 64
            || !topic
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(ConfigError::at(
                format!("{at}/topic"),
                "must be 1 to 64 characters from A-Z, a-z, 0-9, '_' and '-'",
            ));
        }
        if ntfy.token.as_ref().is_some_and(|t| !t.is_valid()) {
            return Err(ConfigError::at(
                format!("{at}/token/secret_file"),
                "must be a plain file name without path separators",
            ));
        }
        if !(1..=MAX_BLOCK_SOON_MINUTES).contains(&ntfy.events.block_soon_minutes) {
            return Err(ConfigError::at(
                format!("{at}/events/block_soon_minutes"),
                format!("must be between 1 and {MAX_BLOCK_SOON_MINUTES}"),
            ));
        }
        Ok(())
    }
}
