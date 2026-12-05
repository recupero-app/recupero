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
