use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Version of the `status.json` format.
pub const STATUS_SCHEMA_VERSION: u32 = 1;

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
