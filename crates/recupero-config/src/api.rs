//! The documents of the worker's internal HTTP API (`RECUPERO_API_ADDR`).
//!
//! The API has no authentication of its own: it is meant for the
//! configuration UI next to the worker, on a network nobody else reaches,
//! and is never published. Everything here stays in memory; task titles in
//! particular are never written to disk.
//!
//! | Method and path              | Request              | Answer            |
//! | :--------------------------- | :------------------- | :---------------- |
//! | `GET /v1/status`             |                      | [`Status`]        |
//! | `GET /v1/plan`               |                      | [`PlanView`]      |
//! | `POST /v1/caldav-test`       | [`CaldavTest`]       | [`CaldavResult`]  |
//! | `POST /v1/preview`           | [`PreviewRequest`]   | [`PlanView`]      |
//! | `DELETE /v1/preview/<id>`    |                      | `204`             |
//!
//! Errors are answered with a 4xx or 5xx status and an [`ApiError`].
//!
//! [`Status`]: crate::Status

use serde::{Deserialize, Serialize};

use crate::{Account, Conflict, WriteStatus};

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

/// Asks the worker to connect to a `CalDAV` account with the password
/// from its secrets directory and to list what it finds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaldavTest {
    pub account: Account,
}

/// The outcome of a [`CaldavTest`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaldavResult {
    pub ok: bool,
    /// What went wrong, if something did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The calendar home, if it was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// The calendars found in it.
    #[serde(default)]
    pub collections: Vec<CollectionInfo>,
}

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
/// but writes nothing to the target calendar and nothing to disk.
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
    /// The temporary calendar of a preview, if one was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_calendar: Option<PreviewCalendar>,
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
