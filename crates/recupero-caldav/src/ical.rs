//! Just enough of iCalendar (RFC 5545) to read to-dos and events.

use std::fmt;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, civil};

use crate::color::css_color;
use crate::controls::controls;
use crate::event::{Event, EventStatus};
use crate::task::{DateValue, Estimate, EstimateSource, Task, TaskStatus};

/// Why a calendar object could not be read as a task or event. The
/// message names the property or line number and the kind of problem,
/// never content of the object, so it can go into logs and `status.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(String);

impl ParseError {
    /// An object that could not be read for another reason than its
    /// content, such as the server failing on it.
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

fn error(message: impl Into<String>) -> ParseError {
    ParseError(message.into())
}

/// One content line: `NAME;PARAM=VALUE:value`.
pub(crate) struct Property {
    pub(crate) name: String,
    pub(crate) params: Vec<(String, String)>,
    pub(crate) value: String,
}

impl Property {
    /// A property with only a name, to read a value with no parameters.
    pub(crate) fn bare(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            params: Vec::new(),
            value: String::new(),
        }
    }

    pub(crate) fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Reads the to-do in one calendar object (the text of a `.ics` resource).
///
/// Returns `Ok(None)` if the object holds no `VTODO`. Of a recurring to-do
/// only the master is read; overrides (`RECURRENCE-ID`) are ignored. `href`
/// and `etag` are stored in the task as given.
pub fn parse_task(href: &str, etag: Option<&str>, ics: &str) -> Result<Option<Task>, ParseError> {
    let Some(props) = master_vtodo(ics)? else {
        return Ok(None);
    };
    let first = |name: &str| props.iter().find(|p| p.name == name);

    let uid = first("UID")
        .map(|p| p.value.trim())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| error("VTODO without UID"))?
        .to_owned();
    let at = |name: &str| -> Result<Option<DateValue>, ParseError> {
        first(name)
            .map(|p| date_value(p).map_err(|e| error(format!("{name}: {e}"))))
            .transpose()
    };

    let status = match first("STATUS").map(|p| p.value.trim().to_ascii_uppercase()) {
        Some(s) if s == "IN-PROCESS" => TaskStatus::InProcess,
        Some(s) if s == "COMPLETED" => TaskStatus::Completed,
        Some(s) if s == "CANCELLED" => TaskStatus::Cancelled,
        _ => TaskStatus::NeedsAction,
    };
    let completed = match at("COMPLETED")? {
        Some(DateValue::Instant(t)) => Some(t),
        // RFC 5545 requires UTC; read other forms as UTC rather than fail.
        Some(DateValue::Floating(dt)) => TimeZone::UTC.to_timestamp(dt).ok(),
        Some(DateValue::Date(d)) => TimeZone::UTC
            .to_timestamp(d.to_datetime(civil::Time::midnight()))
            .ok(),
        None => None,
    };

    let estimate = estimate(
        first("X-ESTIMATED-DURATION"),
        EstimateSource::EstimatedDuration,
    )
    .or_else(|| estimate(first("DURATION"), EstimateSource::Duration));

    let (due, start) = (at("DUE")?, at("DTSTART")?);
    let run = props
        .iter()
        .any(|p| p.name == "RRULE" || p.name == "RDATE")
        .then(|| format!("{}/{}", run_date(start), run_date(due)));

    Ok(Some(Task {
        uid,
        href: href.to_owned(),
        etag: etag.map(str::to_owned),
        summary: first("SUMMARY")
            .map(|p| p.value.clone())
            .filter(|s| !s.is_empty()),
        description: first("DESCRIPTION")
            .map(|p| p.value.clone())
            .filter(|s| !s.trim().is_empty()),
        location: first("LOCATION")
            .map(|p| p.value.trim().to_owned())
            .filter(|s| !s.is_empty()),
        geo: geo(first("GEO")),
        // Read as `UID` is, escapes and all, so that the two compare. The
        // ledger and the blocks know a to-do by the `UID` as written.
        parent: props
            .iter()
            .filter(|p| p.name == "RELATED-TO")
            .filter(|p| {
                p.param("RELTYPE")
                    .is_none_or(|r| r.eq_ignore_ascii_case("PARENT"))
            })
            .map(|p| p.value.trim().to_owned())
            .find(|v| !v.is_empty()),
        due,
        start,
        run,
        priority: first("PRIORITY")
            .and_then(|p| p.value.trim().parse::<u8>().ok())
            .filter(|p| (1..=9).contains(p)),
        status,
        completed,
        percent_complete: first("PERCENT-COMPLETE")
            .and_then(|p| p.value.trim().parse::<u8>().ok())
            .filter(|p| *p <= 100),
        estimate,
        categories: categories(&props),
        color: first("COLOR").and_then(|p| css_color(&p.value)),
        list_color: None,
        controls: controls(&props),
    }))
}

/// Reads the events in one calendar object (the text of a `.ics`
/// resource): every `VEVENT` directly inside `VCALENDAR`, in order.
///
/// Each `VEVENT` becomes one [`Event`], overrides (`RECURRENCE-ID`)
/// included: with server-side expansion (`CALDAV:expand`) every occurrence
/// is a `VEVENT` with a `RECURRENCE-ID`, the first one too. `href` is
/// stored in the events as given.
pub fn parse_events(href: &str, ics: &str) -> Result<Vec<Event>, ParseError> {
    components(ics, "VEVENT")?
        .iter()
        .map(|props| event(href, props))
        .collect()
}

pub(crate) fn event(href: &str, props: &[Property]) -> Result<Event, ParseError> {
    let first = |name: &str| props.iter().find(|p| p.name == name);
    let uid = first("UID")
        .map(|p| p.value.trim())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| error("VEVENT without UID"))?
        .to_owned();
    let at = |name: &str| -> Result<Option<DateValue>, ParseError> {
        first(name)
            .map(|p| date_value(p).map_err(|e| error(format!("{name}: {e}"))))
            .transpose()
    };
    let start = at("DTSTART")?.ok_or_else(|| error("VEVENT without DTSTART"))?;
    let end = at("DTEND")?;
    let status = match first("STATUS").map(|p| p.value.trim().to_ascii_uppercase()) {
        Some(s) if s == "TENTATIVE" => EventStatus::Tentative,
        Some(s) if s == "CANCELLED" => EventStatus::Cancelled,
        _ => EventStatus::Confirmed,
    };
    Ok(Event {
        href: href.to_owned(),
        start,
        // RFC 5545 allows only one of the two; DTEND wins.
        duration: if end.is_none() {
            first("DURATION").and_then(|p| parse_duration(p.value.trim()))
        } else {
            None
        },
        end,
        transparent: first("TRANSP")
            .is_some_and(|p| p.value.trim().eq_ignore_ascii_case("TRANSPARENT")),
        status,
        categories: categories(props),
        recupero_task: first("X-RECUPERO-RELATED-TO")
            .map(|p| unescape_text(p.value.trim()))
            .filter(|v| !v.is_empty()),
        recupero_hash: first("X-RECUPERO-HASH")
            .map(|p| p.value.trim().to_owned())
            .filter(|v| !v.is_empty()),
        recupero_item: first("X-RECUPERO-ITEM")
            .map(|p| unescape_text(p.value.trim()))
            .filter(|v| !v.is_empty()),
        recupero_travel: first("X-RECUPERO-TRAVEL")
            .map(|p| unescape_text(p.value.trim()))
            .filter(|v| !v.is_empty()),
        summary: first("SUMMARY").map(|p| p.value.clone()),
        description: first("DESCRIPTION").map(|p| p.value.clone()),
        location: first("LOCATION").map(|p| p.value.clone()),
        geo: geo(first("GEO")),
        color: first("COLOR")
            .map(|p| p.value.trim().to_owned())
            .filter(|v| !v.is_empty()),
        recurring: props.iter().any(|p| p.name == "RRULE" || p.name == "RDATE"),
        etag: None,
        uid,
    })
}

/// A `GEO` value, trimmed; `None` if empty.
fn geo(property: Option<&Property>) -> Option<String> {
    property
        .map(|p| p.value.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// A date of [`Task::run`]. The same moment written differently, say in
/// another time zone, is the same text.
fn run_date(date: Option<DateValue>) -> String {
    match date {
        Some(DateValue::Date(date)) => date.to_string(),
        Some(DateValue::Floating(time)) => time.to_string(),
        Some(DateValue::Instant(time)) => time.to_string(),
        None => String::new(),
    }
}

/// A usable estimate: a positive duration. Anything else is ignored.
fn estimate(property: Option<&Property>, source: EstimateSource) -> Option<Estimate> {
    let duration = parse_duration(property?.value.trim())?;
    duration
        .is_positive()
        .then_some(Estimate { duration, source })
}

/// The properties of the first `VTODO` without `RECURRENCE-ID`, without
/// those of nested components such as `VALARM`.
fn master_vtodo(ics: &str) -> Result<Option<Vec<Property>>, ParseError> {
    Ok(components(ics, "VTODO")?
        .into_iter()
        .find(|props| !props.iter().any(|p| p.name == "RECURRENCE-ID")))
}

/// The properties of every `component` (an upper-case name such as
/// `VEVENT`) directly inside `VCALENDAR`, in order, each without those of
/// nested components such as `VALARM`. Fails if the data ends inside one: it
/// was cut off, and is not an object without any.
pub(crate) fn components(ics: &str, component: &str) -> Result<Vec<Vec<Property>>, ParseError> {
    let mut stack: Vec<String> = Vec::new();
    let mut found = Vec::new();
    let mut current: Option<Vec<Property>> = None;
    for (number, line) in unfold(ics).iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let property =
            content_line(line).map_err(|e| error(format!("line {}: {e}", number + 1)))?;
        match property.name.as_str() {
            "BEGIN" => {
                let name = property.value.trim().to_ascii_uppercase();
                if name == component && stack.last().is_some_and(|c| c == "VCALENDAR") {
                    current = Some(Vec::new());
                }
                stack.push(name);
            }
            "END" => {
                let name = property.value.trim().to_ascii_uppercase();
                if stack.pop().as_deref() != Some(name.as_str()) {
                    return Err(error("unbalanced BEGIN/END"));
                }
                if name == component
                    && stack.last().is_some_and(|c| c == "VCALENDAR")
                    && let Some(props) = current.take()
                {
                    found.push(props);
                }
            }
            _ => {
                if stack.last().is_some_and(|c| c == component)
                    && let Some(props) = current.as_mut()
                {
                    props.push(property);
                }
            }
        }
    }
    if current.is_some() {
        return Err(error(format!("ends inside a {component}")));
    }
    Ok(found)
}

/// `CATEGORIES` of a component: the values of all its `CATEGORIES`
/// properties, trimmed, without empty ones and without repeats that differ
/// only in case (the first spelling wins), in order.
fn categories(props: &[Property]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for property in props.iter().filter(|p| p.name == "CATEGORIES") {
        for raw in split_unescaped(&property.value, ',') {
            let category = unescape_text(raw);
            let category = category.trim();
            let key = category.to_lowercase();
            if !category.is_empty() && !out.iter().any(|c| c.to_lowercase() == key) {
                out.push(category.to_owned());
            }
        }
    }
    out
}

/// Splits a list of TEXT values at separators that are not escaped with a
/// backslash. The parts are still escaped.
fn split_unescaped(s: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut escaped = false;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == separator {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Splits into logical lines: a line break followed by a space or tab
/// continues the previous line (RFC 5545, 3.1). Accepts CRLF and LF.
fn unfold(ics: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in ics.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = raw.strip_prefix([' ', '\t'])
            && let Some(last) = lines.last_mut()
        {
            last.push_str(rest);
        } else {
            lines.push(raw.to_owned());
        }
    }
    lines
}

pub(crate) fn content_line(line: &str) -> Result<Property, ParseError> {
    // The value starts at the first colon that is not inside a quoted
    // parameter value.
    let mut in_quotes = false;
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon.ok_or_else(|| error("no ':' after the property name"))?;
    let (head, raw_value) = (&line[..colon], &line[colon + 1..]);

    let mut parts = split_unquoted(head, ';').into_iter();
    let name = parts.next().unwrap_or_default().trim().to_ascii_uppercase();
    if name.is_empty() {
        return Err(error("no property name"));
    }
    let params = parts
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((
                k.trim().to_ascii_uppercase(),
                v.trim_matches('"').to_owned(),
            ))
        })
        .collect();
    let value = if matches!(
        name.as_str(),
        "SUMMARY" | "DESCRIPTION" | "LOCATION" | "COMMENT"
    ) {
        unescape_text(raw_value)
    } else {
        raw_value.to_owned()
    };
    Ok(Property {
        name,
        params,
        value,
    })
}

fn split_unquoted(s: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if c == '"' {
            in_quotes = !in_quotes;
        } else if c == separator && !in_quotes {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Undoes the escapes of TEXT values (RFC 5545, 3.3.11).
fn unescape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn date_value(property: &Property) -> Result<DateValue, String> {
    let value = property.value.trim();
    let is_date = property
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || (value.len() == 8 && !value.contains('T'));
    if is_date {
        return parse_date(value).map(DateValue::Date);
    }

    let (local, utc) = match value.strip_suffix(['Z', 'z']) {
        Some(local) => (local, true),
        None => (value, false),
    };
    let (date, time) = local
        .split_once(['T', 't'])
        .ok_or_else(|| "not a date-time".to_owned())?;
    let datetime = parse_date(date)?.to_datetime(parse_time(time)?);
    let tz = if utc {
        Some(TimeZone::UTC)
    } else {
        property.param("TZID").and_then(time_zone)
    };
    match tz {
        // In a gap or fold of a time zone transition this picks the
        // "compatible" reading, as RFC 5545 asks.
        Some(tz) => tz
            .to_timestamp(datetime)
            .map(DateValue::Instant)
            .map_err(|_| "time zone conversion failed".to_owned()),
        // Without a TZID, or with one that is not an IANA name (for
        // example a custom VTIMEZONE), the best reading is local time.
        None => Ok(DateValue::Floating(datetime)),
    }
}

/// Looks up a `TZID`. Besides IANA names this accepts the old Mozilla form
/// `/mozilla.org/20050126_1/Europe/Berlin`.
pub(crate) fn time_zone(tzid: &str) -> Option<TimeZone> {
    let tzid = tzid.trim();
    if let Ok(tz) = TimeZone::get(tzid.trim_start_matches('/')) {
        return Some(tz);
    }
    let mut parts: Vec<&str> = tzid.split('/').collect();
    while parts.len() > 1 {
        parts.remove(0);
        if let Ok(tz) = TimeZone::get(&parts.join("/")) {
            return Some(tz);
        }
    }
    None
}

fn digits(s: &str, what: &str) -> Result<i16, String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid {what}"));
    }
    s.parse().map_err(|_| format!("invalid {what}"))
}

pub(crate) fn parse_date(s: &str) -> Result<civil::Date, String> {
    if s.len() != 8 || !s.is_ascii() {
        return Err("invalid date".to_owned());
    }
    let year = digits(&s[0..4], "year")?;
    let month = i8::try_from(digits(&s[4..6], "month")?).map_err(|_| "invalid date".to_owned())?;
    let day = i8::try_from(digits(&s[6..8], "day")?).map_err(|_| "invalid date".to_owned())?;
    civil::Date::new(year, month, day).map_err(|_| "invalid date".to_owned())
}

pub(crate) fn parse_time(s: &str) -> Result<civil::Time, String> {
    if s.len() != 6 || !s.is_ascii() {
        return Err("invalid time".to_owned());
    }
    let part = |range: std::ops::Range<usize>| -> Result<i8, String> {
        i8::try_from(digits(&s[range], "time")?).map_err(|_| "invalid time".to_owned())
    };
    // A leap second (60) is read as 59.
    civil::Time::new(part(0..2)?, part(2..4)?, part(4..6)?.min(59), 0)
        .map_err(|_| "invalid time".to_owned())
}

/// Parses an iCalendar duration (RFC 5545, 3.3.6) such as `PT2H`, `P1D`,
/// `P1W` or `-PT15M`. A day counts as 24 hours. Returns `None` if the text is
/// not a duration.
#[must_use]
pub fn parse_duration(s: &str) -> Option<SignedDuration> {
    let (negative, rest) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let rest = rest.strip_prefix(['P', 'p'])?;
    let mut seconds: i64 = 0;
    let mut number = String::new();
    let mut in_time = false;
    let mut seen_unit = false;
    for c in rest.chars() {
        match c.to_ascii_uppercase() {
            '0'..='9' => number.push(c),
            'T' if !in_time && number.is_empty() => in_time = true,
            unit @ ('W' | 'D' | 'H' | 'M' | 'S') => {
                let n: i64 = number.parse().ok()?;
                number.clear();
                let factor = match (unit, in_time) {
                    ('W', false) => 7 * 86_400,
                    ('D', false) => 86_400,
                    ('H', true) => 3_600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                seconds = seconds.checked_add(n.checked_mul(factor)?)?;
                seen_unit = true;
            }
            _ => return None,
        }
    }
    if !number.is_empty() || !seen_unit {
        return None;
    }
    Some(SignedDuration::from_secs(if negative {
        -seconds
    } else {
        seconds
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(ics: &str) -> Task {
        parse_task("/t.ics", Some("\"1\""), ics).unwrap().unwrap()
    }

    fn wrap(body: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\n{body}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn reads_colors_as_css_names() {
        assert_eq!(
            task(&wrap("UID:a\r\nCOLOR:Turquoise")).color.as_deref(),
            Some("turquoise")
        );
        assert_eq!(
            task(&wrap("UID:a\r\nCOLOR:#ff0000")).color.as_deref(),
            Some("red")
        );
        assert_eq!(task(&wrap("UID:a\r\nCOLOR:not a color")).color, None);
        let plain = task(&wrap("UID:a"));
        assert_eq!((plain.color, plain.list_color), (None, None));
    }

    #[test]
    fn durations() {
        let h = |n| SignedDuration::from_hours(n);
        assert_eq!(parse_duration("PT2H"), Some(h(2)));
        assert_eq!(parse_duration("PT45M"), Some(SignedDuration::from_mins(45)));
        assert_eq!(parse_duration("P1D"), Some(h(24)));
        assert_eq!(parse_duration("P1W"), Some(h(168)));
        assert_eq!(
            parse_duration("P1DT1H30M"),
            Some(SignedDuration::from_mins(25 * 60 + 30))
        );
        assert_eq!(
            parse_duration("-PT15M"),
            Some(SignedDuration::from_mins(-15))
        );
        for bad in ["", "P", "PT", "2H", "PT2", "P2H", "PT1D", "PTT1H", "P1.5H"] {
            assert_eq!(parse_duration(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_repeating_to_do_names_its_run_by_its_dates() {
        let run = |lines: &str| {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:a\r\n{lines}END:VTODO\r\nEND:VCALENDAR\r\n"
            );
            parse_task("/a.ics", None, &ics).unwrap().unwrap().run
        };
        let weekly = "DTSTART:20270104T080000Z\r\nDUE;VALUE=DATE:20270108\r\nRRULE:FREQ=WEEKLY\r\n";
        assert_eq!(
            run(weekly).as_deref(),
            Some("2027-01-04T08:00:00Z/2027-01-08")
        );
        // The same moment in another time zone is the same run.
        let zoned = weekly.replace(
            "DTSTART:20270104T080000Z",
            "DTSTART;TZID=Europe/Berlin:20270104T090000",
        );
        assert_eq!(run(&zoned), run(weekly));
        assert_eq!(run("RDATE:20270111T080000Z\r\n").as_deref(), Some("/"));
        assert_eq!(run("DUE:20270108T180000Z\r\n"), None);
    }

    #[test]
    fn a_uid_with_an_escape_stays_the_key_its_blocks_are_known_by() {
        let uid = r"a\,b\;c\\d";
        let todo = task(&wrap(&format!("UID:{uid}")));
        assert_eq!(todo.uid, uid);
        let start = "2027-01-04T09:00:00Z".parse().unwrap();
        let ics = crate::block_ics(&crate::BlockEvent {
            uid: "recupero-1",
            task_uid: &todo.uid,
            item: None,
            travel: None,
            summary: "Block",
            description: None,
            color: None,
            start,
            end: start,
            sequence: 0,
            stamp: start,
            hash: "abc",
        });
        let events = parse_events("/b.ics", &ics).unwrap();
        assert_eq!(events[0].recupero_task.as_deref(), Some(uid));
    }

    #[test]
    fn reads_description_and_parent() {
        let t = task(&wrap(
            "UID:a\r\nDESCRIPTION:Steps:\\n- [ ] One\\n- [x] Two\r\n\
             RELATED-TO;RELTYPE=CHILD:c\r\nRELATED-TO:p\\,1",
        ));
        assert_eq!(
            t.description.as_deref(),
            Some("Steps:\n- [ ] One\n- [x] Two")
        );
        assert_eq!(t.parent.as_deref(), Some("p\\,1"));
        assert_eq!(t.checklist().len(), 2);
        let t = task(&wrap(
            "UID:a\r\nDESCRIPTION: \r\nRELATED-TO;RELTYPE=SIBLING:s",
        ));
        assert_eq!((t.description, t.parent), (None, None));
        let t = task(&wrap("UID:a\r\nLOCATION: Post office \r\nGEO:52.5;13.4"));
        assert_eq!(t.location.as_deref(), Some("Post office"));
        assert_eq!(t.geo.as_deref(), Some("52.5;13.4"));
    }

    #[test]
    fn data_cut_off_inside_a_component_is_an_error() {
        let whole = wrap("UID:a\r\nSUMMARY:x");
        let cut = &whole[..whole.find("END:VTODO").unwrap()];
        let error = parse_task("/a.ics", None, cut).unwrap_err();
        assert!(error.to_string().contains("ends inside a VTODO"), "{error}");
        // What was read completely counts, and so does an object without any.
        let cut = whole.strip_suffix("END:VCALENDAR\r\n").unwrap_or(&whole);
        assert!(parse_task("/a.ics", None, cut).unwrap().is_some());
        assert_eq!(parse_events("/a.ics", &whole).unwrap(), []);
    }

    #[test]
    fn unfolds_and_unescapes() {
        let t = task(&wrap(
            "UID:a\r\nSUMMARY:Call\\, then\r\n  write\\nnotes\\; done",
        ));
        assert_eq!(t.summary.as_deref(), Some("Call, then write\nnotes; done"));
    }

    #[test]
    fn reads_time_zones() {
        let t = task(&wrap(
            "UID:a\r\nDUE;TZID=Europe/Berlin:20270104T090000\r\nDTSTART;TZID=\"/mozilla.org/20050126_1/Europe/Berlin\":20270104T080000",
        ));
        assert_eq!(
            t.due,
            Some(DateValue::Instant("2027-01-04T08:00:00Z".parse().unwrap()))
        );
        assert_eq!(
            t.start,
            Some(DateValue::Instant("2027-01-04T07:00:00Z".parse().unwrap()))
        );

        let t = task(&wrap(
            "UID:a\r\nDUE;TZID=W. Europe Standard Time:20270104T090000",
        ));
        assert_eq!(
            t.due,
            Some(DateValue::Floating(civil::date(2027, 1, 4).at(9, 0, 0, 0)))
        );
    }

    #[test]
    fn ignores_alarms_and_overrides() {
        let ics = "BEGIN:VCALENDAR\r\n\
            BEGIN:VTODO\r\nUID:a\r\nRECURRENCE-ID:20270105T090000Z\r\nSUMMARY:Override\r\nEND:VTODO\r\n\
            BEGIN:VTODO\r\nUID:a\r\nSUMMARY:Master\r\n\
            BEGIN:VALARM\r\nACTION:DISPLAY\r\nDURATION:PT5M\r\nSUMMARY:Alarm\r\nEND:VALARM\r\n\
            END:VTODO\r\nEND:VCALENDAR\r\n";
        let t = task(ics);
        assert_eq!(t.summary.as_deref(), Some("Master"));
        assert_eq!(t.estimate, None);
    }

    #[test]
    fn explicit_estimate_wins_over_duration() {
        let t = task(&wrap(
            "UID:a\r\nDTSTART:20270104T090000Z\r\nDURATION:P5D\r\nX-ESTIMATED-DURATION:PT1H",
        ));
        assert_eq!(
            t.estimate,
            Some(Estimate {
                duration: SignedDuration::from_hours(1),
                source: EstimateSource::EstimatedDuration
            })
        );
        let t = task(&wrap("UID:a\r\nX-ESTIMATED-DURATION:-PT1H"));
        assert_eq!(t.estimate, None);
    }

    /// RFC 5545 does not allow DUE with DURATION in a to-do, but clients
    /// write it: both are kept, DURATION as the estimate.
    #[test]
    fn due_with_duration_is_read_both() {
        let t = task(&wrap("UID:a\r\nDUE:20270110T170000Z\r\nDURATION:PT2H"));
        assert!(t.due.is_some());
        assert_eq!(
            t.estimate,
            Some(Estimate {
                duration: SignedDuration::from_hours(2),
                source: EstimateSource::Duration
            })
        );
    }

    #[test]
    fn errors_never_contain_content() {
        let secret = "Arzttermin Dr. Example";
        let cases = [
            wrap(&format!("UID:a\r\nDUE:{secret}")),
            wrap(&format!(
                "UID:a\r\nDTSTART;TZID=Europe/Berlin:2027{secret}T090000"
            )),
            wrap(&format!("UID:a\r\n{secret}")),
            wrap(&format!("UID:a\r\n;{secret}:x")),
            format!("BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:a\r\nEND:{secret}\r\n"),
        ];
        for ics in cases {
            let error = parse_task("/x", None, &ics).unwrap_err().to_string();
            assert!(!error.contains("Arzt"), "{error}");
        }
        let error = parse_task("/x", None, &wrap("UID:a\r\nDUE:soon")).unwrap_err();
        assert_eq!(error.to_string(), "DUE: not a date-time");
        let error = parse_task("/x", None, &wrap("UID:a\r\nno colon")).unwrap_err();
        assert_eq!(error.to_string(), "line 5: no ':' after the property name");
    }

    #[test]
    fn rejects_broken_objects() {
        assert!(parse_task("/x", None, &wrap("SUMMARY:no uid")).is_err());
        assert!(parse_task("/x", None, &wrap("UID:a\r\nDUE:2027-01-04")).is_err());
        assert!(
            parse_task(
                "/x",
                None,
                "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nEND:VCALENDAR"
            )
            .is_err()
        );
        assert_eq!(
            parse_task(
                "/x",
                None,
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:e\r\nEND:VEVENT\r\nEND:VCALENDAR"
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn priority_and_status_edge_cases() {
        let t = task(&wrap("UID:a\r\nPRIORITY:0\r\nSTATUS:cancelled"));
        assert_eq!(t.priority, None);
        assert_eq!(t.status, TaskStatus::Cancelled);
        assert!(!t.is_open());
        let t = task(&wrap("UID:a\r\nPRIORITY:12\r\nSTATUS:WHATEVER"));
        assert_eq!(t.priority, None);
        assert_eq!(t.status, TaskStatus::NeedsAction);
        assert!(t.is_open());
        assert_eq!(t.href, "/t.ics");
        assert_eq!(t.etag.as_deref(), Some("\"1\""));
        assert_eq!(t.categories, Vec::<String>::new());
    }

    #[test]
    fn reads_categories() {
        let t = task(&wrap(
            "UID:a\r\nCATEGORIES:Work, deep work ,,Calls\\, short\r\nCATEGORIES;LANGUAGE=en:work\r\n\
             CATEGORIES:A\\;B,Back\\\\slash,Two\\nlines, Deep Work,ÄRGER,ärger",
        ));
        assert_eq!(
            t.categories,
            [
                "Work",
                "deep work",
                "Calls, short",
                "A;B",
                "Back\\slash",
                "Two\nlines",
                "ÄRGER"
            ]
        );
    }

    fn calendar(events: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n")
    }

    fn one_event(body: &str) -> Event {
        let mut events = parse_events(
            "/e.ics",
            &calendar(&format!("BEGIN:VEVENT\r\n{body}\r\nEND:VEVENT\r\n")),
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").unwrap()
    }

    fn ts(s: &str) -> jiff::Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn reads_event_fields() {
        let e = one_event(
            "UID:e1\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\nSUMMARY:x\r\n\
             CATEGORIES:Focus,focus",
        );
        assert_eq!(e.uid, "e1");
        assert_eq!(e.href, "/e.ics");
        assert_eq!(e.start, DateValue::Instant(ts("2027-01-05T09:00:00Z")));
        assert_eq!(e.duration, None);
        assert!(!e.transparent);
        assert_eq!(e.status, EventStatus::Confirmed);
        assert_eq!(e.categories, ["Focus"]);
        assert_eq!(e.recupero_task, None);
        assert!(!e.recurring);
        assert_eq!(
            e.span(&berlin()),
            Some((ts("2027-01-05T09:00:00Z"), ts("2027-01-05T10:00:00Z")))
        );

        let e = one_event(
            "UID:e2\r\nDTSTART:20270105T090000Z\r\nTRANSP:transparent\r\nSTATUS:CANCELLED\r\n\
             X-RECUPERO-RELATED-TO:task-1",
        );
        assert!(e.transparent);
        assert_eq!(e.status, EventStatus::Cancelled);
        assert_eq!(e.recupero_task.as_deref(), Some("task-1"));
        let e =
            one_event("UID:e3\r\nDTSTART:20270105T090000Z\r\nTRANSP:OPAQUE\r\nSTATUS:tentative");
        assert!(!e.transparent);
        assert_eq!(e.status, EventStatus::Tentative);
        let e = one_event("UID:e4\r\nDTSTART:20270105T090000Z\r\nSTATUS:FOO");
        assert_eq!(e.status, EventStatus::Confirmed);
        assert_eq!((e.location, e.geo), (None, None));
        let e = one_event(
            "UID:e5\r\nDTSTART:20270105T090000Z\r\nLOCATION:Musterstraße 1\\, Berlin\r\n\
             GEO: 52.520008;13.404954 ",
        );
        assert_eq!(e.location.as_deref(), Some("Musterstraße 1, Berlin"));
        assert_eq!(e.geo.as_deref(), Some("52.520008;13.404954"));
    }

    #[test]
    fn event_ends() {
        let tz = berlin();
        // DTEND wins over DURATION.
        let e = one_event(
            "UID:a\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T093000Z\r\nDURATION:PT2H",
        );
        assert_eq!(e.duration, None);
        assert_eq!(e.span(&tz).unwrap().1, ts("2027-01-05T09:30:00Z"));
        let e = one_event("UID:a\r\nDTSTART:20270105T090000Z\r\nDURATION:PT2H");
        assert_eq!(e.end, None);
        assert_eq!(e.duration, Some(SignedDuration::from_hours(2)));
        assert_eq!(e.span(&tz).unwrap().1, ts("2027-01-05T11:00:00Z"));
        // No end and no duration: a date-time event takes no time.
        let e = one_event("UID:a\r\nDTSTART:20270105T090000Z");
        assert_eq!(e.span(&tz), None);
        // End before start.
        let e = one_event("UID:a\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T080000Z");
        assert_eq!(e.span(&tz), None);
        let e = one_event("UID:a\r\nDTSTART:20270105T090000Z\r\nDURATION:-PT1H");
        assert_eq!(e.span(&tz), None);
    }

    #[test]
    fn all_day_events() {
        let tz = berlin();
        // One day without DTEND, on the day the clocks go forward.
        let e = one_event("UID:a\r\nDTSTART;VALUE=DATE:20270328");
        assert_eq!(e.start, DateValue::Date(civil::date(2027, 3, 28)));
        assert_eq!(
            e.span(&tz),
            Some((ts("2027-03-27T23:00:00Z"), ts("2027-03-28T22:00:00Z")))
        );
        // Several days.
        let e = one_event("UID:a\r\nDTSTART;VALUE=DATE:20270405\r\nDTEND;VALUE=DATE:20270409");
        assert_eq!(
            e.span(&tz),
            Some((ts("2027-04-04T22:00:00Z"), ts("2027-04-08T22:00:00Z")))
        );
        assert_eq!(
            e.span(&TimeZone::UTC),
            Some((ts("2027-04-05T00:00:00Z"), ts("2027-04-09T00:00:00Z")))
        );
        let e = one_event("UID:a\r\nDTSTART;VALUE=DATE:20270405\r\nDURATION:P2D");
        assert_eq!(e.span(&tz).unwrap().1, ts("2027-04-06T22:00:00Z"));
    }

    #[test]
    fn floating_and_zoned_events() {
        let tz = berlin();
        let e = one_event("UID:a\r\nDTSTART:20270105T090000\r\nDTEND:20270105T100000");
        assert_eq!(
            e.start,
            DateValue::Floating(civil::date(2027, 1, 5).at(9, 0, 0, 0))
        );
        assert_eq!(
            e.span(&tz),
            Some((ts("2027-01-05T08:00:00Z"), ts("2027-01-05T09:00:00Z")))
        );
        let e = one_event(
            "UID:a\r\nDTSTART;TZID=Europe/Berlin:20270330T140000\r\nDTEND;TZID=Europe/Berlin:20270330T143000",
        );
        assert_eq!(e.start, DateValue::Instant(ts("2027-03-30T12:00:00Z")));
        assert_eq!(
            e.span(&TimeZone::UTC),
            Some((ts("2027-03-30T12:00:00Z"), ts("2027-03-30T12:30:00Z")))
        );
    }

    #[test]
    fn reads_expanded_occurrences() {
        // As sabre/dav answers with CALDAV:expand: every occurrence carries
        // a RECURRENCE-ID, the first one too, and none an RRULE.
        let ics = calendar(
            "BEGIN:VEVENT\r\nUID:probe-weekly\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\n\
             SUMMARY:Weekly\r\nRECURRENCE-ID:20270105T090000Z\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nDTSTART:20000101T000000Z\r\nEND:VALARM\r\n\
             END:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:probe-weekly\r\nRECURRENCE-ID:20270119T090000Z\r\nDTSTART:20270119T140000Z\r\n\
             DTEND:20270119T150000Z\r\nSUMMARY:Weekly (moved)\r\nEND:VEVENT\r\n",
        );
        let events = parse_events("/w.ics", &ics).unwrap();
        assert_eq!(events.len(), 2);
        assert!(
            events
                .iter()
                .all(|e| e.uid == "probe-weekly" && !e.recurring)
        );
        assert_eq!(
            events[0].start,
            DateValue::Instant(ts("2027-01-05T09:00:00Z"))
        );
        assert_eq!(
            events[1].span(&TimeZone::UTC),
            Some((ts("2027-01-19T14:00:00Z"), ts("2027-01-19T15:00:00Z")))
        );
    }

    #[test]
    fn marks_unexpanded_recurrences() {
        let ics = "BEGIN:VCALENDAR\r\n\
            BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\nDTSTART:19701025T030000\r\n\
            RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
            BEGIN:VEVENT\r\nUID:r\r\nDTSTART;TZID=Europe/Berlin:20270105T090000\r\nDURATION:PT30M\r\n\
            RRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:d\r\nDTSTART;VALUE=DATE:20270105\r\nRDATE;VALUE=DATE:20270110\r\nEND:VEVENT\r\n\
            BEGIN:VTODO\r\nUID:t\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let events = parse_events("/r.ics", ics).unwrap();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| e.recurring));
        assert_eq!(
            events[0].start,
            DateValue::Instant(ts("2027-01-05T08:00:00Z"))
        );
    }

    #[test]
    fn rejects_broken_events() {
        let parse = |body: &str| {
            parse_events(
                "/x",
                &calendar(&format!("BEGIN:VEVENT\r\n{body}\r\nEND:VEVENT\r\n")),
            )
        };
        assert!(parse("UID:a").is_err());
        assert!(parse("DTSTART:20270105T090000Z").is_err());
        assert!(parse("UID:a\r\nDTSTART:20270105T090000Z\r\nDTEND:tomorrow").is_err());
        assert_eq!(parse_events("/x", &wrap("UID:a")).unwrap(), []);
    }
}
