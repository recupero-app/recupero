//! Configuration and status types shared by the Recupero worker and UI.
//!
//! The JSON Schemas generated from these types are the contract between the
//! two: the UI writes `instance.json`, the worker reads it and reports its
//! state in `status.json`.

pub mod api;
pub mod api_key;
mod diff;
mod error;
mod fs;
mod instance;
mod notifications;
mod planning;
mod schema;
mod secret;
mod status;
mod version;
pub mod widget;

pub use diff::{Changes, ConfigDiff, diff};
pub use error::ConfigError;
pub use fs::{content_hash, write_atomic, write_atomic_mode};
pub use instance::{
    Account, BusyMode, Calendar, CalendarRole, INSTANCE_FILE_NAME, Id, Instance, MAX_DEBOUNCE,
    MAX_SYNC_INTERVAL, MIN_SYNC_INTERVAL, SCHEMA_VERSION, SyncSettings, TaskSource,
    WritingSettings, parse,
};
pub use notifications::{MAX_BLOCK_SOON_MINUTES, Notifications, Ntfy, NtfyEvents, NtfyPriority};
pub use planning::{
    CategoryRule, ClockTime, Context, DayHours, Planning, Rhythm, SplitSettings, TimeWindow,
    TravelPlace, TravelSettings, WeekHours,
};
pub use schema::{instance_schema, status_schema};
pub use secret::SecretRef;
pub use status::{
    CalendarStatus, ConfigErrorInfo, ConfigState, ConfigStatus, Conflict, ConflictReason,
    NextBlock, PlanStatus, STATUS_FILE_NAME, STATUS_SCHEMA_VERSION, Status, SyncStatus,
    TaskSourceStatus, WorkerInfo, WriteStatus,
};
pub use version::{MAX_VERSION_LEN, VERSION, shown_version};
