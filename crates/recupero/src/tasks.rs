//! The open to-dos and their `X-RECUPERO-*` controls, for the API: what
//! `GET /v1/tasks` lists, and the property changes a
//! `PUT /v1/tasks/<uid>/controls` asks for, checked against the active
//! configuration.

use jiff::civil;
use recupero_caldav::{
    self as caldav, Controls, DailyWindow, DateValue, RhythmChoice, Task, boolean_value, day_value,
    duration_value, rhythm_value, window_value,
};
use recupero_config::api::{
    ApiError, Change, ControlsChange, EffectiveControls, MAX_CONTROL_MINUTES, RHYTHM_NONE,
    TaskControls, TaskEntry, TaskList, WindowControl,
};
use recupero_config::{Instance, Planning};

use crate::units::{Settled, control_warnings, minutes, settled, title};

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
            context: planning
                .contexts
                .get(settled.context)
                .map_or_else(String::new, |c| c.id.as_str().to_owned()),
            split: settled.split.is_some(),
            min_part_minutes: settled.split.map(units_minutes),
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
        context: controls.context.clone(),
        split: controls.split,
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
    let mut push = |name: &'static str, value: Option<String>| out.push((name, value));

    if !change.exclude.is_keep() {
        let v = change.exclude.value().copied();
        push(caldav::EXCLUDE, v.map(|b| boolean_value(b).to_owned()));
    }
    if !change.context.is_keep() {
        let v = change.context.value();
        if let Some(id) = v
            && !planning.contexts.iter().any(|c| c.id.as_str() == id)
        {
            return Err(invalid("/context", "no such context"));
        }
        push(caldav::CONTEXT, v.cloned());
    }
    if !change.split.is_keep() {
        let v = change.split.value().copied();
        push(caldav::SPLIT, v.map(|b| boolean_value(b).to_owned()));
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
        push(caldav::MIN_PART, v.map(|m| duration_value(minutes(m))));
    }
    if !change.max_part_minutes.is_keep() {
        let v = part(
            "/max_part_minutes",
            change.max_part_minutes.value().copied(),
        )?;
        push(caldav::MAX_PART, v.map(|m| duration_value(minutes(m))));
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
        push(caldav::RHYTHM, choice.as_ref().map(rhythm_value));
    }
    if !change.travel_minutes.is_keep() {
        let v = change.travel_minutes.value().copied();
        if v.is_some_and(|m| m > MAX_CONTROL_MINUTES) {
            return Err(invalid(
                "/travel_minutes",
                format!("must be 0 to {MAX_CONTROL_MINUTES} minutes"),
            ));
        }
        push(caldav::TRAVEL_TIME, v.map(|m| duration_value(minutes(m))));
    }
    if !change.day.is_keep() {
        let day = change
            .day
            .value()
            .map(|d| parse_day(d).ok_or_else(|| invalid("/day", "must be a date: YYYY-MM-DD")))
            .transpose()?;
        push(caldav::DAY, day.map(day_value));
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
        push(caldav::WINDOW, window.map(window_value));
    }
    Ok(out)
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
                context: "home".into(),
                split: true,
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
}
