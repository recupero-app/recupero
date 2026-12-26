//! Minimal `CalDAV` client for the Recupero worker: finds a user's task
//! lists, reads their to-dos (`VTODO`) and the events (`VEVENT`) of
//! calendars as busy times, follows changes (`sync-collection` or `ETag`s)
//! and writes the time blocks it plans as events, always conditionally.
//!
//! HTTP goes through `ureq` with `rustls` and the `ring` crypto provider; no
//! OpenSSL, no async runtime.

mod client;
mod color;
mod controls;
mod event;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzz;
mod ical;
mod recur;
mod task;
#[cfg(any(test, feature = "test-server"))]
pub mod test_server;
mod write;
mod xml;

pub use client::{
    CalendarObject, Client, Collection, Condition, Content, Delta, Error, Events, Fallback, Tasks,
    agent,
};
pub use color::css_color;
pub use controls::{
    CONTEXT, CONTROL_NAMES, Controls, DAY, DailyWindow, ESTIMATE, EXCLUDE, MAX_PART, MIN_PART,
    RHYTHM, RhythmChoice, SPLIT, SplitChoice, TRAVEL_TIME, WINDOW, boolean_value, day_value,
    duration_value, patch_vtodo, rhythm_value, split_value, window_value,
};
pub use event::{Event, EventStatus};
pub use ical::{ParseError, parse_duration, parse_events, parse_task};
pub use recur::parse_events_in;
pub use task::{ChecklistItem, DateValue, Estimate, EstimateSource, Task, TaskStatus};
pub use ureq::Agent;
pub use write::{BLOCK_CATEGORY, BlockEvent, HashFields, block_ics, hash_input, normalize, utc};
