use std::collections::HashSet;
use std::fmt;

use jiff::civil::Time;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::instance::{Id, check_id};

/// How Recupero plans tasks into free time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Planning {
    /// Days ahead, starting today, into which tasks are planned.
    #[serde(default = "default_horizon_days")]
    #[schemars(range(min = 1, max = 90))]
    pub horizon_days: u16,
    /// Duration of a task that has no estimate.
    #[serde(default = "default_duration_minutes")]
    #[schemars(range(min = 1, max = 1440))]
    pub default_duration_minutes: u32,
    /// Free gaps shorter than this are not used.
    #[serde(default = "default_min_block_minutes")]
    #[schemars(range(min = 5, max = 480))]
    pub min_block_minutes: u32,
    /// Free time kept around busy times and planned blocks.
    #[serde(default = "default_buffer_minutes")]
    #[schemars(range(min = 0, max = 240))]
    pub buffer_minutes: u32,
    /// Minutes ahead in which no new block starts and existing blocks stay
    /// where they are, unless a new busy time covers them.
    #[serde(default = "default_freeze_minutes")]
    #[schemars(range(min = 0, max = 240))]
    pub freeze_minutes: u32,
    /// Whether a task that is still open when the day of its last block is
    /// over gets the time of that day again. Off: it counts as done with the
    /// time planned for it, until you delete or reset its past blocks.
    #[serde(default = "default_true")]
    pub rebook_unfinished: bool,
    /// Whether and how a task may be split into several blocks.
    #[serde(default)]
    pub split: SplitSettings,
    /// Areas of life with their own planning hours, for example work and
    /// private time. If empty, the worker uses one context from Monday to
    /// Friday, 09:00 to 17:00.
    #[serde(default)]
    pub contexts: Vec<Context>,
    /// Defaults for tasks by category.
    #[serde(default)]
    pub categories: Vec<CategoryRule>,
    /// Working rhythms (such as the Pomodoro technique) that contexts and
    /// category rules refer to by id. Without a reference a task has no
    /// rhythm.
    #[serde(default)]
    pub rhythms: Vec<Rhythm>,
    /// Travel time to and from events and tasks with a location, written
    /// to the target calendar as blocks of its own. Off unless enabled.
    #[serde(default)]
    pub travel: TravelSettings,
}

impl Default for Planning {
    fn default() -> Self {
        Self {
            horizon_days: default_horizon_days(),
            default_duration_minutes: default_duration_minutes(),
            min_block_minutes: default_min_block_minutes(),
            buffer_minutes: default_buffer_minutes(),
            freeze_minutes: default_freeze_minutes(),
            rebook_unfinished: true,
            split: SplitSettings::default(),
            contexts: Vec::new(),
            categories: Vec::new(),
            rhythms: Vec::new(),
            travel: TravelSettings::default(),
        }
    }
}

/// Travel time: blocks before and after events and tasks at a place,
/// always busy. A place is the text of `LOCATION` without links (`https://`,
/// `www.`, `mailto:`, `tel:`, `sip:`), so a location of nothing but links
/// (an online meeting) is none; or, if that leaves nothing, the coordinates
/// of `GEO`. Text that is two decimal numbers within range (`48.1372,
/// 11.5755`, or a `geo:` URI) counts as coordinates. A subtask without
/// `LOCATION` or `GEO` is where its parent is. Blocks at one place that lie
/// back to back share their travel: there before the first, back after the
/// last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TravelSettings {
    /// Whether travel time is planned and written at all.
    #[serde(default)]
    pub enabled: bool,
    /// Minutes to or from a place that no entry in `places` matches.
    #[serde(default = "default_travel_minutes")]
    #[schemars(range(min = 1, max = 480))]
    pub default_minutes: u32,
    /// Travel to an event or task, right before it.
    #[serde(default = "default_true")]
    pub outbound: bool,
    /// Travel back from an event or task, right after it.
    #[serde(default = "default_true", rename = "return")]
    pub return_trip: bool,
    /// Minutes to and from particular places. The first entry that matches
    /// the place of an event or task wins.
    #[serde(default)]
    pub places: Vec<TravelPlace>,
}

impl Default for TravelSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            default_minutes: default_travel_minutes(),
            outbound: true,
            return_trip: true,
            places: Vec::new(),
        }
    }
}

impl TravelSettings {
    fn validate(&self) -> Result<(), ConfigError> {
        check_range(
            self.default_minutes,
            1,
            480,
            "/planning/travel/default_minutes",
        )?;
        let mut seen = HashSet::new();
        for (i, place) in self.places.iter().enumerate() {
            let at = format!("/planning/travel/places/{i}");
            let location = place
                .location
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            if location.is_empty() {
                return Err(ConfigError::at(
                    format!("{at}/location"),
                    "must not be empty",
                ));
            }
            // A place is never a link: such an entry would match nothing.
            if location.split_whitespace().all(is_link) {
                return Err(ConfigError::at(
                    format!("{at}/location"),
                    "must be a place, not a link",
                ));
            }
            if !seen.insert(location) {
                return Err(ConfigError::at(
                    format!("{at}/location"),
                    format!("duplicate location \"{}\"", place.location.trim()),
                ));
            }
            check_range(place.minutes, 0, 480, format!("{at}/minutes"))?;
        }
        Ok(())
    }
}

/// Whether a (lower-case) word is a link, as the planner takes links out
/// of locations.
fn is_link(word: &str) -> bool {
    let word = word.trim_matches(|c: char| {
        matches!(
            c,
            '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';'
        )
    });
    word.contains("://")
        || word.starts_with("www.")
        || ["mailto:", "tel:", "sip:", "sips:"]
            .iter()
            .any(|scheme| word.starts_with(scheme))
}

fn default_travel_minutes() -> u32 {
    15
}

fn default_true() -> bool {
    true
}

/// Travel time to and from a particular place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TravelPlace {
    /// Text that is part of the place, matched case-insensitively with
    /// white space collapsed, for example `Musterstraße 1` or `Office`; or
    /// coordinates in decimal degrees (`48.1372, 11.5755`), which match
    /// places at coordinates within 100 m. Text never matches coordinates.
    pub location: String,
    /// Minutes to or from there. `0`: no travel time (a home office, say).
    #[schemars(range(min = 0, max = 480))]
    pub minutes: u32,
}

fn default_horizon_days() -> u16 {
    14
}

fn default_duration_minutes() -> u32 {
    30
}

fn default_min_block_minutes() -> u32 {
    15
}

fn default_buffer_minutes() -> u32 {
    10
}

fn default_freeze_minutes() -> u32 {
    30
}

/// Whether and how a task may be split into several blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitSettings {
    /// Whether tasks may be split at all.
    #[serde(default = "default_split_enabled")]
    pub enabled: bool,
    /// No part of a split task is shorter than this.
    #[serde(default = "default_min_part_minutes")]
    #[schemars(range(min = 5, max = 1440))]
    pub min_part_minutes: u32,
}

impl Default for SplitSettings {
    fn default() -> Self {
        Self {
            enabled: default_split_enabled(),
            min_part_minutes: default_min_part_minutes(),
        }
    }
}

fn default_split_enabled() -> bool {
    true
}

fn default_min_part_minutes() -> u32 {
    30
}

/// An area of life with its own planning hours, for example work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub id: Id,
    /// Tasks that match no context go here. At most one context is the
    /// default; if none is marked, the first one is.
    #[serde(default)]
    pub default: bool,
    /// When tasks of this context may be planned.
    pub hours: WeekHours,
    /// Ids of calendars whose events count toward this context's daily
    /// budget.
    #[serde(default)]
    pub calendars: Vec<Id>,
    /// Events with one of these categories count toward this context's
    /// daily budget too (case-insensitive).
    #[serde(default)]
    pub event_categories: Vec<String>,
    /// Ids of task sources whose tasks belong to this context.
    #[serde(default)]
    pub task_sources: Vec<Id>,
    /// Tasks with one of these categories belong to this context
    /// (case-insensitive). This wins over `task_sources`.
    #[serde(default)]
    pub task_categories: Vec<String>,
    /// Id of the rhythm in `rhythms` that tasks of this context are worked
    /// in. A category rule with a rhythm wins over this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhythm: Option<Id>,
}

/// Planning hours per weekday. On a missing day nothing is planned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WeekHours {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mon: Option<DayHours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tue: Option<DayHours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wed: Option<DayHours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thu: Option<DayHours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fri: Option<DayHours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sat: Option<DayHours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sun: Option<DayHours>,
}

const DAY_NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

impl WeekHours {
    /// The hours of a weekday, counted from Monday = 0 to Sunday = 6.
    #[must_use]
    pub fn day(&self, weekday_monday_zero: usize) -> Option<&DayHours> {
        match weekday_monday_zero {
            0 => self.mon.as_ref(),
            1 => self.tue.as_ref(),
            2 => self.wed.as_ref(),
            3 => self.thu.as_ref(),
            4 => self.fri.as_ref(),
            5 => self.sat.as_ref(),
            6 => self.sun.as_ref(),
            _ => None,
        }
    }
}

/// Planning hours of one day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DayHours {
    /// Times of day in which tasks may be planned, in order and without
    /// overlap.
    pub windows: Vec<TimeWindow>,
    /// Budget for the day in minutes: busy time of the context plus planned
    /// blocks. Unlimited if omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 1440))]
    pub max_minutes: Option<u32>,
}

/// A time span within one day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimeWindow {
    pub start: ClockTime,
    /// Must be later than `start`; `24:00` is the end of the day.
    pub end: ClockTime,
}

/// A time of day as `HH:MM`, from `00:00` to `24:00`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ClockTime(
    #[schemars(regex(pattern = r"^(([01][0-9]|2[0-3]):[0-5][0-9]|24:00)$"))] String,
);

impl ClockTime {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The time as a civil time; `24:00` becomes the last instant of the
    /// day. A value that failed validation yields midnight.
    #[must_use]
    pub fn to_civil(&self) -> Time {
        self.parse().unwrap_or(Time::MIN)
    }

    fn parse(&self) -> Option<Time> {
        if self.0 == "24:00" {
            return Some(Time::MAX);
        }
        let (hour, minute) = self.0.split_once(':')?;
        let number = |s: &str| -> Option<i8> {
            (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse().ok())
                .flatten()
        };
        Time::new(number(hour)?, number(minute)?, 0, 0).ok()
    }
}

impl fmt::Display for ClockTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Defaults for tasks with a category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CategoryRule {
    /// Category the rule applies to, matched case-insensitively against a
    /// task's categories.
    pub name: String,
    /// Duration of a task without its own estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 1440))]
    pub duration_minutes: Option<u32>,
    /// Priority of a task without its own (1 = highest, 9 = lowest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 9))]
    pub priority: Option<u8>,
    /// Whether such tasks may be split; overrides `split.enabled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<bool>,
    /// Id of the rhythm in `rhythms` that such tasks are worked in;
    /// overrides the rhythm of their context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhythm: Option<Id>,
}

/// A working rhythm: units of work with breaks in between, for example
/// 25 minutes of work, 5 minutes of break and a long break of 15 minutes
/// after four units (the Pomodoro technique). Every unit becomes a block of
/// its own; the breaks stay free.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rhythm {
    pub id: Id,
    /// Length of one unit of work.
    #[schemars(range(min = 5, max = 480))]
    pub work_minutes: u32,
    /// Free time between two units of the same task. It replaces
    /// `buffer_minutes` there.
    #[schemars(range(min = 0, max = 240))]
    pub break_minutes: u32,
    /// Free time after `long_break_after` units in a row. Give both or
    /// neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 480))]
    pub long_break_minutes: Option<u32>,
    /// After how many units in a row the long break comes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 100))]
    pub long_break_after: Option<u32>,
}

fn check_range<T: Copy + PartialOrd + fmt::Display>(
    value: T,
    min: T,
    max: T,
    at: impl Into<String>,
) -> Result<(), ConfigError> {
    if value >= min && value <= max {
        Ok(())
    } else {
        Err(ConfigError::at(
            at,
            format!("must be between {min} and {max}"),
        ))
    }
}

fn check_names(names: &[String], at: &str) -> Result<(), ConfigError> {
    for (i, name) in names.iter().enumerate() {
        if name.trim().is_empty() {
            return Err(ConfigError::at(format!("{at}/{i}"), "must not be empty"));
        }
    }
    Ok(())
}

fn check_references(
    ids: &[Id],
    known: &HashSet<&str>,
    what: &str,
    at: &str,
) -> Result<(), ConfigError> {
    for (i, id) in ids.iter().enumerate() {
        if !known.contains(id.as_str()) {
            return Err(ConfigError::at(
                format!("{at}/{i}"),
                format!("no {what} with id \"{id}\""),
            ));
        }
    }
    Ok(())
}

fn check_day(day: &DayHours, at: &str) -> Result<(), ConfigError> {
    let mut previous_end: Option<Time> = None;
    for (i, window) in day.windows.iter().enumerate() {
        let at = format!("{at}/windows/{i}");
        let mut times = [Time::MIN; 2];
        for (slot, (field, time)) in [("start", &window.start), ("end", &window.end)]
            .into_iter()
            .enumerate()
        {
            times[slot] = time.parse().ok_or_else(|| {
                ConfigError::at(
                    format!("{at}/{field}"),
                    "must be a time of day from 00:00 to 24:00 as HH:MM",
                )
            })?;
        }
        let [start, end] = times;
        if start >= end {
            return Err(ConfigError::at(
                format!("{at}/end"),
                "must be later than start",
            ));
        }
        if previous_end.is_some_and(|previous| start < previous) {
            return Err(ConfigError::at(
                format!("{at}/start"),
                "windows must be in order and must not overlap",
            ));
        }
        previous_end = Some(end);
    }
    if let Some(max) = day.max_minutes {
        check_range(max, 1, 1440, format!("{at}/max_minutes"))?;
    }
    Ok(())
}

impl Planning {
    /// Checks the planning settings against the ids of the instance's
    /// calendars and task sources.
    pub(crate) fn validate(
        &self,
        calendars: &HashSet<&str>,
        task_sources: &HashSet<&str>,
    ) -> Result<(), ConfigError> {
        check_range(self.horizon_days, 1, 90, "/planning/horizon_days")?;
        check_range(
            self.default_duration_minutes,
            1,
            1440,
            "/planning/default_duration_minutes",
        )?;
        check_range(
            self.min_block_minutes,
            5,
            480,
            "/planning/min_block_minutes",
        )?;
        check_range(self.buffer_minutes, 0, 240, "/planning/buffer_minutes")?;
        check_range(self.freeze_minutes, 0, 240, "/planning/freeze_minutes")?;
        check_range(
            self.split.min_part_minutes,
            5,
            1440,
            "/planning/split/min_part_minutes",
        )?;

        let rhythms = self.check_rhythms()?;
        let check_rhythm = |rhythm: Option<&Id>, at: String| match rhythm {
            Some(id) if !rhythms.contains(id.as_str()) => {
                Err(ConfigError::at(at, format!("no rhythm with id \"{id}\"")))
            }
            _ => Ok(()),
        };

        let mut ids = HashSet::new();
        let mut has_default = false;
        for (i, context) in self.contexts.iter().enumerate() {
            let at = format!("/planning/contexts/{i}");
            check_id(&context.id, &mut ids, &at)?;
            if context.default {
                if has_default {
                    return Err(ConfigError::at(
                        format!("{at}/default"),
                        "only one context can be the default",
                    ));
                }
                has_default = true;
            }
            for (day, name) in DAY_NAMES.iter().enumerate() {
                if let Some(hours) = context.hours.day(day) {
                    check_day(hours, &format!("{at}/hours/{name}"))?;
                }
            }
            check_references(
                &context.calendars,
                calendars,
                "calendar",
                &format!("{at}/calendars"),
            )?;
            check_names(&context.event_categories, &format!("{at}/event_categories"))?;
            check_references(
                &context.task_sources,
                task_sources,
                "task source",
                &format!("{at}/task_sources"),
            )?;
            check_names(&context.task_categories, &format!("{at}/task_categories"))?;
            check_rhythm(context.rhythm.as_ref(), format!("{at}/rhythm"))?;
        }

        let mut names = HashSet::new();
        for (i, rule) in self.categories.iter().enumerate() {
            let at = format!("/planning/categories/{i}");
            let name = rule.name.trim();
            if name.is_empty() {
                return Err(ConfigError::at(format!("{at}/name"), "must not be empty"));
            }
            if !names.insert(name.to_lowercase()) {
                return Err(ConfigError::at(
                    format!("{at}/name"),
                    format!("duplicate category \"{name}\""),
                ));
            }
            if let Some(duration) = rule.duration_minutes {
                check_range(duration, 1, 1440, format!("{at}/duration_minutes"))?;
            }
            if let Some(priority) = rule.priority {
                check_range(priority, 1, 9, format!("{at}/priority"))?;
            }
            check_rhythm(rule.rhythm.as_ref(), format!("{at}/rhythm"))?;
        }
        self.travel.validate()
    }

    /// Checks the rhythms and returns their ids.
    fn check_rhythms(&self) -> Result<HashSet<&str>, ConfigError> {
        let mut rhythms = HashSet::new();
        for (i, rhythm) in self.rhythms.iter().enumerate() {
            let at = format!("/planning/rhythms/{i}");
            check_id(&rhythm.id, &mut rhythms, &at)?;
            check_range(rhythm.work_minutes, 5, 480, format!("{at}/work_minutes"))?;
            check_range(rhythm.break_minutes, 0, 240, format!("{at}/break_minutes"))?;
            match (rhythm.long_break_minutes, rhythm.long_break_after) {
                (Some(minutes), Some(after)) => {
                    check_range(minutes, 0, 480, format!("{at}/long_break_minutes"))?;
                    check_range(after, 1, 100, format!("{at}/long_break_after"))?;
                }
                (None, None) => {}
                (Some(_), None) => {
                    return Err(ConfigError::at(
                        format!("{at}/long_break_after"),
                        "missing; give it together with long_break_minutes",
                    ));
                }
                (None, Some(_)) => {
                    return Err(ConfigError::at(
                        format!("{at}/long_break_minutes"),
                        "missing; give it together with long_break_after",
                    ));
                }
            }
        }
        Ok(rhythms)
    }
}
