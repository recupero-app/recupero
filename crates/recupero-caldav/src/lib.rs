//! Minimal `CalDAV` client for the Recupero worker: finds a user's task
//! lists and reads their to-dos (`VTODO`). It only reads.
//!
//! HTTP goes through `ureq` with `rustls` and the `ring` crypto provider; no
//! OpenSSL, no async runtime.

mod client;
mod ical;
mod task;
mod xml;

pub use client::{CalendarObject, Client, Collection, Error, Tasks, agent};
pub use ical::{ParseError, parse_duration, parse_task};
pub use task::{DateValue, Estimate, EstimateSource, Task, TaskStatus};
pub use ureq::Agent;
