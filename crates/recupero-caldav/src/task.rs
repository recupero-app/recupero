use jiff::{SignedDuration, Timestamp, civil};

/// A to-do read from a task list (an iCalendar `VTODO`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// `UID`: stable identity of the task across changes.
    pub uid: String,
    /// Path of the calendar object on the server.
    pub href: String,
    /// `ETag` of the calendar object, if the server sent one.
    pub etag: Option<String>,
    /// `SUMMARY`.
    pub summary: Option<String>,
    /// `DUE`: by when the task must be done.
    pub due: Option<DateValue>,
    /// `DTSTART`: when work on the task can start.
    pub start: Option<DateValue>,
    /// `PRIORITY` from 1 (highest) to 9 (lowest). `0`, which means
    /// "undefined", and invalid values become `None`.
    pub priority: Option<u8>,
    /// `STATUS`. A missing status counts as [`TaskStatus::NeedsAction`].
    pub status: TaskStatus,
    /// `COMPLETED`: when the task was done.
    pub completed: Option<Timestamp>,
    /// `PERCENT-COMPLETE`.
    pub percent_complete: Option<u8>,
    /// How long the task takes, see [`Estimate`].
    pub estimate: Option<Estimate>,
    /// `CATEGORIES`: from all such properties, trimmed, without empty ones
    /// and without repeats that differ only in case (the first spelling
    /// wins), in order.
    pub categories: Vec<String>,
}

impl Task {
    /// Whether the task still needs doing: not completed and not cancelled.
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.status, TaskStatus::NeedsAction | TaskStatus::InProcess)
            && self.completed.is_none()
    }
}

/// A date or date-time value as iCalendar knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateValue {
    /// A whole day (`VALUE=DATE`), in whatever time zone the user is in.
    Date(civil::Date),
    /// A local time without a time zone ("floating"). It means the same
    /// wall-clock time in whatever time zone the user is in.
    Floating(civil::DateTime),
    /// A fixed point in time: a UTC value or one with a known `TZID`.
    Instant(Timestamp),
}

/// `STATUS` of a to-do (RFC 5545, 3.8.1.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskStatus {
    #[default]
    NeedsAction,
    InProcess,
    Completed,
    Cancelled,
}

/// How long a task takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Estimate {
    pub duration: SignedDuration,
    pub source: EstimateSource,
}

/// Where an [`Estimate`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateSource {
    /// `X-ESTIMATED-DURATION`: an explicit effort estimate. Preferred,
    /// because it means exactly that.
    EstimatedDuration,
    /// `DURATION`: RFC 5545 defines it as the span from `DTSTART` to the
    /// end of the task. Used when there is no explicit estimate.
    Duration,
}
