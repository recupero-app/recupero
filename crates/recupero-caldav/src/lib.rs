//! Minimal `CalDAV` client for the Recupero worker: finds a user's task
//! lists, reads their to-dos (`VTODO`) and the events (`VEVENT`) of
//! calendars as busy times. It only reads.
//!
//! HTTP goes through `ureq` with `rustls` and the `ring` crypto provider; no
//! OpenSSL, no async runtime.

mod client;
mod event;
mod ical;
mod task;
mod xml;

pub use client::{CalendarObject, Client, Collection, Error, Events, Tasks, agent};
pub use event::{Event, EventStatus};
pub use ical::{ParseError, parse_duration, parse_events, parse_task};
pub use task::{DateValue, Estimate, EstimateSource, Task, TaskStatus};
pub use ureq::Agent;
