//! The open to-dos and their `X-RECUPERO-*` controls, for the API: what
//! `GET /v1/tasks` lists, and the property changes a
//! `PUT /v1/tasks/<uid>/controls` asks for, checked against the active
//! configuration.

use std::ops::RangeInclusive;

use jiff::civil;
use recupero_caldav::{
    self as caldav, Controls, DailyWindow, DateValue, EstimateSource, RhythmChoice, SplitChoice,
    Task, boolean_value, day_value, duration_value, rhythm_value, split_value, window_value,
};
use recupero_config::api::{
    ApiError, Change, ControlsChange, EffectiveControls, EstimateOrigin, MAX_CONTROL_MINUTES,
    MAX_ESTIMATE_MINUTES, RHYTHM_NONE, SplitMode, TaskControls, TaskEntry, TaskList, WindowControl,
};
use recupero_config::{Instance, Planning};
use recupero_planner::Split;

use crate::units::{
    EstimateFrom, Settled, control_warnings, minutes, settled, title, whole_estimate,
};

/// The to-dos as last read, with the configuration they were read for.
#[derive(Clone)]
pub struct Snapshot {
    pub instance: Instance,
    /// Each to-do with the id of its task source.
    pub tasks: Vec<(String, Task)>,
}

impl Snapshot {
    fn refs(&self) -> Vec<(&str, &Task)> {
        self.tasks.iter().map(|(s, t)| (s.as_str(), t)).collect()
    }

    /// The open to-dos.
    #[must_use]
    pub fn list(&self) -> TaskList {
        let refs = self.refs();
        let planning = &self.instance.planning;
        let settled = settled(planning, &refs);
        TaskList {
            tasks: refs
                .iter()
                .filter_map(|&(source, task)| {
                    Some(entry(planning, source, task, settled.get(&task.uid)?))
                })
                .collect(),
        }
    }

    /// The entry of the open to-do `uid`.
    #[must_use]
    pub fn entry(&self, uid: &str) -> Option<TaskEntry> {
        let refs = self.refs();
        let planning = &self.instance.planning;
        let settled = settled(planning, &refs);
        refs.iter()
            .find(|(_, t)| t.uid == uid)
            .and_then(|&(source, task)| {
                Some(entry(planning, source, task, settled.get(&task.uid)?))
            })
    }

    /// The open to-do `uid` with its task source.
    #[must_use]
    pub fn open(&self, uid: &str) -> Option<(&str, &Task)> {
        self.tasks
            .iter()
            .find(|(_, t)| t.uid == uid && t.is_open())
            .map(|(s, t)| (s.as_str(), t))
    }

    /// Puts `task` in the place of the to-do with its `UID`.
    pub fn replace(&mut self, task: Task) {
        if let Some((_, old)) = self.tasks.iter_mut().find(|(_, t)| t.uid == task.uid) {
            *old = task;
        }
    }
}

fn entry(planning: &Planning, source: &str, task: &Task, settled: &Settled<'_>) -> TaskEntry {
    let (estimate, from) = whole_estimate(planning, task);
    let (split, shortest) = match settled.split {
        Split::No => (SplitMode::Never, None),
        Split::Yes { min_part } => (SplitMode::Allowed, Some(min_part)),
        Split::Always { part } => (SplitMode::Always, Some(part)),
    };
    TaskEntry {
        uid: task.uid.clone(),
        source: source.to_owned(),
        title: title(task),
        etag: task.etag.clone(),
        parent: task.parent.clone(),
        due: task.due.map(date_text),
        start: task.start.map(date_text),
        priority: task.priority,
        estimate_minutes: task.estimate.map(|e| units_minutes(e.duration)),
        categories: task.categories.clone(),
        controls: controls_view(&task.controls),
        effective: EffectiveControls {
            excluded: task.controls.excluded(),
            estimate_minutes: units_minutes(estimate),
            estimate_source: match from {
                EstimateFrom::Own(EstimateSource::Recupero) => EstimateOrigin::Recupero,
                EstimateFrom::Own(EstimateSource::EstimatedDuration) => {
                    EstimateOrigin::EstimatedDuration
                }
                EstimateFrom::Own(EstimateSource::Duration) => EstimateOrigin::Duration,
                EstimateFrom::Category => EstimateOrigin::Category,
                EstimateFrom::Default => EstimateOrigin::Default,
            },
            context: planning
                .contexts
                .get(settled.context)
                .map_or_else(String::new, |c| c.id.as_str().to_owned()),
            split,
            min_part_minutes: shortest.map(units_minutes),
            rhythm: settled.rhythm.map(|r| r.id.as_str().to_owned()),
            travel_before_minutes: units_minutes(settled.travel.before),
            travel_after_minutes: units_minutes(settled.travel.after),
        },
        warnings: control_warnings(planning, task),
        blocks: Vec::new(),
    }
}

fn date_text(value: DateValue) -> String {
    match value {
        DateValue::Instant(t) => t.to_string(),
        DateValue::Floating(dt) => dt.strftime("%Y-%m-%dT%H:%M:%S").to_string(),
        DateValue::Date(d) => d.to_string(),
    }
}

fn controls_view(controls: &Controls) -> TaskControls {
    TaskControls {
        exclude: controls.exclude,
        estimate_minutes: controls.estimate.map(units_minutes),
        context: controls.context.clone(),
        split: controls.split.map(split_mode),
        min_part_minutes: controls.min_part.map(units_minutes),
        max_part_minutes: controls.max_part.map(units_minutes),
        rhythm: controls.rhythm.as_ref().map(|r| match r {
            RhythmChoice::Off => RHYTHM_NONE.to_owned(),
            RhythmChoice::Id(id) => id.clone(),
        }),
        travel_minutes: controls.travel_time.map(units_minutes),
        day: controls.day.map(|d| d.to_string()),
        window: controls.window.map(|w| WindowControl {
            start: w.start.strftime("%H:%M").to_string(),
            end: w.end.strftime("%H:%M").to_string(),
        }),
    }
}

fn split_mode(choice: SplitChoice) -> SplitMode {
    match choice {
        SplitChoice::Never => SplitMode::Never,
        SplitChoice::Allowed => SplitMode::Allowed,
        SplitChoice::Always => SplitMode::Always,
    }
}

fn split_choice(mode: SplitMode) -> SplitChoice {
    match mode {
        SplitMode::Never => SplitChoice::Never,
        SplitMode::Allowed => SplitChoice::Allowed,
        SplitMode::Always => SplitChoice::Always,
    }
}

/// A property to set to a value, or to remove.
pub type PropertyChange = (&'static str, Option<String>);

fn invalid(path: &str, message: impl Into<String>) -> ApiError {
    ApiError {
        error: message.into(),
        path: Some(path.to_owned()),
    }
}

/// The property changes `change` asks for, checked against `instance`
/// and against the controls the to-do has now, which it keeps where
/// `change` says nothing.
///
/// # Errors
///
/// A value that is not allowed, with the JSON Pointer of its field.
pub fn property_changes(
    instance: &Instance,
    current: &Controls,
    change: &ControlsChange,
) -> Result<Vec<PropertyChange>, ApiError> {
    let planning = &instance.planning;
    let mut out: Vec<PropertyChange> = Vec::new();

    if !change.exclude.is_keep() {
        let v = change.exclude.value().copied();
        out.push((caldav::EXCLUDE, v.map(|b| boolean_value(b).to_owned())));
    }
    out.extend(minutes_change(
        caldav::ESTIMATE,
        "/estimate_minutes",
        &change.estimate_minutes,
        1..=MAX_ESTIMATE_MINUTES,
    )?);
    if !change.context.is_keep() {
        let v = change.context.value();
        if let Some(id) = v
            && !planning.contexts.iter().any(|c| c.id.as_str() == id)
        {
            return Err(invalid("/context", "no such context"));
        }
        out.push((caldav::CONTEXT, v.cloned()));
    }
    if !change.split.is_keep() {
        let v = change.split.value().map(|&mode| split_choice(mode));
        out.push((caldav::SPLIT, v.map(|s| split_value(s).to_owned())));
    }
    let part = |path: &str, v: Option<u32>| -> Result<Option<u32>, ApiError> {
        match v {
            Some(m) if m == 0 || m > MAX_CONTROL_MINUTES => Err(invalid(
                path,
                format!("must be 1 to {MAX_CONTROL_MINUTES} minutes"),
            )),
            other => Ok(other),
        }
    };
    if !change.min_part_minutes.is_keep() {
        let v = part(
            "/min_part_minutes",
            change.min_part_minutes.value().copied(),
        )?;
        out.push((caldav::MIN_PART, v.map(|m| duration_value(minutes(m)))));
    }
    if !change.max_part_minutes.is_keep() {
        let v = part(
            "/max_part_minutes",
            change.max_part_minutes.value().copied(),
        )?;
        out.push((caldav::MAX_PART, v.map(|m| duration_value(minutes(m)))));
    }
    let merged = |change: &Change<u32>, now: Option<jiff::SignedDuration>| match change {
        Change::Keep => now.map(units_minutes),
        other => other.value().copied(),
    };
    let min = merged(&change.min_part_minutes, current.min_part);
    let max = merged(&change.max_part_minutes, current.max_part);
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Err(invalid(
            "/min_part_minutes",
            "the shortest part is longer than the longest",
        ));
    }
    if !change.rhythm.is_keep() {
        let choice = match change.rhythm.value().map(String::as_str) {
            None => None,
            Some(RHYTHM_NONE) => Some(RhythmChoice::Off),
            Some(id) if planning.rhythms.iter().any(|r| r.id.as_str() == id) => {
                Some(RhythmChoice::Id(id.to_owned()))
            }
            Some(_) => return Err(invalid("/rhythm", "no such rhythm")),
        };
        out.push((caldav::RHYTHM, choice.as_ref().map(rhythm_value)));
    }
    out.extend(minutes_change(
        caldav::TRAVEL_TIME,
        "/travel_minutes",
        &change.travel_minutes,
        0..=MAX_CONTROL_MINUTES,
    )?);
    if !change.day.is_keep() {
        let day = change
            .day
            .value()
            .map(|d| parse_day(d).ok_or_else(|| invalid("/day", "must be a date: YYYY-MM-DD")))
            .transpose()?;
        out.push((caldav::DAY, day.map(day_value)));
    }
    if !change.window.is_keep() {
        let window = change
            .window
            .value()
            .map(|w| {
                parse_window(w).ok_or_else(|| {
                    invalid("/window", "must be HH:MM to HH:MM, the end after the start")
                })
            })
            .transpose()?;
        out.push((caldav::WINDOW, window.map(window_value)));
    }
    Ok(out)
}

/// The change of the duration control `name` (field `path`), whose value
/// must be in `range` minutes; `None` if the field is absent.
fn minutes_change(
    name: &'static str,
    path: &str,
    change: &Change<u32>,
    range: RangeInclusive<u32>,
) -> Result<Option<PropertyChange>, ApiError> {
    if change.is_keep() {
        return Ok(None);
    }
    let v = change.value().copied();
    if v.is_some_and(|m| !range.contains(&m)) {
        return Err(invalid(
            path,
            format!("must be {} to {} minutes", range.start(), range.end()),
        ));
    }
    Ok(Some((name, v.map(|m| duration_value(minutes(m))))))
}

fn units_minutes(d: jiff::SignedDuration) -> u32 {
    u32::try_from(d.as_mins().max(0)).unwrap_or(u32::MAX)
}

fn parse_day(s: &str) -> Option<civil::Date> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    s.parse().ok()
}

fn parse_clock(s: &str) -> Option<civil::Time> {
    let b = s.as_bytes();
    if b.len() != 5 || b[2] != b':' {
        return None;
    }
    let hour: i8 = s[..2].parse().ok()?;
    let minute: i8 = s[3..].parse().ok()?;
    civil::Time::new(hour, minute, 0, 0).ok()
}

fn parse_window(w: &WindowControl) -> Option<DailyWindow> {
    let window = DailyWindow {
        start: parse_clock(&w.start)?,
        end: parse_clock(&w.end)?,
    };
    (window.end > window.start).then_some(window)
}

/// The changes as `recupero_caldav::patch_vtodo` takes them.
#[must_use]
pub fn as_patch(changes: &[PropertyChange]) -> Vec<(&str, Option<&str>)> {
    changes
        .iter()
        .map(|(name, value)| (*name, value.as_deref()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use recupero_caldav::parse_task;
    use recupero_config::parse;

    const CONFIG: &str = r#"{
        "schema_version": 2, "timezone": "Europe/Berlin",
        "planning": {
            "split": {"enabled": false, "min_part_minutes": 30},
            "contexts": [
                {"id": "work", "default": true,
                 "hours": {"mon": {"windows": [{"start": "08:00", "end": "18:00"}]}}},
                {"id": "home",
                 "hours": {"sat": {"windows": [{"start": "10:00", "end": "16:00"}]}}}
            ],
            "rhythms": [{"id": "deep", "work_minutes": 90, "break_minutes": 20}]
        }
    }"#;

    fn instance() -> Instance {
        parse(CONFIG.as_bytes()).unwrap()
    }

    fn change(json: &str) -> ControlsChange {
        serde_json::from_str(json).unwrap()
    }

    fn changes(json: &str) -> Result<Vec<PropertyChange>, ApiError> {
        property_changes(&instance(), &Controls::default(), &change(json))
    }

    fn task(props: &str) -> Task {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t1\r\nSUMMARY:Tax\r\nDUE;VALUE=DATE:20261220\r\n{props}END:VTODO\r\nEND:VCALENDAR\r\n"
        );
        parse_task("/t1.ics", Some("\"e1\""), &ics)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_change_sets_removes_and_keeps() {
        let got = changes(
            r#"{"exclude": true, "context": null, "min_part_minutes": 90, "rhythm": "NONE",
                "travel_minutes": 0, "day": "2026-12-15", "window": {"start": "14:00", "end": "17:30"}}"#,
        )
        .unwrap();
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            got,
            [
                (caldav::EXCLUDE, some("TRUE")),
                (caldav::CONTEXT, None),
                (caldav::MIN_PART, some("PT1H30M")),
                (caldav::RHYTHM, some("NONE")),
                (caldav::TRAVEL_TIME, some("PT0M")),
                (caldav::DAY, some("20261215")),
                (caldav::WINDOW, some("1400-1730")),
            ]
        );
        assert_eq!(changes("{}").unwrap(), []);
    }

    #[test]
    fn values_that_are_not_allowed_are_refused_with_their_field() {
        for (json, path) in [
            (r#"{"context": "nope"}"#, "/context"),
            (r#"{"rhythm": "none"}"#, "/rhythm"),
            (r#"{"min_part_minutes": 0}"#, "/min_part_minutes"),
            (r#"{"max_part_minutes": 1441}"#, "/max_part_minutes"),
            (
                r#"{"min_part_minutes": 60, "max_part_minutes": 30}"#,
                "/min_part_minutes",
            ),
            (r#"{"travel_minutes": 1441}"#, "/travel_minutes"),
            (r#"{"day": "20261215"}"#, "/day"),
            (r#"{"day": "2026-02-30"}"#, "/day"),
            (
                r#"{"window": {"start": "17:00", "end": "14:00"}}"#,
                "/window",
            ),
            (
                r#"{"window": {"start": "9:00", "end": "14:00"}}"#,
                "/window",
            ),
        ] {
            let error = changes(json).unwrap_err();
            assert_eq!(error.path.as_deref(), Some(path), "{json}");
        }
        assert!(serde_json::from_str::<ControlsChange>(r#"{"summary": "x"}"#).is_err());
        assert!(serde_json::from_str::<ControlsChange>(r#"{"split": "yes"}"#).is_err());
    }

    #[test]
    fn min_and_max_are_checked_against_what_the_task_has() {
        let current = task("X-RECUPERO-MAX-PART:PT30M\r\n").controls;
        let refused = property_changes(
            &instance(),
            &current,
            &change(r#"{"min_part_minutes": 45}"#),
        );
        assert!(refused.is_err());
        let both = property_changes(
            &instance(),
            &current,
            &change(r#"{"min_part_minutes": 45, "max_part_minutes": null}"#),
        );
        assert!(both.is_ok());
    }

    #[test]
    fn lists_controls_as_set_and_as_planned() {
        let snapshot = Snapshot {
            instance: instance(),
            tasks: vec![(
                "todos".to_owned(),
                task(
                    "X-RECUPERO-CONTEXT:home\r\nX-RECUPERO-SPLIT:TRUE\r\nX-RECUPERO-RHYTHM:deep\r\nX-RECUPERO-WINDOW:0900-1200\r\nX-RECUPERO-DAY:bad\r\n",
                ),
            )],
        };
        let list = snapshot.list();
        assert_eq!(list.tasks.len(), 1);
        let entry = &list.tasks[0];
        assert_eq!(entry.title, "Tax");
        assert_eq!(entry.etag.as_deref(), Some("\"e1\""));
        assert_eq!(entry.due.as_deref(), Some("2026-12-20"));
        assert_eq!(entry.controls.context.as_deref(), Some("home"));
        assert_eq!(
            entry.controls.window,
            Some(WindowControl {
                start: "09:00".into(),
                end: "12:00".into()
            })
        );
        assert_eq!(entry.controls.day, None);
        assert_eq!(
            entry.effective,
            EffectiveControls {
                excluded: false,
                estimate_minutes: 30,
                estimate_source: EstimateOrigin::Default,
                context: "home".into(),
                split: SplitMode::Allowed,
                min_part_minutes: Some(30),
                rhythm: Some("deep".into()),
                travel_before_minutes: 0,
                travel_after_minutes: 0,
            }
        );
        assert_eq!(entry.warnings, ["X-RECUPERO-DAY: invalid value"]);
        assert_eq!(snapshot.entry("t1"), Some(entry.clone()));
        assert_eq!(snapshot.entry("nope"), None);
    }

    #[test]
    fn splitting_is_set_to_each_mode_and_listed_as_set_and_as_planned() {
        for (json, value, mode) in [
            ("false", "FALSE", SplitMode::Never),
            ("true", "TRUE", SplitMode::Allowed),
            (r#""always""#, "ALWAYS", SplitMode::Always),
        ] {
            assert_eq!(
                changes(&format!(r#"{{"split": {json}}}"#)).unwrap(),
                [(caldav::SPLIT, Some(value.to_owned()))]
            );
            let snapshot = Snapshot {
                instance: instance(),
                tasks: vec![(
                    "todos".to_owned(),
                    task(&format!("X-RECUPERO-SPLIT:{value}\r\n")),
                )],
            };
            let entry = snapshot.entry("t1").unwrap();
            assert_eq!(entry.controls.split, Some(mode));
            assert_eq!(entry.effective.split, mode);
            let shortest = (mode != SplitMode::Never).then_some(30);
            assert_eq!(entry.effective.min_part_minutes, shortest, "{value}");
            assert_eq!(serde_json::to_string(&mode).unwrap(), json);
        }
    }

    #[test]
    fn an_estimate_is_set_as_a_duration_and_removed_with_null() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            changes(r#"{"estimate_minutes": 90}"#).unwrap(),
            [(caldav::ESTIMATE, some("PT1H30M"))]
        );
        assert_eq!(
            changes(r#"{"estimate_minutes": 2400}"#).unwrap(),
            [(caldav::ESTIMATE, some("PT40H"))]
        );
        assert_eq!(
            changes(r#"{"estimate_minutes": null}"#).unwrap(),
            [(caldav::ESTIMATE, None)]
        );
        for json in [
            r#"{"estimate_minutes": 0}"#,
            r#"{"estimate_minutes": 10081}"#,
        ] {
            let error = changes(json).unwrap_err();
            assert_eq!(error.path.as_deref(), Some("/estimate_minutes"), "{json}");
        }
    }

    #[test]
    fn the_estimate_that_applies_and_where_it_comes_from() {
        let config = CONFIG.replace(
            r#""rhythms""#,
            r#""default_duration_minutes": 45,
               "categories": [{"name": "Errand", "duration_minutes": 20}],
               "rhythms""#,
        );
        let instance = parse(config.as_bytes()).unwrap();
        let cases = [
            (
                "X-RECUPERO-ESTIMATE:PT2H\r\nX-ESTIMATED-DURATION:PT1H\r\nDURATION:PT3H\r\nCATEGORIES:Errand\r\n",
                120,
                EstimateOrigin::Recupero,
            ),
            (
                "X-ESTIMATED-DURATION:PT1H\r\nDURATION:PT3H\r\nCATEGORIES:Errand\r\n",
                60,
                EstimateOrigin::EstimatedDuration,
            ),
            (
                "DURATION:PT3H\r\nCATEGORIES:Errand\r\n",
                180,
                EstimateOrigin::Duration,
            ),
            ("CATEGORIES:Errand\r\n", 20, EstimateOrigin::Category),
            ("", 45, EstimateOrigin::Default),
            (
                "X-RECUPERO-ESTIMATE:soon\r\nX-ESTIMATED-DURATION:PT1H\r\n",
                60,
                EstimateOrigin::EstimatedDuration,
            ),
        ];
        for (props, minutes, origin) in cases {
            let snapshot = Snapshot {
                instance: instance.clone(),
                tasks: vec![("todos".to_owned(), task(props))],
            };
            let entry = snapshot.entry("t1").unwrap();
            assert_eq!(entry.effective.estimate_minutes, minutes, "{props}");
            assert_eq!(entry.effective.estimate_source, origin, "{props}");
        }
        let both = Snapshot {
            instance,
            tasks: vec![(
                "todos".to_owned(),
                task("X-RECUPERO-ESTIMATE:PT2H\r\nX-ESTIMATED-DURATION:PT1H\r\n"),
            )],
        }
        .entry("t1")
        .unwrap();
        assert_eq!(both.controls.estimate_minutes, Some(120));
        assert_eq!(both.estimate_minutes, Some(60));
    }
}
