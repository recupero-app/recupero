//! From to-dos to what the planner plans: units of work.
//!
//! A unit is a to-do, or one open item of the Markdown checklist in its
//! description. Subtasks (to-dos with `RELATED-TO` a parent) are to-dos of
//! their own; their parent only gets the time its own estimate leaves after
//! theirs.

use std::collections::{BTreeMap, BTreeSet};

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_caldav::{
    ChecklistItem, DateValue, EstimateSource, RhythmChoice, SplitChoice, Task, TaskStatus,
};
use recupero_config::{CategoryRule, Instance, Planning, Rhythm};
use recupero_planner::{self as planner, Leg, Split, Travel};

use crate::blocks::short_hash;
use crate::text::{UNTITLED, item_title};

/// What a block is for: a to-do, or one item of its checklist, or the
/// travel to or from one of those or an event.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitKey {
    /// `UID` of the to-do; for travel to or from an event, the event's.
    pub task: String,
    /// Key of the checklist item (see [`item_keys`]), if the unit is one.
    pub item: Option<String>,
    /// For a travel block, which way it goes.
    pub travel: Option<Leg>,
}

impl UnitKey {
    #[must_use]
    pub fn task(task: &str) -> Self {
        Self {
            task: task.to_owned(),
            item: None,
            travel: None,
        }
    }

    #[must_use]
    pub fn item(task: &str, item: &str) -> Self {
        Self {
            task: task.to_owned(),
            item: Some(item.to_owned()),
            travel: None,
        }
    }

    /// The key of the travel `leg` to or from what this key stands for.
    #[must_use]
    pub fn trip(&self, leg: Leg) -> Self {
        Self {
            travel: Some(leg),
            ..self.clone()
        }
    }
}

/// How a [`Leg`] is written: `X-RECUPERO-TRAVEL` and in `blocks.json`.
#[must_use]
pub fn leg_name(leg: Leg) -> &'static str {
    match leg {
        Leg::To => "to",
        Leg::Back => "back",
    }
}

/// The [`Leg`] of a written name.
#[must_use]
pub fn leg_of(name: &str) -> Option<Leg> {
    match name {
        "to" => Some(Leg::To),
        "back" => Some(Leg::Back),
        _ => None,
    }
}

/// One unit as it is planned and written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub key: UnitKey,
    /// Title of its blocks.
    pub title: String,
    /// Description of its blocks: the to-do's.
    pub description: Option<String>,
    /// Color of its blocks: the to-do's, else its list's.
    pub color: Option<String>,
    /// Where the to-do is, as people read it ([`Located::label`]), if it is
    /// a place to travel to and travel time is on; then
    /// [`planner::Task::travel`] is set.
    pub location: Option<String>,
    /// Its [normalised](planner::place) place, when [`Unit::location`] is
    /// set; [`planner::Travel::place`] numbers it.
    pub place: Option<String>,
    /// The unit as the planner sees it. Its `uid` is the to-do's `UID`, or
    /// for a checklist item that and the item's position, so that the items
    /// of a to-do are planned in order.
    pub task: planner::Task,
}

/// Keys of checklist items, in order: the first 16 hex digits of the hash
/// of the item's text, so that an item keeps its blocks when items before
/// it are added, removed or ticked off. A text that occurs again gets
/// `-2`, `-3` and so on.
#[must_use]
pub fn item_keys(items: &[ChecklistItem]) -> Vec<String> {
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    items
        .iter()
        .map(|item| {
            let hash = short_hash(&item.text);
            let n = seen.entry(hash.clone()).or_insert(0);
            *n += 1;
            if *n == 1 { hash } else { format!("{hash}-{n}") }
        })
        .collect()
}

/// Whether the work a block stands for is done: its to-do is completed or
/// cancelled, or its checklist item is ticked off. A to-do that is gone (or
/// an item that was removed) is not done: nobody said so.
#[must_use]
pub fn is_done(tasks: &BTreeMap<&str, &Task>, key: &UnitKey) -> bool {
    let Some(task) = tasks.get(key.task.as_str()) else {
        return false;
    };
    if !task.is_open() {
        return true;
    }
    let Some(item) = &key.item else {
        return false;
    };
    let items = task.checklist();
    item_keys(&items)
        .iter()
        .zip(&items)
        .any(|(k, i)| k == item && i.done)
}

/// The time of a unit's blocks that have ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spent {
    pub total: SignedDuration,
    /// With `planning.rebook_unfinished`: the part of `total` on each day
    /// before today, oldest first. Empty without it.
    pub earlier_days: Vec<SignedDuration>,
}

impl From<SignedDuration> for Spent {
    fn from(total: SignedDuration) -> Self {
        Self {
            total,
            earlier_days: Vec::new(),
        }
    }
}

impl Spent {
    /// How much of `total` counts toward `estimate`. If the whole estimate
    /// was used up at the end of a day and the to-do is still open, the time
    /// of that day is needed again.
    fn counted(&self, estimate: SignedDuration) -> SignedDuration {
        let mut left = estimate;
        let mut today = self.total;
        for &day in &self.earlier_days {
            today -= day;
            left -= day;
            if !left.is_positive() {
                left = day.min(estimate);
            }
        }
        estimate - (left - today)
    }
}

/// The units of the open to-dos, every default applied. `spent` holds the
/// time of each unit's blocks that have ended, `extra` the time its blocks
/// were lengthened by hand, which adds to its estimate.
#[must_use]
pub fn units(
    instance: &Instance,
    tz: &TimeZone,
    tasks: &[(&str, &Task)],
    spent: &BTreeMap<UnitKey, Spent>,
    extra: &BTreeMap<UnitKey, SignedDuration>,
) -> Vec<Unit> {
    let planning = &instance.planning;
    let min_block = minutes(planning.min_block_minutes);
    let mut children: BTreeMap<&str, Vec<&Task>> = BTreeMap::new();
    for &(_, task) in tasks {
        if let Some(parent) = task.parent.as_deref()
            && parent != task.uid
            && task.status != TaskStatus::Cancelled
        {
            children.entry(parent).or_default().push(task);
        }
    }
    let by_uid: BTreeMap<&str, &Task> = tasks.iter().map(|&(_, t)| (t.uid.as_str(), t)).collect();
    let counted = |key: &UnitKey, estimate: SignedDuration| {
        spent
            .get(key)
            .map_or(SignedDuration::ZERO, |s| s.counted(estimate))
    };
    let get = |map: &BTreeMap<UnitKey, SignedDuration>, key: &UnitKey| {
        map.get(key).copied().unwrap_or_default()
    };

    let mut out = Vec::new();
    for &(source, task) in tasks
        .iter()
        .filter(|(_, t)| t.is_open() && !t.controls.excluded())
    {
        let rule = rule_for(planning, task);
        let own = task.own_estimate().map(|e| e.duration);
        let estimate = match children.get(task.uid.as_str()) {
            // A parent gets what its own estimate leaves after its
            // subtasks; without an estimate of its own, nothing.
            Some(_) => {
                let Some(own) = own else { continue };
                own - subtasks_estimate(planning, task, &children)
            }
            None => own.unwrap_or_else(|| default_estimate(planning, rule)),
        };
        if !estimate.is_positive() {
            continue;
        }
        let at = whereabouts(task, &by_uid);
        let base = planner_task(instance, tz, source, task, rule, at.as_ref());
        let (location, place) = match at {
            Some(at) if !base.travel.is_none() => (Some(at.label), Some(at.place)),
            _ => (None, None),
        };
        let title = title(task);
        let items = task.checklist();
        let count = i32::try_from(items.len()).unwrap_or(i32::MAX);
        // Each item gets an equal share, unless that is too short to be a
        // block: then the to-do is planned as a whole.
        let share = (count > 0)
            .then(|| whole_minutes(estimate / count))
            .filter(|share| *share >= min_block);
        let Some(share) = share else {
            let key = UnitKey::task(&task.uid);
            let estimate = estimate + get(extra, &key);
            out.push(Unit {
                task: planner::Task {
                    duration: remaining(estimate, task.percent_complete, counted(&key, estimate)),
                    ..base
                },
                title,
                description: task.description.clone(),
                color: task.block_color().map(str::to_owned),
                location: location.clone(),
                place: place.clone(),
                key,
            });
            continue;
        };
        let keys = item_keys(&items);
        for (position, (item, item_key)) in items.iter().zip(&keys).enumerate() {
            if item.done {
                continue;
            }
            let key = UnitKey::item(&task.uid, item_key);
            let share = share + get(extra, &key);
            out.push(Unit {
                task: planner::Task {
                    uid: format!("{}\n{position:04}", task.uid),
                    duration: remaining(share, None, counted(&key, share)),
                    // One block per item, which may be shorter than
                    // `split.min_part_minutes`: the items are the parts,
                    // even if the to-do is always split.
                    split: Split::No,
                    ..base.clone()
                },
                title: item_title(&title, &item.text),
                description: task.description.clone(),
                color: task.block_color().map(str::to_owned),
                location: location.clone(),
                place: place.clone(),
                key,
            });
        }
    }
    number_places(&mut out);
    out
}

/// The planner's view of a to-do, without its duration.
fn planner_task(
    instance: &Instance,
    tz: &TimeZone,
    source: &str,
    task: &Task,
    rule: Option<&CategoryRule>,
    at: Option<&Located>,
) -> planner::Task {
    let planning = &instance.planning;
    let settled = settle(planning, source, task, rule, at);
    let controls = &task.controls;
    // X-RECUPERO-DAY: only on that day, from its start (or DTSTART, if
    // later) to the next midnight.
    let earliest_start = match (task.start.map(|d| start(d, tz)), controls.day) {
        (Some(from), Some(day)) => Some(from.max(midnight(tz, day))),
        (from, day) => from.or_else(|| day.map(|d| midnight(tz, d))),
    };
    planner::Task {
        uid: task.uid.clone(),
        context: settled.context,
        duration: SignedDuration::ZERO,
        due: task.due.map(|d| due(d, tz)),
        earliest_start,
        priority: task.priority.or_else(|| rule.and_then(|r| r.priority)),
        split: settled.split,
        rhythm: settled.rhythm.map(|r| planner::Rhythm {
            work: minutes(r.work_minutes),
            short_break: minutes(r.break_minutes),
            long_break: minutes(r.long_break_minutes.unwrap_or(0)),
            long_break_after: r.long_break_after.unwrap_or(0),
        }),
        travel: settled.travel,
        max_part: controls.max_part,
        latest_end: controls
            .day
            .map(|d| midnight(tz, d.tomorrow().unwrap_or(d))),
        window: controls.window.map(|w| planner::Window {
            start: w.start,
            end: w.end,
        }),
    }
}

/// How a to-do is planned, after its controls, its category rule, its
/// context and the defaults have had their say, in that order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled<'a> {
    /// Index into the contexts.
    pub context: usize,
    pub split: Split,
    pub rhythm: Option<&'a Rhythm>,
    pub travel: Travel,
}

/// How a to-do is planned, see [`Settled`]. A control that names a context
/// or rhythm that is not configured has no say.
fn settle<'a>(
    planning: &'a Planning,
    source: &str,
    task: &Task,
    rule: Option<&'a CategoryRule>,
    at: Option<&Located>,
) -> Settled<'a> {
    let controls = &task.controls;
    let choice = controls.split.unwrap_or_else(|| {
        if rule.and_then(|r| r.split).unwrap_or(planning.split.enabled) {
            SplitChoice::Allowed
        } else {
            SplitChoice::Never
        }
    });
    let shortest = controls
        .min_part
        .unwrap_or_else(|| minutes(planning.split.min_part_minutes));
    let split = match choice {
        SplitChoice::Never => Split::No,
        SplitChoice::Allowed => Split::Yes { min_part: shortest },
        SplitChoice::Always => Split::Always { part: shortest },
    };
    let context = controls
        .context
        .as_deref()
        .and_then(|id| planning.contexts.iter().position(|c| c.id.as_str() == id))
        .or_else(|| {
            planning
                .contexts
                .iter()
                .position(|c| matches(&task.categories, &c.task_categories))
        })
        .or_else(|| {
            planning
                .contexts
                .iter()
                .position(|c| c.task_sources.iter().any(|s| s.as_str() == source))
        })
        .unwrap_or_else(|| default_context(planning));
    let find = |id: &str| planning.rhythms.iter().find(|r| r.id.as_str() == id);
    let rhythm = match &controls.rhythm {
        Some(RhythmChoice::Off) => None,
        Some(RhythmChoice::Id(id)) if find(id).is_some() => find(id),
        _ => rule
            .and_then(|r| r.rhythm.as_ref())
            .or_else(|| {
                planning
                    .contexts
                    .get(context)
                    .and_then(|c| c.rhythm.as_ref())
            })
            .and_then(|id| find(id.as_str())),
    };
    let travel = match (controls.travel_time, at) {
        (Some(each_way), Some(at)) if planning.travel.enabled => planner::errand(
            &at.place,
            &planner::FixedTimes::new(each_way, &[]),
            legs(planning),
        ),
        _ => errand_travel(planning, at),
    };
    // An errand: one block per trip, without a rhythm.
    if travel.is_none() {
        Settled {
            context,
            split,
            rhythm,
            travel,
        }
    } else {
        Settled {
            context,
            split: Split::No,
            rhythm: None,
            travel,
        }
    }
}

/// How each open to-do is planned, by `UID`, see [`Settled`]; for the API.
#[must_use]
pub fn settled<'a>(
    planning: &'a Planning,
    tasks: &[(&str, &'a Task)],
) -> BTreeMap<String, Settled<'a>> {
    let by_uid: BTreeMap<&str, &Task> = tasks.iter().map(|&(_, t)| (t.uid.as_str(), t)).collect();
    tasks
        .iter()
        .filter(|(_, t)| t.is_open())
        .map(|&(source, task)| {
            let at = whereabouts(task, &by_uid);
            (
                task.uid.clone(),
                settle(
                    planning,
                    source,
                    task,
                    rule_for(planning, task),
                    at.as_ref(),
                ),
            )
        })
        .collect()
}

/// What is wrong with a to-do's controls: values that cannot be read, and
/// a context or rhythm that is not configured.
#[must_use]
pub fn control_warnings(planning: &Planning, task: &Task) -> Vec<String> {
    let controls = &task.controls;
    let mut out: Vec<String> = controls
        .invalid
        .iter()
        .map(|name| format!("{name}: invalid value"))
        .collect();
    if let Some(id) = &controls.context
        && !planning.contexts.iter().any(|c| c.id.as_str() == id)
    {
        out.push(format!("{}: no such context", recupero_caldav::CONTEXT));
    }
    if let Some(RhythmChoice::Id(id)) = &controls.rhythm
        && !planning.rhythms.iter().any(|r| r.id.as_str() == id)
    {
        out.push(format!("{}: no such rhythm", recupero_caldav::RHYTHM));
    }
    out
}

/// Where an event or to-do is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// The [normalised](planner::place) place.
    pub place: String,
    /// The place as people read it: the location without links, or the
    /// coordinates.
    pub label: String,
}

/// Where an event or to-do is: its `LOCATION`, if that is a place (not
/// only links), else its `GEO`, if those are plausible coordinates.
#[must_use]
pub fn located(location: Option<&str>, geo: Option<&str>) -> Option<Located> {
    location
        .and_then(|l| {
            Some(Located {
                place: planner::place(l)?,
                label: planner::label(l)?,
            })
        })
        .or_else(|| {
            let place = planner::geo(geo?)?;
            Some(Located {
                label: place.clone(),
                place,
            })
        })
}

/// Where a to-do is: [`located`] by its own `LOCATION` or `GEO`; with
/// neither, where its parent is (and so on up), as a subtask is done where
/// its parent is. A to-do whose `LOCATION` is only a link is at no place,
/// whatever its parent's.
fn whereabouts(task: &Task, by_uid: &BTreeMap<&str, &Task>) -> Option<Located> {
    // Deep enough for any real tree; a loop of parents ends here too.
    const MAX_DEPTH: usize = 32;
    let mut current = task;
    for _ in 0..MAX_DEPTH {
        if current.location.is_some() || current.geo.is_some() {
            return located(current.location.as_deref(), current.geo.as_deref());
        }
        current = current
            .parent
            .as_deref()
            .filter(|p| *p != current.uid)
            .and_then(|p| by_uid.get(p).copied())?;
    }
    None
}

/// Numbers the places of `units` for the planner ([`planner::Travel::place`]):
/// units at the [same place](planner::same_place) get the same number.
fn number_places(units: &mut [Unit]) {
    let mut seen: Vec<String> = Vec::new();
    for unit in units {
        let Some(place) = &unit.place else {
            continue;
        };
        let number = seen
            .iter()
            .position(|p| planner::same_place(p, place))
            .unwrap_or_else(|| {
                seen.push(place.clone());
                seen.len() - 1
            });
        unit.task.travel.place = u32::try_from(number).ok();
    }
}

/// The travel a block of a to-do at `at` needs, if it is at a place and
/// travel time is on.
#[must_use]
pub fn errand_travel(planning: &Planning, at: Option<&Located>) -> Travel {
    let travel = &planning.travel;
    match at {
        Some(at) if travel.enabled => planner::errand(&at.place, &times(planning), legs(planning)),
        _ => Travel::NONE,
    }
}

/// Travel times as configured.
#[must_use]
pub fn times(planning: &Planning) -> planner::FixedTimes {
    let travel = &planning.travel;
    let places: Vec<(&str, SignedDuration)> = travel
        .places
        .iter()
        .map(|p| (p.location.as_str(), minutes(p.minutes)))
        .collect();
    planner::FixedTimes::new(minutes(travel.default_minutes), &places)
}

/// Which trips are configured.
#[must_use]
pub fn legs(planning: &Planning) -> planner::Legs {
    planner::Legs {
        to: planning.travel.outbound,
        back: planning.travel.return_trip,
    }
}

/// The title of a to-do's blocks.
#[must_use]
pub fn title(task: &Task) -> String {
    task.summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNTITLED)
        .to_owned()
}

/// The first category rule that matches one of the to-do's categories.
fn rule_for<'a>(planning: &'a Planning, task: &Task) -> Option<&'a CategoryRule> {
    planning
        .categories
        .iter()
        .find(|r| task.categories.iter().any(|c| same_category(c, &r.name)))
}

fn default_estimate(planning: &Planning, rule: Option<&CategoryRule>) -> SignedDuration {
    rule.and_then(|r| r.duration_minutes)
        .map_or_else(|| minutes(planning.default_duration_minutes), minutes)
}

/// Where the whole estimate of a to-do comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateFrom {
    /// Its own: `X-RECUPERO-ESTIMATE` or the task app's.
    Own(EstimateSource),
    /// Its category's rule.
    Category,
    /// `planning.default_duration_minutes`.
    Default,
}

/// The whole estimate of a to-do and where it comes from: its own
/// (`X-RECUPERO-ESTIMATE`, else `X-ESTIMATED-DURATION`, else `DURATION`),
/// else its category's, else the default. Progress is not taken off.
#[must_use]
pub fn whole_estimate(planning: &Planning, task: &Task) -> (SignedDuration, EstimateFrom) {
    if let Some(own) = task.own_estimate() {
        return (own.duration, EstimateFrom::Own(own.source));
    }
    match rule_for(planning, task).and_then(|r| r.duration_minutes) {
        Some(m) => (minutes(m), EstimateFrom::Category),
        None => (
            minutes(planning.default_duration_minutes),
            EstimateFrom::Default,
        ),
    }
}

/// The whole estimate of a to-do: its own, else its category's, else the
/// default.
fn estimate_of(planning: &Planning, task: &Task) -> SignedDuration {
    whole_estimate(planning, task).0
}

/// What the subtasks of `parent` take off its estimate. One with an
/// estimate of its own takes that; one without takes what its own subtasks
/// take, as it is not planned itself, or its default if it has none.
fn subtasks_estimate(
    planning: &Planning,
    parent: &Task,
    children: &BTreeMap<&str, Vec<&Task>>,
) -> SignedDuration {
    let mut sum = SignedDuration::ZERO;
    // Each to-do's subtasks are looked at once, which also ends a loop of
    // parents.
    let mut seen = BTreeSet::from([parent.uid.as_str()]);
    let mut open = vec![parent.uid.as_str()];
    while let Some(uid) = open.pop() {
        for task in children.get(uid).into_iter().flatten() {
            if task.uid == parent.uid {
                continue;
            }
            if task.own_estimate().is_none() && children.contains_key(task.uid.as_str()) {
                if seen.insert(&task.uid) {
                    open.push(&task.uid);
                }
            } else {
                sum += estimate_of(planning, task);
            }
        }
    }
    sum
}

pub fn default_context(planning: &Planning) -> usize {
    planning
        .contexts
        .iter()
        .position(|c| c.default)
        .unwrap_or(0)
}

pub fn matches(categories: &[String], wanted: &[String]) -> bool {
    categories
        .iter()
        .any(|c| wanted.iter().any(|w| same_category(w, c)))
}

/// Whether two category names are the same, without regard to case in any
/// script ("Geschäft" is "GESCHÄFT"). Lowercased, not case-folded, so "ß"
/// and "SS" stay apart.
fn same_category(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// What is left of `estimate`, in whole minutes (rounded up): less the
/// part `percent` says is done, or less the time `spent` in past blocks if
/// that is more. The two are not added up, as a user who updates the
/// percentage reports the same work the blocks stand for.
#[must_use]
pub fn remaining(
    estimate: SignedDuration,
    percent: Option<u8>,
    spent: SignedDuration,
) -> SignedDuration {
    let done = i64::from(percent.unwrap_or(0).min(100));
    let by_percent = estimate.as_secs() * done / 100;
    whole_minutes(SignedDuration::from_secs(
        (estimate.as_secs() - by_percent.max(spent.as_secs())).max(0),
    ))
}

/// A duration rounded up to whole minutes.
fn whole_minutes(d: SignedDuration) -> SignedDuration {
    let secs = d.as_secs().max(0) + i64::from(d.subsec_nanos() > 0);
    SignedDuration::from_secs((secs + 59) / 60 * 60)
}

/// A due date: an all-day value means the end of that day.
#[must_use]
pub fn due(value: DateValue, tz: &TimeZone) -> Timestamp {
    match value {
        DateValue::Date(d) => midnight(tz, d.tomorrow().unwrap_or(d)),
        other => start(other, tz),
    }
}

/// A start: an all-day value means the beginning of that day; a floating
/// time is read in the configured time zone.
#[must_use]
pub fn start(value: DateValue, tz: &TimeZone) -> Timestamp {
    match value {
        DateValue::Instant(t) => t,
        DateValue::Floating(dt) => tz.to_timestamp(dt).unwrap_or(Timestamp::MAX),
        DateValue::Date(d) => midnight(tz, d),
    }
}

fn midnight(tz: &TimeZone, date: Date) -> Timestamp {
    tz.to_timestamp(date.to_datetime(Time::midnight()))
        .unwrap_or(Timestamp::MAX)
}

pub fn minutes(m: u32) -> SignedDuration {
    SignedDuration::from_mins(i64::from(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use recupero_caldav::{Controls, Estimate, EstimateSource};
    use recupero_config::parse;

    const CONFIG: &str = r#"{
        "schema_version": 2, "timezone": "Europe/Berlin",
        "planning": {
            "default_duration_minutes": 30,
            "min_block_minutes": 15,
            "contexts": [
                {"id": "work", "default": true, "rhythm": "deep",
                 "hours": {"mon": {"windows": [{"start": "08:00", "end": "18:00"}]}}}
            ],
            "categories": [
                {"name": "Focus", "rhythm": "pomodoro"},
                {"name": "Errand", "duration_minutes": 20}
            ],
            "rhythms": [
                {"id": "pomodoro", "work_minutes": 25, "break_minutes": 5,
                 "long_break_minutes": 15, "long_break_after": 4},
                {"id": "deep", "work_minutes": 90, "break_minutes": 20}
            ]
        }
    }"#;

    fn mins(m: i64) -> SignedDuration {
        SignedDuration::from_mins(m)
    }

    fn task(uid: &str, estimate: Option<i64>) -> Task {
        Task {
            uid: uid.into(),
            href: format!("/t/{uid}.ics"),
            etag: None,
            summary: Some(format!("Task {uid}")),
            description: None,
            location: None,
            geo: None,
            parent: None,
            due: None,
            start: None,
            priority: None,
            status: TaskStatus::NeedsAction,
            completed: None,
            percent_complete: None,
            estimate: estimate.map(|m| Estimate {
                duration: mins(m),
                source: EstimateSource::EstimatedDuration,
            }),
            categories: Vec::new(),
            color: None,
            run: None,
            list_color: None,
            controls: Controls::default(),
        }
    }

    fn with_list(uid: &str, estimate: i64, list: &str) -> Task {
        let mut t = task(uid, Some(estimate));
        t.description = Some(format!("Notes\n{list}"));
        t
    }

    /// The units of `tasks`: key, title and minutes.
    fn plan(tasks: &[Task]) -> Vec<(UnitKey, String, i64)> {
        plan_with(tasks, &BTreeMap::new(), &BTreeMap::new())
    }

    fn plan_with(
        tasks: &[Task],
        spent: &BTreeMap<UnitKey, SignedDuration>,
        extra: &BTreeMap<UnitKey, SignedDuration>,
    ) -> Vec<(UnitKey, String, i64)> {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let refs: Vec<(&str, &Task)> = tasks.iter().map(|t| ("todos", t)).collect();
        let spent = spent
            .iter()
            .map(|(k, d)| (k.clone(), (*d).into()))
            .collect();
        units(&instance, &TimeZone::UTC, &refs, &spent, extra)
            .into_iter()
            .map(|u| (u.key, u.title, u.task.duration.as_mins()))
            .collect()
    }

    fn keys_of(list: &str) -> Vec<String> {
        let mut t = task("x", None);
        t.description = Some(list.into());
        item_keys(&t.checklist())
    }

    #[test]
    fn the_last_day_is_needed_again_once_the_estimate_is_used_up() {
        // Estimate, blocks on earlier days, blocks that ended today; what is
        // left to plan, all in minutes.
        for (estimate, earlier, today, left) in [
            (60, vec![], 60, 0),
            (60, vec![60], 0, 60),
            // Booked again and ended today, then that day is over too.
            (60, vec![60], 60, 0),
            (60, vec![60, 60], 0, 60),
            // Blocks still ahead: nothing changes until the last one.
            (240, vec![60, 60], 60, 60),
            (240, vec![60, 60, 60, 60], 0, 60),
            (90, vec![60, 30], 0, 30),
            // Booked again in two parts on two days.
            (60, vec![60], 30, 30),
            (60, vec![60, 30], 0, 30),
            // The estimate was lowered afterwards.
            (30, vec![60], 0, 30),
        ] {
            let total = earlier.iter().sum::<i64>() + today;
            let spent = Spent {
                total: mins(total),
                earlier_days: earlier.iter().map(|m| mins(*m)).collect(),
            };
            let estimate = mins(estimate);
            assert_eq!(
                remaining(estimate, None, spent.counted(estimate)),
                mins(left),
                "{estimate:?} {earlier:?} {today}"
            );
        }
    }

    #[test]
    fn the_percentage_done_is_not_booked_again() {
        let spent = Spent {
            total: mins(60),
            earlier_days: vec![mins(60)],
        };
        let hour = mins(60);
        assert_eq!(remaining(hour, Some(50), spent.counted(hour)), mins(30));
        assert_eq!(remaining(hour, Some(100), spent.counted(hour)), mins(0));
    }

    #[test]
    fn checklist_items_share_the_estimate() {
        // Tax return, 1 h, 4 items: 4 blocks of 15 min; 2 h: 30 min each.
        let list = "- [ ] Receipts\n- [ ] Form A\n- [ ] Form B\n- [ ] Send";
        let keys = keys_of(list);
        for (hours, each) in [(1, 15), (2, 30)] {
            let got = plan(&[with_list("tax", hours * 60, list)]);
            let want: Vec<(UnitKey, String, i64)> = ["Receipts", "Form A", "Form B", "Send"]
                .iter()
                .zip(&keys)
                .map(|(text, key)| (UnitKey::item("tax", key), format!("Task tax: {text}"), each))
                .collect();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn recuperos_estimate_beats_the_task_apps_and_progress_still_counts() {
        let mut set = task("set", Some(60));
        set.controls.estimate = Some(mins(120));
        set.percent_complete = Some(25);
        let mut errand = task("errand", None);
        errand.categories = vec!["Errand".into()];
        errand.controls.estimate = Some(mins(50));
        let spent = BTreeMap::from([(UnitKey::task("errand"), mins(20))]);
        let got: Vec<(String, i64)> = plan_with(&[set, errand], &spent, &BTreeMap::new())
            .into_iter()
            .map(|(k, _, m)| (k.task, m))
            .collect();
        assert_eq!(got, [("set".into(), 90), ("errand".into(), 30)]);
    }

    #[test]
    fn a_parents_estimate_from_recupero_is_shared_with_its_subtasks() {
        let mut parent = task("p", None);
        parent.controls.estimate = Some(mins(90));
        let mut child = task("c", Some(30));
        child.parent = Some("p".into());
        let got: Vec<(String, i64)> = plan(&[parent, child])
            .into_iter()
            .map(|(k, _, m)| (k.task, m))
            .collect();
        assert_eq!(got, [("p".into(), 60), ("c".into(), 30)]);
    }

    #[test]
    fn blocks_take_the_color_of_the_task_else_of_its_list() {
        let mut own = with_list("own", 60, "- [ ] One\n- [ ] Two");
        own.color = Some("red".into());
        own.list_color = Some("navy".into());
        let mut listed = task("listed", Some(60));
        listed.list_color = Some("navy".into());
        let plain = task("plain", Some(60));
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let refs = [("todos", &own), ("todos", &listed), ("todos", &plain)];
        let got: Vec<(String, Option<String>)> = units(
            &instance,
            &TimeZone::UTC,
            &refs,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .into_iter()
        .map(|u| (u.title, u.color))
        .collect();
        let color = |c: &str| Some(c.to_owned());
        assert_eq!(
            got,
            [
                ("Task own: One".to_owned(), color("red")),
                ("Task own: Two".to_owned(), color("red")),
                ("Task listed".to_owned(), color("navy")),
                ("Task plain".to_owned(), None),
            ]
        );
    }

    #[test]
    fn short_shares_plan_the_task_as_a_whole() {
        // Shopping, 45 min, 15 items: one block of 45 min.
        let list = (1..=15)
            .map(|i| format!("- [ ] Item {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let got = plan(&[with_list("shop", 45, &list)]);
        assert_eq!(got, [(UnitKey::task("shop"), "Task shop".to_owned(), 45)]);
    }

    #[test]
    fn done_items_lose_their_share_and_others_keep_theirs() {
        let list = "- [x] Receipts\n- [ ] Form A\n* [X] Form B\n[ ] Send";
        let keys = keys_of(list);
        let got = plan(&[with_list("tax", 60, list)]);
        let got: Vec<(&str, i64)> = got
            .iter()
            .map(|(k, _, m)| (k.item.as_deref().unwrap(), *m))
            .collect();
        assert_eq!(got, [(keys[1].as_str(), 15), (keys[3].as_str(), 15)]);
        // The percentage (which task apps derive from the list) is ignored
        // then, but time spent and time added by hand count per item.
        let mut t = with_list("tax", 60, list);
        t.percent_complete = Some(50);
        let item = UnitKey::item("tax", &keys[1]);
        let spent = BTreeMap::from([(item.clone(), mins(10))]);
        let extra = BTreeMap::from([(item, mins(20))]);
        let got: Vec<i64> = plan_with(&[t], &spent, &extra)
            .iter()
            .map(|u| u.2)
            .collect();
        assert_eq!(got, [25, 15]);
    }

    #[test]
    fn item_keys_survive_edits_around_them() {
        let before = keys_of("- [ ] A\n- [ ] B\n- [ ] B\n");
        let after = keys_of("- [ ] New\n- [x] A\n- [ ] B\n- [ ] B\n");
        assert_eq!(after[1..], before[..]);
        assert_eq!(before[2], format!("{}-2", before[1]));
    }

    #[test]
    fn a_subtask_finds_a_parent_whose_uid_holds_an_escape() {
        let read = |lines: &str| {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\n{lines}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
            );
            recupero_caldav::parse_task("/t.ics", None, &ics)
                .unwrap()
                .unwrap()
        };
        for uid in [r"a\,b", r"a\;b", r"a\\b"] {
            let parent = read(&format!("UID:{uid}\r\nX-ESTIMATED-DURATION:PT2H"));
            let child = read(&format!(
                "UID:c\r\nRELATED-TO:{uid}\r\nX-ESTIMATED-DURATION:PT1H"
            ));
            let got: Vec<i64> = plan(&[parent, child]).iter().map(|u| u.2).collect();
            assert_eq!(got, [60, 60]);
        }
    }

    #[test]
    fn a_parent_gets_what_its_subtasks_leave() {
        let mut parent = task("p", Some(120));
        let mut a = task("a", Some(45));
        a.parent = Some("p".into());
        // No estimate of its own: the default (30 min).
        let mut b = task("b", None);
        b.parent = Some("p".into());
        // Done subtasks still count; cancelled ones do not.
        let mut c = task("c", Some(15));
        c.parent = Some("p".into());
        c.status = TaskStatus::Completed;
        let mut d = task("d", Some(60));
        d.parent = Some("p".into());
        d.status = TaskStatus::Cancelled;
        let got = |tasks: &[Task]| -> Vec<(String, i64)> {
            plan(tasks)
                .into_iter()
                .map(|(k, _, m)| (k.task, m))
                .collect()
        };
        let all = [parent.clone(), a.clone(), b.clone(), c.clone(), d.clone()];
        assert_eq!(
            got(&all),
            [("p".into(), 30), ("a".into(), 45), ("b".into(), 30)]
        );
        // Without an estimate of its own, or with nothing left: no blocks.
        parent.estimate = None;
        assert_eq!(got(&[parent.clone(), a.clone()]), [("a".into(), 45)]);
        parent.estimate = Some(Estimate {
            duration: mins(40),
            source: EstimateSource::Duration,
        });
        assert_eq!(got(&[parent, a]), [("a".into(), 45)]);
    }

    #[test]
    fn a_subtask_without_an_estimate_takes_what_its_own_subtasks_take() {
        let child = |uid: &str, parent: &str, estimate| {
            let mut t = task(uid, estimate);
            t.parent = Some(parent.into());
            t
        };
        let minutes_of = |tasks: &[Task], uid: &str| {
            plan(tasks)
                .into_iter()
                .find(|(k, _, _)| k.task == uid)
                .map(|(_, _, m)| m)
        };
        let a = task("a", Some(120));

        // a > b > c: b is not planned itself, so only c's hour comes off.
        let tasks = [a.clone(), child("b", "a", None), child("c", "b", Some(60))];
        assert_eq!(minutes_of(&tasks, "a"), Some(60));
        assert_eq!(minutes_of(&tasks, "b"), None);

        // One level more, and next to c one with the default (30 min) and a
        // cancelled one.
        let mut cancelled = child("x", "b", Some(60));
        cancelled.status = TaskStatus::Cancelled;
        let tasks = [
            a.clone(),
            child("b", "a", None),
            child("c", "b", None),
            child("d", "c", Some(45)),
            child("e", "b", None),
            cancelled,
        ];
        assert_eq!(minutes_of(&tasks, "a"), Some(45));

        // A category's duration does not stand for the subtasks either.
        let mut errand = child("b", "a", None);
        errand.categories = vec!["Errand".into()];
        let tasks = [a.clone(), errand, child("c", "b", Some(60))];
        assert_eq!(minutes_of(&tasks, "a"), Some(60));

        // In a loop, a to-do takes nothing from itself.
        let tasks = [child("a", "b", Some(120)), child("b", "a", None)];
        assert_eq!(minutes_of(&tasks, "a"), Some(120));
        assert_eq!(plan(&[child("a", "b", None), child("b", "a", None)]), []);
    }

    #[test]
    fn a_parent_splits_what_is_left_over_its_checklist() {
        let parent = with_list("p", 90, "- [ ] One\n- [ ] Two");
        let mut child = task("c", Some(30));
        child.parent = Some("p".into());
        let got: Vec<i64> = plan(&[parent, child]).iter().map(|u| u.2).collect();
        assert_eq!(got, [30, 30, 30]);
    }

    #[test]
    fn categories_match_without_regard_to_case_beyond_ascii() {
        // Arrange
        let names = |n: &[&str]| n.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        let task = names(&[" GESCHÄFT ", "Straße"]);

        // Act
        let umlaut = matches(&task, &names(&["Geschäft"]));
        let greek = matches(&names(&["ΣΧΈΔΙΟ"]), &names(&["σχέδιο"]));
        let sharp_s = matches(&task, &names(&["STRASSE"]));
        let other = matches(&task, &names(&["Geschaft"]));

        // Assert
        assert!(umlaut);
        assert!(greek);
        assert!(!sharp_s, "lowercased, not case-folded");
        assert!(!other);
    }

    #[test]
    fn category_rule_matches_without_regard_to_case_beyond_ascii() {
        // Arrange
        let config = CONFIG.replace("\"Errand\"", "\"Einkäufe\"");
        let instance = parse(config.as_bytes()).unwrap();
        let mut errand = task("e", None);
        errand.categories = vec!["EINKÄUFE".into()];
        let refs = [("todos", &errand)];

        // Act
        let got = units(
            &instance,
            &TimeZone::UTC,
            &refs,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );

        // Assert
        assert_eq!(got[0].task.duration, mins(20));
    }

    #[test]
    fn rhythm_from_the_category_rule_else_the_context() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let mut focus = task("f", None);
        focus.categories = vec!["focus".into()];
        let plain = task("p", None);
        let refs = [("todos", &focus), ("todos", &plain)];
        let got = units(
            &instance,
            &TimeZone::UTC,
            &refs,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let rhythm = |i: usize| got[i].task.rhythm.unwrap();
        assert_eq!(rhythm(0).work, mins(25));
        assert_eq!(rhythm(0).long_break, mins(15));
        assert_eq!(rhythm(0).long_break_after, 4);
        assert_eq!(rhythm(1).work, mins(90));
        assert_eq!(rhythm(1).long_break_after, 0);
    }

    const TWO_CONTEXTS: &str = r#"{
        "schema_version": 2, "timezone": "Europe/Berlin",
        "planning": {
            "min_block_minutes": 15,
            "split": {"enabled": true, "min_part_minutes": 30},
            "contexts": [
                {"id": "work", "default": true, "rhythm": "deep",
                 "hours": {"mon": {"windows": [{"start": "08:00", "end": "18:00"}]}}},
                {"id": "home", "task_categories": ["Home"],
                 "hours": {"sat": {"windows": [{"start": "10:00", "end": "16:00"}]}}}
            ],
            "categories": [{"name": "Focus", "rhythm": "pomodoro", "split": false}],
            "rhythms": [
                {"id": "pomodoro", "work_minutes": 25, "break_minutes": 5},
                {"id": "deep", "work_minutes": 90, "break_minutes": 20}
            ],
            "travel": {"enabled": true, "default_minutes": 15,
                       "places": [{"location": "Station", "minutes": 40}]}
        }
    }"#;

    fn planned(tasks: &[Task]) -> Vec<planner::Task> {
        let instance = parse(TWO_CONTEXTS.as_bytes()).unwrap();
        let refs: Vec<(&str, &Task)> = tasks.iter().map(|t| ("todos", t)).collect();
        units(
            &instance,
            &TimeZone::UTC,
            &refs,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .into_iter()
        .map(|u| u.task)
        .collect()
    }

    #[test]
    fn an_excluded_task_is_not_planned() {
        let mut out = task("out", Some(60));
        out.controls.exclude = Some(true);
        let mut kept = task("kept", Some(60));
        kept.controls.exclude = Some(false);
        let got: Vec<String> = planned(&[out, kept]).into_iter().map(|t| t.uid).collect();
        assert_eq!(got, ["kept"]);
    }

    #[test]
    fn controls_beat_category_rule_context_and_defaults() {
        let mut plain = task("plain", Some(60));
        plain.categories = vec!["Focus".into(), "Home".into()];
        let mut tuned = plain.clone();
        tuned.uid = "tuned".into();
        tuned.controls.context = Some("work".into());
        tuned.controls.split = Some(SplitChoice::Allowed);
        tuned.controls.min_part = Some(mins(45));
        tuned.controls.rhythm = Some(RhythmChoice::Id("deep".into()));
        let mut off = plain.clone();
        off.uid = "off".into();
        off.controls.rhythm = Some(RhythmChoice::Off);
        let got = planned(&[plain, tuned, off]);

        assert_eq!(got[0].context, 1, "Home category");
        assert_eq!(got[0].split, Split::No, "the rule says no");
        assert_eq!(got[0].rhythm.unwrap().work, mins(25));

        assert_eq!(got[1].context, 0);
        assert_eq!(got[1].split, Split::Yes { min_part: mins(45) });
        assert_eq!(got[1].rhythm.unwrap().work, mins(90));

        assert_eq!(got[2].rhythm, None);
    }

    #[test]
    fn always_split_uses_the_shortest_part_of_the_task_else_the_default() {
        let mut own = task("own", Some(180));
        own.controls.split = Some(SplitChoice::Always);
        own.controls.min_part = Some(mins(20));
        let mut default = task("default", Some(180));
        default.controls.split = Some(SplitChoice::Always);
        // The category rule says never; the control wins.
        default.categories = vec!["Focus".into()];

        let got = planned(&[own, default]);

        assert_eq!(got[0].split, Split::Always { part: mins(20) });
        assert_eq!(got[1].split, Split::Always { part: mins(30) });
    }

    #[test]
    fn always_split_leaves_checklist_items_and_errands_whole() {
        let mut list = with_list("list", 180, "- [ ] One\n- [ ] Two");
        list.controls.split = Some(SplitChoice::Always);
        // Shares too short to be a block: planned as a whole, so split.
        let mut whole = with_list("whole", 20, "- [ ] One\n- [ ] Two");
        whole.controls.split = Some(SplitChoice::Always);
        let mut errand = task("errand", Some(180));
        errand.location = Some("Station".into());
        errand.controls.split = Some(SplitChoice::Always);

        let got = planned(&[list, whole, errand]);

        let splits: Vec<Split> = got.iter().map(|t| t.split).collect();
        assert_eq!(
            splits,
            [
                Split::No,
                Split::No,
                Split::Always { part: mins(30) },
                Split::No,
            ]
        );
    }

    #[test]
    fn unknown_ids_in_controls_have_no_say_and_are_warned_about() {
        let instance = parse(TWO_CONTEXTS.as_bytes()).unwrap();
        let mut t = task("t", Some(60));
        t.categories = vec!["Home".into()];
        t.controls.context = Some("nope".into());
        t.controls.rhythm = Some(RhythmChoice::Id("nope".into()));
        t.controls.invalid = vec![recupero_caldav::SPLIT];
        let got = planned(std::slice::from_ref(&t));
        assert_eq!(got[0].context, 1);
        assert_eq!(got[0].rhythm, None, "the home context has no rhythm");
        assert_eq!(
            control_warnings(&instance.planning, &t),
            [
                "X-RECUPERO-SPLIT: invalid value",
                "X-RECUPERO-CONTEXT: no such context",
                "X-RECUPERO-RHYTHM: no such rhythm",
            ]
        );
    }

    #[test]
    fn travel_time_control_beats_places_and_default() {
        let mut station = task("s", Some(30));
        station.location = Some("Station".into());
        let mut quick = station.clone();
        quick.uid = "q".into();
        quick.controls.travel_time = Some(mins(5));
        let mut none = station.clone();
        none.uid = "n".into();
        none.controls.travel_time = Some(SignedDuration::ZERO);
        none.controls.rhythm = Some(RhythmChoice::Id("deep".into()));
        let mut nowhere = task("w", Some(30));
        nowhere.controls.travel_time = Some(mins(5));
        let got = planned(&[station, quick, none, nowhere]);
        assert_eq!(
            (got[0].travel.before, got[0].travel.after),
            (mins(40), mins(40))
        );
        assert_eq!(
            (got[1].travel.before, got[1].travel.after),
            (mins(5), mins(5))
        );
        assert_eq!(got[1].split, Split::No, "an errand is one block per trip");
        assert!(got[2].travel.is_none());
        assert_eq!(
            got[2].rhythm.unwrap().work,
            mins(90),
            "no errand, so a rhythm"
        );
        assert!(got[3].travel.is_none(), "no place, no travel");
    }

    #[test]
    fn day_window_and_longest_part_reach_the_planner() {
        use jiff::civil::{date, time};
        let mut on_day = task("d", Some(120));
        on_day.controls.day = Some(date(2027, 1, 5));
        on_day.controls.max_part = Some(mins(45));
        on_day.controls.window = Some(recupero_caldav::DailyWindow {
            start: time(9, 0, 0, 0),
            end: time(12, 30, 0, 0),
        });
        let mut later = on_day.clone();
        later.uid = "l".into();
        later.start = Some(DateValue::Instant("2027-01-05T14:00:00Z".parse().unwrap()));
        let plain = task("p", Some(30));
        let got = planned(&[on_day, later, plain]);
        let midnight: Timestamp = "2027-01-05T00:00:00Z".parse().unwrap();
        let next: Timestamp = "2027-01-06T00:00:00Z".parse().unwrap();
        assert_eq!(got[0].earliest_start, Some(midnight));
        assert_eq!(got[0].latest_end, Some(next));
        assert_eq!(got[0].max_part, Some(mins(45)));
        assert_eq!(
            got[0].window,
            Some(planner::Window {
                start: time(9, 0, 0, 0),
                end: time(12, 30, 0, 0),
            })
        );
        assert_eq!(
            got[1].earliest_start,
            Some("2027-01-05T14:00:00Z".parse().unwrap()),
            "a later DTSTART wins"
        );
        assert_eq!(
            (
                got[2].earliest_start,
                got[2].latest_end,
                got[2].max_part,
                got[2].window
            ),
            (None, None, None, None)
        );
    }

    #[test]
    fn what_is_done() {
        let list = "- [x] Paid\n- [ ] Filed";
        let open = with_list("open", 60, list);
        let mut closed = task("closed", None);
        closed.status = TaskStatus::Completed;
        let keys = keys_of(list);
        let by_uid = BTreeMap::from([("open", &open), ("closed", &closed)]);
        assert!(is_done(&by_uid, &UnitKey::task("closed")));
        assert!(is_done(&by_uid, &UnitKey::item("closed", "any")));
        assert!(is_done(&by_uid, &UnitKey::item("open", &keys[0])));
        assert!(!is_done(&by_uid, &UnitKey::item("open", &keys[1])));
        assert!(!is_done(&by_uid, &UnitKey::task("open")));
        // Gone or removed: not done, nobody said so.
        assert!(!is_done(&by_uid, &UnitKey::task("gone")));
        assert!(!is_done(&by_uid, &UnitKey::item("open", "removed")));
    }
}
