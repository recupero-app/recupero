//! Recupero's per-task controls: `X-RECUPERO-*` properties on a to-do that
//! fine-tune how it is planned, and [`patch_vtodo`], which changes such
//! properties in a calendar object and leaves everything else as it was.

use jiff::{SignedDuration, Timestamp, civil};

use crate::ical::{ParseError, Property, content_line, parse_date, parse_duration};
use crate::write::utc;

/// `TRUE`: the to-do is not planned.
pub const EXCLUDE: &str = "X-RECUPERO-EXCLUDE";
/// How long the to-do takes (a `DURATION`); beats the task app's estimate.
pub const ESTIMATE: &str = "X-RECUPERO-ESTIMATE";
/// Id of the context the to-do is planned in.
pub const CONTEXT: &str = "X-RECUPERO-CONTEXT";
/// `TRUE` or `FALSE`: whether the to-do may be split; `ALWAYS`: it is cut
/// into blocks of the shortest part.
pub const SPLIT: &str = "X-RECUPERO-SPLIT";
/// Shortest part when it is split (a `DURATION`).
pub const MIN_PART: &str = "X-RECUPERO-MIN-PART";
/// Longest block (a `DURATION`).
pub const MAX_PART: &str = "X-RECUPERO-MAX-PART";
/// Id of the rhythm it is worked in, or `NONE`.
pub const RHYTHM: &str = "X-RECUPERO-RHYTHM";
/// Travel time each way (a `DURATION`); `PT0M`: none.
pub const TRAVEL_TIME: &str = "X-RECUPERO-TRAVEL-TIME";
/// The only day it may be planned on (a `DATE`).
pub const DAY: &str = "X-RECUPERO-DAY";
/// The time of day it may be planned in: `HHMM-HHMM`.
pub const WINDOW: &str = "X-RECUPERO-WINDOW";

/// Every control property, in the order they are documented.
pub const CONTROL_NAMES: [&str; 10] = [
    EXCLUDE,
    ESTIMATE,
    CONTEXT,
    SPLIT,
    MIN_PART,
    MAX_PART,
    RHYTHM,
    TRAVEL_TIME,
    DAY,
    WINDOW,
];

const NONE: &str = "NONE";
const ALWAYS: &str = "ALWAYS";

/// The controls set on a to-do. A control that is not set, or whose value
/// cannot be read, is `None`; the latter is named in
/// [`Controls::invalid`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Controls {
    pub exclude: Option<bool>,
    pub estimate: Option<SignedDuration>,
    pub context: Option<String>,
    pub split: Option<SplitChoice>,
    pub min_part: Option<SignedDuration>,
    pub max_part: Option<SignedDuration>,
    pub rhythm: Option<RhythmChoice>,
    pub travel_time: Option<SignedDuration>,
    pub day: Option<civil::Date>,
    pub window: Option<DailyWindow>,
    /// Names of the control properties whose value could not be read.
    pub invalid: Vec<&'static str>,
}

impl Controls {
    /// Whether the to-do is left out of planning.
    #[must_use]
    pub fn excluded(&self) -> bool {
        self.exclude == Some(true)
    }
}

/// `X-RECUPERO-SPLIT`: whether the to-do is split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitChoice {
    /// `FALSE`: one block.
    Never,
    /// `TRUE`: several blocks where one does not fit.
    Allowed,
    /// `ALWAYS`: blocks of the shortest part.
    Always,
}

/// `X-RECUPERO-RHYTHM`: a rhythm by id, or none at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RhythmChoice {
    /// `NONE`: no rhythm, whatever the category or context says.
    Off,
    Id(String),
}

/// `X-RECUPERO-WINDOW`: local wall-clock times, `end` after `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailyWindow {
    pub start: civil::Time,
    pub end: civil::Time,
}

/// Reads the controls from the properties of a to-do.
pub(crate) fn controls(props: &[Property]) -> Controls {
    let mut out = Controls::default();
    let mut invalid = Vec::new();
    let read = |name: &'static str| -> Option<String> {
        Some(
            props
                .iter()
                .find(|p| p.name == name)?
                .value
                .trim()
                .to_owned(),
        )
    };
    let raw: Vec<(&'static str, Option<String>)> = CONTROL_NAMES
        .iter()
        .map(|&name| (name, read(name)))
        .collect();
    for (name, value) in raw {
        let Some(value) = value else { continue };
        let ok = match name {
            EXCLUDE => boolean(&value).map(|v| out.exclude = Some(v)),
            ESTIMATE => positive(&value).map(|v| out.estimate = Some(v)),
            CONTEXT => id(&value).map(|v| out.context = Some(v)),
            SPLIT => split(&value).map(|v| out.split = Some(v)),
            MIN_PART => positive(&value).map(|v| out.min_part = Some(v)),
            MAX_PART => positive(&value).map(|v| out.max_part = Some(v)),
            RHYTHM => rhythm(&value).map(|v| out.rhythm = Some(v)),
            TRAVEL_TIME => parse_duration(&value)
                .filter(|d| !d.is_negative())
                .map(|v| out.travel_time = Some(v)),
            DAY => parse_date(&value).ok().map(|v| out.day = Some(v)),
            WINDOW => window(&value).map(|v| out.window = Some(v)),
            _ => None,
        };
        if ok.is_none() {
            invalid.push(name);
        }
    }
    out.invalid = invalid;
    out
}

fn boolean(value: &str) -> Option<bool> {
    if value.eq_ignore_ascii_case("TRUE") {
        Some(true)
    } else if value.eq_ignore_ascii_case("FALSE") {
        Some(false)
    } else {
        None
    }
}

fn split(value: &str) -> Option<SplitChoice> {
    if value.eq_ignore_ascii_case(ALWAYS) {
        return Some(SplitChoice::Always);
    }
    boolean(value).map(|allowed| {
        if allowed {
            SplitChoice::Allowed
        } else {
            SplitChoice::Never
        }
    })
}

fn id(value: &str) -> Option<String> {
    (!value.is_empty()
        && !value.contains(|c: char| c.is_control() || c == ',' || c == ';' || c == '\\'))
    .then(|| value.to_owned())
}

fn positive(value: &str) -> Option<SignedDuration> {
    parse_duration(value).filter(SignedDuration::is_positive)
}

fn rhythm(value: &str) -> Option<RhythmChoice> {
    if value == NONE {
        Some(RhythmChoice::Off)
    } else {
        id(value).map(RhythmChoice::Id)
    }
}

fn window(value: &str) -> Option<DailyWindow> {
    let (start, end) = value.split_once('-')?;
    let window = DailyWindow {
        start: clock(start)?,
        end: clock(end)?,
    };
    (window.end > window.start).then_some(window)
}

fn clock(s: &str) -> Option<civil::Time> {
    let s = s.trim();
    if s.len() != 4 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hour: i8 = s[..2].parse().ok()?;
    let minute: i8 = s[2..].parse().ok()?;
    civil::Time::new(hour, minute, 0, 0).ok()
}

/// How a boolean control is written.
#[must_use]
pub fn boolean_value(value: bool) -> &'static str {
    if value { "TRUE" } else { "FALSE" }
}

/// How `X-RECUPERO-SPLIT` is written.
#[must_use]
pub fn split_value(value: SplitChoice) -> &'static str {
    match value {
        SplitChoice::Never => boolean_value(false),
        SplitChoice::Allowed => boolean_value(true),
        SplitChoice::Always => ALWAYS,
    }
}

/// How a duration control is written: `PT1H30M`, `PT0M` for none. Seconds
/// are dropped.
#[must_use]
pub fn duration_value(value: SignedDuration) -> String {
    let minutes = value.as_mins().max(0);
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("PT{m}M"),
        (h, 0) => format!("PT{h}H"),
        (h, m) => format!("PT{h}H{m}M"),
    }
}

/// How `X-RECUPERO-RHYTHM` is written.
#[must_use]
pub fn rhythm_value(value: &RhythmChoice) -> String {
    match value {
        RhythmChoice::Off => NONE.to_owned(),
        RhythmChoice::Id(id) => id.clone(),
    }
}

/// How `X-RECUPERO-DAY` is written: `YYYYMMDD`.
#[must_use]
pub fn day_value(value: civil::Date) -> String {
    value.strftime("%Y%m%d").to_string()
}

/// How `X-RECUPERO-WINDOW` is written: `HHMM-HHMM`.
#[must_use]
pub fn window_value(value: DailyWindow) -> String {
    format!(
        "{}-{}",
        value.start.strftime("%H%M"),
        value.end.strftime("%H%M")
    )
}

/// One logical line of a calendar object: its bytes in the text, folded
/// lines and line break included, and its unfolded content.
struct Line {
    start: usize,
    end: usize,
    content: String,
}

fn lines(ics: &str) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut pos = 0;
    for raw in ics.split_inclusive('\n') {
        let content = raw.strip_suffix('\n').unwrap_or(raw);
        let content = content.strip_suffix('\r').unwrap_or(content);
        let end = pos + raw.len();
        match (content.strip_prefix([' ', '\t']), out.last_mut()) {
            (Some(rest), Some(last)) => {
                last.end = end;
                last.content.push_str(rest);
            }
            _ => out.push(Line {
                start: pos,
                end,
                content: content.to_owned(),
            }),
        }
        pos = end;
    }
    out
}

/// The master `VTODO` (the first one directly inside `VCALENDAR` without a
/// `RECURRENCE-ID`): the index of its `END` line and its own properties by
/// line index and name.
struct Master {
    end: usize,
    props: Vec<(usize, String)>,
}

fn master(lines: &[Line]) -> Result<Master, ParseError> {
    let mut stack: Vec<String> = Vec::new();
    let mut current: Option<(Vec<(usize, String)>, bool)> = None;
    for (index, line) in lines.iter().enumerate() {
        if line.content.trim().is_empty() {
            continue;
        }
        let property = content_line(&line.content)
            .map_err(|e| ParseError::new(format!("line {}: {e}", index + 1)))?;
        match property.name.as_str() {
            "BEGIN" => {
                let name = property.value.trim().to_ascii_uppercase();
                if name == "VTODO" && stack.last().is_some_and(|c| c == "VCALENDAR") {
                    current = Some((Vec::new(), false));
                }
                stack.push(name);
            }
            "END" => {
                let name = property.value.trim().to_ascii_uppercase();
                if stack.pop().as_deref() != Some(name.as_str()) {
                    return Err(ParseError::new("unbalanced BEGIN/END"));
                }
                if name == "VTODO"
                    && stack.last().is_some_and(|c| c == "VCALENDAR")
                    && let Some((props, recurring)) = current.take()
                    && !recurring
                {
                    return Ok(Master { end: index, props });
                }
            }
            name => {
                if stack.last().is_some_and(|c| c == "VTODO")
                    && let Some((props, recurring)) = current.as_mut()
                {
                    *recurring |= name == "RECURRENCE-ID";
                    props.push((index, name.to_owned()));
                }
            }
        }
    }
    Err(ParseError::new("no VTODO"))
}

/// Changes properties of the master `VTODO` of a calendar object and sets
/// its `LAST-MODIFIED` to `now`; nothing else changes, byte for byte.
///
/// Each change names an `X-RECUPERO-*` property and its new value, or
/// `None` to remove it. A property that is there keeps its place (a
/// repeat of it goes); a new one goes before `END:VTODO`. New lines use
/// the object's line breaks and are folded at 75 octets.
///
/// # Errors
///
/// If the object cannot be read, has no master `VTODO`, or a change names
/// another property or a value with a line break or control character.
pub fn patch_vtodo(
    ics: &str,
    changes: &[(&str, Option<&str>)],
    now: Timestamp,
) -> Result<String, ParseError> {
    for (name, value) in changes {
        let upper = name.to_ascii_uppercase();
        if !upper.starts_with("X-RECUPERO-")
            || upper.len() == "X-RECUPERO-".len()
            || !upper
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(ParseError::new(format!("not a control property: {name}")));
        }
        if value.is_some_and(|v| v.chars().any(char::is_control)) {
            return Err(ParseError::new(format!("{upper}: control character")));
        }
    }
    let lines = lines(ics);
    let master = master(&lines)?;
    let newline = if ics.contains("\r\n") { "\r\n" } else { "\n" };
    let stamp = utc(now);
    let mut all: Vec<(String, Option<&str>)> = changes
        .iter()
        .map(|(n, v)| (n.to_ascii_uppercase(), *v))
        .collect();
    all.push(("LAST-MODIFIED".to_owned(), Some(stamp.as_str())));

    // What becomes of a line: `Some(None)` drops it, `Some(Some(text))`
    // replaces it.
    let mut replaced: Vec<Option<Option<String>>> = vec![None; lines.len()];
    let mut added: Vec<String> = Vec::new();
    for (name, value) in &all {
        let mut found = master.props.iter().filter(|(_, n)| n == name);
        match value {
            Some(value) => {
                let line = format!("{name}:{value}");
                match found.next() {
                    Some((index, _)) => replaced[*index] = Some(Some(line)),
                    None => added.push(line),
                }
                for (index, _) in found {
                    replaced[*index] = Some(None);
                }
            }
            None => {
                for (index, _) in found {
                    replaced[*index] = Some(None);
                }
            }
        }
    }

    let mut out = String::with_capacity(ics.len() + 64);
    for (index, line) in lines.iter().enumerate() {
        if index == master.end {
            for new in &added {
                fold(new, newline, &mut out);
            }
        }
        match &replaced[index] {
            None => out.push_str(&ics[line.start..line.end]),
            Some(None) => {}
            Some(Some(new)) => fold(new, newline, &mut out),
        }
    }
    Ok(out)
}

fn fold(line: &str, newline: &str, out: &mut String) {
    let mut used = 0;
    for c in line.chars() {
        let len = c.len_utf8();
        if used + len > 75 {
            out.push_str(newline);
            out.push(' ');
            used = 1;
        }
        out.push(c);
        used += len;
    }
    out.push_str(newline);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_task;

    const NOW: &str = "2026-12-12T10:00:00Z";

    fn now() -> Timestamp {
        NOW.parse().unwrap()
    }

    fn todo(props: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VTODO\r\nUID:t1\r\n{props}END:VTODO\r\nEND:VCALENDAR\r\n"
        )
    }

    fn read(props: &str) -> Controls {
        parse_task("/t.ics", None, &todo(props))
            .unwrap()
            .unwrap()
            .controls
    }

    #[test]
    fn reads_every_control() {
        let got = read(
            "X-RECUPERO-EXCLUDE:true\r\nX-RECUPERO-ESTIMATE:PT2H15M\r\nX-RECUPERO-CONTEXT:work\r\nX-RECUPERO-SPLIT:FALSE\r\n\
             X-RECUPERO-MIN-PART:PT30M\r\nX-RECUPERO-MAX-PART:PT1H30M\r\nX-RECUPERO-RHYTHM:NONE\r\n\
             X-RECUPERO-TRAVEL-TIME:PT0M\r\nX-RECUPERO-DAY:20261215\r\nX-RECUPERO-WINDOW:1400-1700\r\n",
        );
        assert_eq!(
            got,
            Controls {
                exclude: Some(true),
                estimate: Some(SignedDuration::from_mins(135)),
                context: Some("work".into()),
                split: Some(SplitChoice::Never),
                min_part: Some(SignedDuration::from_mins(30)),
                max_part: Some(SignedDuration::from_mins(90)),
                rhythm: Some(RhythmChoice::Off),
                travel_time: Some(SignedDuration::ZERO),
                day: Some(civil::date(2026, 12, 15)),
                window: Some(DailyWindow {
                    start: civil::time(14, 0, 0, 0),
                    end: civil::time(17, 0, 0, 0),
                }),
                invalid: Vec::new(),
            }
        );
        assert!(got.excluded());
    }

    #[test]
    fn invalid_values_count_as_not_set_and_are_named() {
        let got = read(
            "X-RECUPERO-EXCLUDE:yes\r\nX-RECUPERO-ESTIMATE:PT0M\r\nX-RECUPERO-SPLIT:\r\nX-RECUPERO-MIN-PART:PT0M\r\n\
             X-RECUPERO-MAX-PART:-PT1H\r\nX-RECUPERO-TRAVEL-TIME:20\r\nX-RECUPERO-DAY:2026-12-15\r\n\
             X-RECUPERO-WINDOW:1700-1400\r\nX-RECUPERO-RHYTHM:a,b\r\nX-RECUPERO-CONTEXT:home\r\n",
        );
        assert_eq!(got.context.as_deref(), Some("home"));
        assert_eq!(
            Controls {
                context: None,
                ..got.clone()
            },
            Controls {
                invalid: vec![
                    EXCLUDE,
                    ESTIMATE,
                    SPLIT,
                    MIN_PART,
                    MAX_PART,
                    RHYTHM,
                    TRAVEL_TIME,
                    DAY,
                    WINDOW
                ],
                ..Controls::default()
            }
        );
        assert!(!got.excluded());
    }

    #[test]
    fn values_are_written_as_they_are_read() {
        assert_eq!(duration_value(SignedDuration::from_mins(90)), "PT1H30M");
        assert_eq!(duration_value(SignedDuration::from_mins(120)), "PT2H");
        assert_eq!(duration_value(SignedDuration::ZERO), "PT0M");
        assert_eq!(day_value(civil::date(2026, 1, 5)), "20260105");
        let w = DailyWindow {
            start: civil::time(9, 5, 0, 0),
            end: civil::time(12, 0, 0, 0),
        };
        assert_eq!(window_value(w), "0905-1200");
        assert_eq!(window(&window_value(w)), Some(w));
        assert_eq!(rhythm_value(&RhythmChoice::Off), "NONE");
        assert_eq!(boolean_value(false), "FALSE");
    }

    #[test]
    fn splitting_is_read_in_any_case_and_written_back() {
        for (text, choice) in [
            ("FALSE", SplitChoice::Never),
            ("TRUE", SplitChoice::Allowed),
            ("ALWAYS", SplitChoice::Always),
        ] {
            for value in [text.to_owned(), text.to_lowercase()] {
                let got = read(&format!("X-RECUPERO-SPLIT:{value}\r\n"));
                assert_eq!(got.split, Some(choice), "{value}");
            }
            assert_eq!(split_value(choice), text);
        }
    }

    #[test]
    fn patch_keeps_every_other_byte() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//App//EN\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nEND:VTIMEZONE\r\n\
                   BEGIN:VTODO\r\nUID:t1\r\nSUMMARY;LANGUAGE=de:Lange Zeile die gefaltet ist und weiter\r\n  geht\r\n\
                   X-RECUPERO-SPLIT:TRUE\r\nX-OTHER-APP;X-P=\"a:b\":keep me\r\nLAST-MODIFIED:20260101T000000Z\r\n\
                   BEGIN:VALARM\r\nACTION:DISPLAY\r\nX-RECUPERO-SPLIT:TRUE\r\nEND:VALARM\r\n\
                   X-RECUPERO-SPLIT:TRUE\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let got = patch_vtodo(
            ics,
            &[(SPLIT, Some("FALSE")), ("x-recupero-context", Some("work"))],
            now(),
        )
        .unwrap();
        let want = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//App//EN\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nEND:VTIMEZONE\r\n\
                    BEGIN:VTODO\r\nUID:t1\r\nSUMMARY;LANGUAGE=de:Lange Zeile die gefaltet ist und weiter\r\n  geht\r\n\
                    X-RECUPERO-SPLIT:FALSE\r\nX-OTHER-APP;X-P=\"a:b\":keep me\r\nLAST-MODIFIED:20261212T100000Z\r\n\
                    BEGIN:VALARM\r\nACTION:DISPLAY\r\nX-RECUPERO-SPLIT:TRUE\r\nEND:VALARM\r\n\
                    X-RECUPERO-CONTEXT:work\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        assert_eq!(got, want);
    }

    #[test]
    fn patch_removes_and_adds_last_modified_with_the_objects_line_breaks() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VTODO\nUID:t1\nX-RECUPERO-EXCLUDE:TRUE\n  \nX-RECUPERO-DAY:20261215\nEND:VTODO\nEND:VCALENDAR";
        let got = patch_vtodo(ics, &[(EXCLUDE, None), (DAY, None)], now()).unwrap();
        assert_eq!(
            got,
            "BEGIN:VCALENDAR\nBEGIN:VTODO\nUID:t1\nLAST-MODIFIED:20261212T100000Z\nEND:VTODO\nEND:VCALENDAR"
        );
    }

    #[test]
    fn patch_changes_the_master_only() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t1\r\nRECURRENCE-ID:20261215T090000Z\r\nEND:VTODO\r\n\
                   BEGIN:VTODO\r\nUID:t1\r\nRRULE:FREQ=WEEKLY\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let got = patch_vtodo(ics, &[(EXCLUDE, Some("TRUE"))], now()).unwrap();
        assert_eq!(
            got,
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t1\r\nRECURRENCE-ID:20261215T090000Z\r\nEND:VTODO\r\n\
             BEGIN:VTODO\r\nUID:t1\r\nRRULE:FREQ=WEEKLY\r\nX-RECUPERO-EXCLUDE:TRUE\r\n\
             LAST-MODIFIED:20261212T100000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        );
        let task = parse_task("/t.ics", None, &got).unwrap().unwrap();
        assert!(task.controls.excluded());
    }

    #[test]
    fn patch_folds_long_lines() {
        let long = "a".repeat(100);
        let got = patch_vtodo(&todo(""), &[(CONTEXT, Some(&long))], now()).unwrap();
        assert!(got.lines().all(|l| l.len() <= 76), "{got}");
        let task = parse_task("/t.ics", None, &got).unwrap().unwrap();
        assert_eq!(task.controls.context.as_deref(), Some(long.as_str()));
    }

    #[test]
    fn patch_refuses_other_properties_and_broken_objects() {
        let ics = todo("");
        for (name, value) in [
            ("SUMMARY", Some("x")),
            ("X-RECUPERO-", Some("x")),
            ("X-RECUPERO-A:B", Some("x")),
            (CONTEXT, Some("a\r\nSUMMARY:evil")),
        ] {
            assert!(
                patch_vtodo(&ics, &[(name, value)], now()).is_err(),
                "{name}"
            );
        }
        let no_todo = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:e\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(patch_vtodo(no_todo, &[(EXCLUDE, Some("TRUE"))], now()).is_err());
        let unbalanced = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t\r\nEND:VCALENDAR\r\n";
        assert!(patch_vtodo(unbalanced, &[(EXCLUDE, Some("TRUE"))], now()).is_err());
    }
}
