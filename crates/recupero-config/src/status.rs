use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Version of the `status.json` format. 2 added `config.missing_secrets`.
pub const STATUS_SCHEMA_VERSION: u32 = 2;

/// File name of the worker's status report inside the status directory.
pub const STATUS_FILE_NAME: &str = "status.json";

/// The worker's report about itself, written to `status.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub schema_version: u32,
    /// When this report was written (RFC 3339, UTC).
    pub updated_at: String,
    pub worker: WorkerInfo,
    pub config: ConfigStatus,
    /// Result of reading the task sources. Missing until the first read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<SyncStatus>,
    /// Result of the last planning run. Missing until the first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerInfo {
    pub version: String,
    /// When the worker process started (RFC 3339, UTC).
    pub started_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigStatus {
    pub state: ConfigState,
    /// Hash of the configuration the worker is running with.
    pub active_hash: Option<String>,
    /// When the active configuration was loaded (RFC 3339, UTC).
    pub loaded_at: Option<String>,
    /// Why the current `instance.json` is not in use, if it is not.
    pub last_error: Option<ConfigErrorInfo>,
    /// Secret files the active configuration refers to that are not in
    /// the secrets directory, by name. Never their content.
    #[serde(default)]
    pub missing_secrets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfigState {
    /// The current `instance.json` is valid and in use.
    Ok,
    /// The current `instance.json` was rejected; the last valid
    /// configuration stays in use.
    Invalid,
    /// The worker has not seen a valid configuration yet and is idle.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigErrorInfo {
    /// When the error was detected (RFC 3339, UTC).
    pub at: String,
    /// Hash of the rejected file, if it could be read.
    pub hash: Option<String>,
    pub message: String,
    /// JSON Pointer to the offending value, if known.
    pub path: Option<String>,
}

/// Result of the last read of all task sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncStatus {
    /// When the last read finished (RFC 3339, UTC).
    pub last_sync_at: String,
    /// When the last read without any error finished (RFC 3339, UTC).
    pub last_success_at: Option<String>,
    /// To-dos known from all sources, completed ones included.
    pub task_count: u32,
    /// Of those, the ones that still need doing.
    pub open_task_count: u32,
    /// What went wrong in the last read, if anything. Details are in
    /// `sources`.
    pub error: Option<String>,
    pub sources: Vec<TaskSourceStatus>,
}

/// Result of the last read of one task source. If the read failed, the
/// counts are those of the last successful read; a changed source or
/// account starts again from zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSourceStatus {
    /// Id of the task source in `instance.json`.
    pub id: String,
    /// Number of task lists read for this source. Their paths are left
    /// out, as discovered paths come from the server and may contain the
    /// user name.
    pub list_count: u32,
    pub task_count: u32,
    pub open_task_count: u32,
    /// Calendar objects that could not be read as to-dos.
    pub skipped_count: u32,
    /// When this source was last read without error (RFC 3339, UTC).
    pub last_success_at: Option<String>,
    pub error: Option<String>,
}

/// Result of the last planning run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanStatus {
    /// When the plan was made (RFC 3339, UTC).
    pub planned_at: String,
    /// End of the planning horizon (RFC 3339, UTC).
    pub horizon_end: String,
    /// Tasks that are fully planned.
    pub scheduled_task_count: u32,
    /// Tasks planned after their due date or not plannable before it.
    pub conflict_count: u32,
    /// Tasks not (fully) planned that have no due date within the horizon.
    pub deferred_task_count: u32,
    /// Open tasks whose due date has passed.
    pub overdue_task_count: u32,
    /// The next planned block, if any.
    pub next_block: Option<NextBlock>,
    /// Why the known busy times are incomplete, if they are. Details are in
    /// `calendars`.
    pub error: Option<String>,
    pub calendars: Vec<CalendarStatus>,
    /// Tasks with a conflict, by UID, and why.
    #[serde(default)]
    pub conflicts: Vec<Conflict>,
    /// Writing to the target calendar; `None` without a target calendar.
    #[serde(default)]
    pub writes: Option<WriteStatus>,
}

/// A task the plan cannot serve as it should. Only the task's UID is
/// reported, not its title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Conflict {
    /// UID of the task.
    pub uid: String,
    pub reason: ConflictReason,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConflictReason {
    /// Planned, but it ends after its due date.
    Late,
    /// Not (fully) planned although its due date is within the horizon or
    /// passed.
    NoTime,
    /// A block of it that was moved by hand overlaps a busy time.
    PinnedOverlap,
    /// A block of it was changed on the server while Recupero wrote it
    /// (HTTP 412); it is read again and replanned.
    WriteConflict,
    /// A block of it that stays where it is (running, changed by hand or
    /// about to start) lies in the travel time to or from an event or
    /// another task. The travel time is written in full anyway.
    TravelOverlap,
}

/// What the last planning run wrote to the target calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteStatus {
    /// Id of the target calendar in `instance.json`.
    pub calendar: String,
    /// Whether nothing was written (`writing.dry_run`); the counts are
    /// then what would have been written.
    pub dry_run: bool,
    /// Blocks created, moved or changed, and deleted in the last run.
    pub created: u32,
    pub updated: u32,
    pub deleted: u32,
    /// Writes refused because the block had changed on the server.
    pub conflicts: u32,
    /// Blocks Recupero manages in the calendar, past ones included.
    pub block_count: u32,
    /// Of those, blocks changed by hand, which Recupero leaves alone.
    pub fixed_count: u32,
    /// When something was last written (RFC 3339, UTC).
    pub last_write_at: Option<String>,
    pub error: Option<String>,
}

/// A planned block. Only the task's UID is reported, not its title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NextBlock {
    /// UID of the task.
    pub uid: String,
    /// Start of the block (RFC 3339, UTC).
    pub start: String,
    /// End of the block (RFC 3339, UTC).
    pub end: String,
}

/// Result of the last read of one calendar. If the read failed, the count
/// is that of the last successful read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalendarStatus {
    /// Id of the calendar in `instance.json`.
    pub id: String,
    /// Events read within the planning horizon.
    pub event_count: u32,
    /// When this calendar was last read without error (RFC 3339, UTC).
    pub last_success_at: Option<String>,
    pub error: Option<String>,
}
