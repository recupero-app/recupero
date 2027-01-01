//! The configuration and the events as the input of the planner.

use jiff::Timestamp;
use jiff::civil::time;
use jiff::tz::TimeZone;
use recupero_caldav::{Event, EventStatus};
use recupero_config::{BusyMode, DayHours, Instance, Planning};
use recupero_planner::{self as planner};

use crate::units::{matches, minutes};

/// Whether `now` lies in the working hours of any context.
pub fn in_working_hours(settings: &planner::Settings, now: Timestamp) -> bool {
    let local = settings.time_zone.to_datetime(now);
    let day = usize::try_from(local.date().weekday().to_monday_zero_offset()).unwrap_or(0);
    settings.contexts.iter().any(|c| {
        c.week[day]
            .windows
            .iter()
            .any(|w| w.start <= local.time() && local.time() < w.end)
    })
}

/// The planner's settings from the configuration.
pub fn settings(instance: &Instance) -> planner::Settings {
    let planning = &instance.planning;
    planner::Settings {
        // Validation guarantees a known time zone.
        time_zone: TimeZone::get(&instance.timezone).unwrap_or(TimeZone::UTC),
        horizon_days: planning.horizon_days,
        min_block: minutes(planning.min_block_minutes),
        buffer: minutes(planning.buffer_minutes),
        contexts: contexts(planning),
    }
}

/// Without configured contexts, one: Monday to Friday, 09:00 to 17:00.
fn contexts(planning: &Planning) -> Vec<planner::Context> {
    if planning.contexts.is_empty() {
        let day = planner::Day {
            windows: vec![planner::Window {
                start: time(9, 0, 0, 0),
                end: time(17, 0, 0, 0),
            }],
            budget: None,
        };
        let mut week: [planner::Day; 7] = Default::default();
        for d in &mut week[..5] {
            *d = day.clone();
        }
        return vec![planner::Context {
            id: "default".to_owned(),
            week,
        }];
    }
    planning
        .contexts
        .iter()
        .map(|c| planner::Context {
            id: c.id.as_str().to_owned(),
            week: std::array::from_fn(|i| c.hours.day(i).map_or_default(day)),
        })
        .collect()
}

fn day(hours: &DayHours) -> planner::Day {
    planner::Day {
        windows: hours
            .windows
            .iter()
            .map(|w| planner::Window {
                start: w.start.to_civil(),
                end: w.end.to_civil(),
            })
            .collect(),
        budget: hours.max_minutes.map(minutes),
    }
}

/// The events that block time, with the contexts whose budget they count
/// toward.
#[cfg(test)]
pub fn busy(instance: &Instance, tz: &TimeZone, events: &[(&str, &Event)]) -> Vec<planner::Busy> {
    blocking(instance, tz, events)
        .into_iter()
        .map(|(_, busy)| busy)
        .collect()
}

/// The busy times of `events`, each with the event it is.
pub fn blocking<'e>(
    instance: &Instance,
    tz: &TimeZone,
    events: &[(&str, &'e Event)],
) -> Vec<(&'e Event, planner::Busy)> {
    let planning = &instance.planning;
    events
        .iter()
        .filter_map(|&(calendar, event)| {
            let config = instance
                .calendars
                .iter()
                .find(|c| c.id.as_str() == calendar);
            let blocks = match config.map_or(BusyMode::Auto, |c| c.busy) {
                BusyMode::Never => false,
                BusyMode::Always => true,
                BusyMode::Auto => !event.transparent,
            };
            // Cancelled events never block, nor do the blocks in this
            // instance's target collection, under whatever calendar id:
            // its ledger keeps them. Blocks another instance wrote into its
            // own target count like any event.
            let own_block = event.recupero_task.is_some()
                && config.is_some_and(|c| instance.is_target_collection(c));
            if !blocks || event.status == EventStatus::Cancelled || own_block {
                return None;
            }
            let (start, end) = event.span(tz)?;
            let budget_of = planning
                .contexts
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    c.calendars.iter().any(|id| id.as_str() == calendar)
                        || matches(&event.categories, &c.event_categories)
                })
                .map(|(i, _)| i)
                .collect();
            Some((
                event,
                planner::Busy {
                    start,
                    end,
                    budget_of,
                    travel: false,
                },
            ))
        })
        .collect()
}
