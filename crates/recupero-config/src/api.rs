//! The documents of the worker's internal HTTP API (`RECUPERO_API_ADDR`).
//!
//! The API is meant for the configuration UI next to the worker and is
//! never published. Every request carries the worker's key as
//! `Authorization: Bearer <key>` (see [`crate::api_key`]); one without it,
//! or with another key, is answered with 401. Everything here stays in
//! memory; task titles and category names in particular are never written
//! to disk or logged.
//!
//! | Method and path              | Request              | Answer            |
//! | :--------------------------- | :------------------- | :---------------- |
//! | `GET /v1/status`             |                      | [`Status`]        |
//! | `GET /v1/plan`               |                      | [`PlanView`]      |
//! | `GET /v1/categories`         |                      | [`Categories`]    |
//! | `POST /v1/caldav-test`       | [`CaldavTest`]       | [`CaldavResult`]  |
//! | `POST /v1/preview`           | [`PreviewRequest`]   | [`PlanView`]      |
//! | `DELETE /v1/preview/<id>`    |                      | `204`             |
//! | `GET /v1/tasks`              |                      | [`TaskList`]      |
//! | `PUT /v1/tasks/<uid>/controls` | [`ControlsChange`] | [`TaskEntry`]     |
//! | `POST /v1/tasks/<uid>/reset` |                    | [`BlocksDeleted`] |
//! | `DELETE /v1/blocks/<uid>`  |                      | `204`             |
//!
//! Errors are answered with a 4xx or 5xx status and an [`ApiError`]. More
//! than [`CALDAV_TESTS_PER_MINUTE`] connection tests within a minute are
//! answered with 429; one preview runs at a time, others get 409.
//!
//! A change of controls needs `If-Match` with the to-do's `ETag` from
//! [`TaskList`] (428 without); if the to-do changed since, it is answered
//! with 409. `<uid>` is percent-encoded. The worker changes only the
//! to-do's `X-RECUPERO-*` controls and its `LAST-MODIFIED`, and only on
//! such a request; more than [`CONTROL_CHANGES_PER_MINUTE`] within a minute
//! are answered with 429.
//!
//! Rescheduling is deleting: `DELETE /v1/blocks/<uid>` deletes one of
//! Recupero's blocks ([`TaskBlock`]) from the target calendar, so its time
//! is planned anew; `POST /v1/tasks/<uid>/reset` deletes every block of
//! the open to-do that has begun, so none of it counts as done any more.
//! Both delete only blocks that still have the `ETag` Recupero knows (409
//! otherwise), are refused with 409 in a dry run and count toward
//! [`CONTROL_CHANGES_PER_MINUTE`].
//!
//! [`Status`]: crate::Status

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{Conflict, Id, WriteStatus};

/// Prefix of every path of this version of the API.
pub const API_PREFIX: &str = "/v1";

/// What went wrong with a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    /// JSON Pointer into the request's configuration, if the error is
    /// about one value of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// The categories in use on the `CalDAV` server: the distinct `CATEGORIES`
/// of the to-dos of the task sources and of the events of the calendars,
/// as last read, ordered without regard to case. Names that differ in case
/// only are one, spelt as first seen; Recupero's own category of its
/// blocks is left out. The UI offers them for the fields that take a
/// category: a calendar app such as Thunderbird keeps its list of
/// categories locally, so a category reaches the server only once an item
/// uses it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Categories {
    pub categories: Vec<String>,
}

/// Asks the worker to connect to a `CalDAV` account and to list what it
/// finds: either an account of the saved `instance.json`, by id, with its
/// URL, user name and secret file as saved there; or a new account that is
/// not saved yet, with a password typed once for this test.
///
/// A saved account's secret goes only to that account's URL: a request
/// cannot pair a URL with a secret file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaldavTest {
    /// Id of an account in the saved `instance.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Id>,
    /// An account that is not saved yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_account: Option<NewAccount>,
}

/// An account to test before it is saved. The password is used for this
/// one test only: it is never stored, logged or sent back.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAccount {
    pub url: String,
    pub username: String,
    pub password: String,
}

impl fmt::Debug for NewAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewAccount")
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// The outcome of a [`CaldavTest`]: a summary only. Nothing the server
/// sent is passed on but the calendars' paths, display names and kinds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaldavResult {
    /// The server answered over HTTP.
    pub reachable: bool,
    /// The server accepted the user name and password and named the
    /// calendar home.
    pub auth_ok: bool,
    /// What went wrong, if something did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CaldavError>,
    /// The calendars found.
    #[serde(default)]
    pub collections: Vec<CollectionInfo>,
}

/// Why a [`CaldavTest`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaldavError {
    /// The account's secret file is missing or cannot be read.
    SecretUnavailable,
    /// The URL is not usable.
    InvalidUrl,
    /// No connection: unknown host, refused, timed out.
    Unreachable,
    /// The server's TLS certificate is not trusted, or the handshake
    /// failed.
    Tls,
    /// The server refused the user name or password (HTTP 401 or 403).
    AuthFailed,
    /// The server redirected to another scheme, host or port, or too
    /// often; the redirect was not followed.
    RedirectRefused,
    /// No `CalDAV` found at the URL.
    NotCaldav,
    /// The server answered with another error.
    ServerError,
}

/// Connection tests allowed per minute.
pub const CALDAV_TESTS_PER_MINUTE: usize = 5;

/// A calendar found on an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionInfo {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether it may hold to-dos (a task list).
    pub tasks: bool,
    /// Whether it may hold events.
    pub events: bool,
}

/// Asks the worker to plan with a configuration that is not saved: it
/// reads the task lists and calendars of that configuration and plans,
/// but writes nothing to the target calendar and nothing to disk. Its
/// accounts must be those of the saved `instance.json`, unchanged, so a
/// preview cannot pair a URL with a secret file either.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    /// The configuration, as `instance.json` would hold it.
    pub instance: serde_json::Value,
    /// Also write the planned blocks to a temporary calendar on the target
    /// calendar's account, if the server can create one. It is deleted
    /// with `DELETE /v1/preview/<id>` or after [`PREVIEW_CALENDAR_MINUTES`].
    #[serde(default)]
    pub calendar: bool,
}

/// How long a temporary preview calendar lives at most.
pub const PREVIEW_CALENDAR_MINUTES: u32 = 30;

/// A plan as the UI shows it: the blocks with their titles, the busy
/// times around them and what became of each task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanView {
    /// When the plan was made (RFC 3339, UTC).
    pub planned_at: String,
    /// End of the planning horizon (RFC 3339, UTC).
    pub horizon_end: String,
    /// IANA time zone of the configuration.
    pub timezone: String,
    pub blocks: Vec<BlockView>,
    pub busy: Vec<BusyView>,
    pub tasks: Vec<TaskView>,
    #[serde(default)]
    pub conflicts: Vec<Conflict>,
    /// What was written, or for a preview what would be written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<WriteStatus>,
    /// Problems reading the task lists or calendars.
    #[serde(default)]
    pub errors: Vec<String>,
    /// Blocks that stay in the calendar although the worker cannot act on
    /// them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<KeptBlocks>,
    /// The temporary calendar of a preview, if one was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_calendar: Option<PreviewCalendar>,
}

/// Blocks the worker keeps in the calendar because it cannot act on them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptBlocks {
    pub reason: KeptReason,
    /// Id in `instance.json` of the task source or calendar they belong to,
    /// if it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptReason {
    /// Their to-dos may be in a task list that could not be read.
    UnreadTaskList,
    /// The blocks themselves cannot be read in the target calendar.
    Unreadable,
}

/// A planned block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockView {
    /// `UID` of the to-do, or for travel to an event the event's.
    pub task: String,
    /// Key of the checklist item, for a block of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// `to` or `back` for a travel block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel: Option<String>,
    pub title: String,
    /// Id of the context it is planned in; empty for travel.
    pub context: String,
    pub start: String,
    pub end: String,
}

/// A time that is taken by an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusyView {
    /// Id of the calendar.
    pub calendar: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub start: String,
    pub end: String,
}

/// What became of one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskView {
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    pub title: String,
    /// `scheduled`, `late`, `no_time` or `deferred`.
    pub outcome: String,
    pub overdue: bool,
    pub planned_minutes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish: Option<String>,
}

/// The temporary calendar of a preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewCalendar {
    /// Id to delete it with.
    pub id: String,
    /// Path on the server, when it was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// When it is deleted at the latest (RFC 3339, UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Why there is none, for example because the server cannot create
    /// calendars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The open to-dos with their controls (`GET /v1/tasks`), as last read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskList {
    pub tasks: Vec<TaskEntry>,
}

/// One open to-do: what identifies it, the standard fields that steer its
/// planning (read only: they are changed in the task app), its controls as
/// set and how it is planned in the end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEntry {
    pub uid: String,
    /// Id of the task source it was read from.
    pub source: String,
    pub title: String,
    /// `ETag` to send as `If-Match` when changing the controls; none if
    /// the server sent none, and then they cannot be changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// `UID` of the parent to-do, for a subtask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// `DUE`, as RFC 3339 (UTC) or a date (`YYYY-MM-DD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// `DTSTART`, in the same forms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// The task app's estimate (`X-ESTIMATED-DURATION`, else `DURATION`)
    /// in whole minutes, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_minutes: Option<u32>,
    #[serde(default)]
    pub categories: Vec<String>,
    pub controls: TaskControls,
    pub effective: EffectiveControls,
    /// Controls that have no say: unreadable values, unknown ids.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Recupero's blocks of the to-do, past ones included while they
    /// count as time spent on it.
    #[serde(default)]
    pub blocks: Vec<TaskBlock>,
}

/// One of Recupero's blocks of a to-do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskBlock {
    /// `UID` of the block, to delete it with.
    pub uid: String,
    /// Key of the checklist item, for a block of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// `to` or `back` for a travel block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel: Option<String>,
    /// RFC 3339, UTC.
    pub start: String,
    pub end: String,
    /// Changed by hand in the calendar.
    pub fixed: bool,
}

/// How many blocks a reset deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlocksDeleted {
    pub deleted: u32,
}

/// The `X-RECUPERO-*` controls of a to-do, as set; absent: not set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskControls {
    /// `true`: not planned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<bool>,
    /// How long it takes; beats the task app's estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_minutes: Option<u32>,
    /// Id of the context to plan it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_part_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_part_minutes: Option<u32>,
    /// Id of a rhythm, or [`RHYTHM_NONE`] for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhythm: Option<String>,
    /// Travel time each way; `0`: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel_minutes: Option<u32>,
    /// The only day to plan it on, `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<String>,
    /// The time of day to plan it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowControl>,
}

/// Whether a to-do is split into several blocks. In JSON `false`, `true`
/// or `"always"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    /// `false`: one block.
    Never,
    /// `true`: several blocks where one does not fit.
    Allowed,
    /// `"always"`: blocks of the shortest part.
    Always,
}

const SPLIT_ALWAYS: &str = "always";

impl Serialize for SplitMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Never => serializer.serialize_bool(false),
            Self::Allowed => serializer.serialize_bool(true),
            Self::Always => serializer.serialize_str(SPLIT_ALWAYS),
        }
    }
}

impl<'de> Deserialize<'de> for SplitMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Mode;

        impl serde::de::Visitor<'_> for Mode {
            type Value = SplitMode;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "true, false or \"{SPLIT_ALWAYS}\"")
            }

            fn visit_bool<E: serde::de::Error>(self, allowed: bool) -> Result<SplitMode, E> {
                Ok(if allowed {
                    SplitMode::Allowed
                } else {
                    SplitMode::Never
                })
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<SplitMode, E> {
                if text == SPLIT_ALWAYS {
                    Ok(SplitMode::Always)
                } else {
                    Err(E::invalid_value(serde::de::Unexpected::Str(text), &self))
                }
            }
        }

        deserializer.deserialize_any(Mode)
    }
}

/// [`TaskControls::rhythm`] for no rhythm at all. Upper case, so it never
/// is the id of a rhythm.
pub const RHYTHM_NONE: &str = "NONE";

/// A time of day, `HH:MM` to `HH:MM`, the end after the start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowControl {
    pub start: String,
    pub end: String,
}

/// How a to-do is planned after its controls, category rule, context and
/// the defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveControls {
    pub excluded: bool,
    /// The whole estimate, before progress is taken off.
    pub estimate_minutes: u32,
    /// Where [`EffectiveControls::estimate_minutes`] comes from.
    pub estimate_source: EstimateOrigin,
    pub context: String,
    pub split: SplitMode,
    /// The shortest part, when it is or may be split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_part_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhythm: Option<String>,
    /// Travel time before and after each block; `0` without travel.
    pub travel_before_minutes: u32,
    pub travel_after_minutes: u32,
}

/// Where a to-do's estimate comes from, in the order they are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EstimateOrigin {
    /// `X-RECUPERO-ESTIMATE`, set in the task area.
    Recupero,
    /// `X-ESTIMATED-DURATION`, from the task app.
    EstimatedDuration,
    /// `DURATION`, from the task app.
    Duration,
    /// The rule of one of its categories.
    Category,
    /// `planning.default_duration_minutes`.
    Default,
}

/// Changes the controls of a to-do (`PUT /v1/tasks/<uid>/controls` with
/// `If-Match: <etag>`): a field with a value sets that control, `null`
/// removes it, an absent field leaves it as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlsChange {
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub exclude: Change<bool>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub estimate_minutes: Change<u32>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub context: Change<String>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub split: Change<SplitMode>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub min_part_minutes: Change<u32>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub max_part_minutes: Change<u32>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub rhythm: Change<String>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub travel_minutes: Change<u32>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub day: Change<String>,
    #[serde(default, skip_serializing_if = "Change::is_keep")]
    pub window: Change<WindowControl>,
}

/// One field of a [`ControlsChange`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Change<T> {
    /// The field is absent: the control stays as it is.
    #[default]
    Keep,
    /// `null`: the control is removed.
    Remove,
    Set(T),
}

impl<T> Change<T> {
    #[must_use]
    pub fn is_keep(&self) -> bool {
        matches!(self, Change::Keep)
    }

    /// The value set, if one is.
    #[must_use]
    pub fn value(&self) -> Option<&T> {
        match self {
            Change::Set(v) => Some(v),
            Change::Keep | Change::Remove => None,
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Change<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<T>::deserialize(deserializer).map(|v| v.map_or(Change::Remove, Change::Set))
    }
}

impl<T: Serialize> Serialize for Change<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Change::Keep | Change::Remove => serializer.serialize_none(),
            Change::Set(v) => v.serialize(serializer),
        }
    }
}

/// Changes of controls allowed per minute.
pub const CONTROL_CHANGES_PER_MINUTE: usize = 30;

/// The longest part, shortest part and travel time a control may set.
pub const MAX_CONTROL_MINUTES: u32 = 24 * 60;

/// The longest estimate a control may set: a week.
pub const MAX_ESTIMATE_MINUTES: u32 = 7 * 24 * 60;
