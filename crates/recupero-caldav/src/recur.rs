//! Expands recurring events (`RRULE`, `RDATE`, `EXDATE` and overrides by
//! `RECURRENCE-ID`) for calendars the server cannot expand them in.
//!
//! The occurrences are computed in the event's own local time, as RFC 5545
//! asks: a weekly meeting at 09:00 Europe/Berlin stays at 09:00 across a
//! change to or from summer time. Floating times and dates stay floating
//! and are placed in the user's time zone later, like any other.
//!
//! Supported: `FREQ` `DAILY`, `WEEKLY`, `MONTHLY` and `YEARLY` with
//! `INTERVAL`, `COUNT`, `UNTIL`, `BYDAY` (with ordinals for monthly and
//! yearly rules), `BYMONTHDAY`, `BYMONTH`, `BYSETPOS` and `WKST`. A rule
//! with anything else (`BYHOUR`, `BYWEEKNO`, `HOURLY` …) is left as it
//! is: the event keeps only its first occurrence and stays marked as
//! [`Event::recurring`].

use jiff::civil::{self, Weekday};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp, ToSpan};

use crate::event::Event;
use crate::ical::{ParseError, Property, components, event, parse_date, parse_time, time_zone};
use crate::task::DateValue;

/// No more occurrences than this are made of one event.
const MAX_OCCURRENCES: usize = 10_000;
/// How far floating times and dates may be from UTC: they are kept if they
/// may fall into the range in any time zone.
const FLOAT_MARGIN: SignedDuration = SignedDuration::from_hours(26);

/// Like [`parse_events`](crate::parse_events), but with recurring events
/// expanded into their occurrences that overlap `from..to`, as a server
/// does for a `calendar-query` with `<c:expand>`. Each occurrence is an
/// event of its own; a moved or changed occurrence (`RECURRENCE-ID`)
/// replaces the one it is about, and `EXDATE`s are left out.
///
/// # Errors
///
/// As `parse_events`, if the object cannot be read.
pub fn parse_events_in(
    href: &str,
    ics: &str,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<Event>, ParseError> {
    let all = components(ics, "VEVENT")?;
    let window = Window { from, to };
    let mut out = Vec::new();
    // Masters first, with the overrides of the same UID.
    for props in &all {
        if props.iter().any(|p| p.name == "RECURRENCE-ID") {
            continue;
        }
        let master = event(href, props)?;
        let overrides: Vec<&Vec<Property>> = all
            .iter()
            .filter(|o| {
                o.iter().any(|p| p.name == "RECURRENCE-ID")
                    && first(o, "UID").is_some_and(|p| p.value.trim() == master.uid)
            })
            .collect();
        match expand(&master, props, &overrides, &window) {
            Some(occurrences) => out.extend(occurrences),
            None => out.push(master),
        }
        for o in overrides {
            let e = event(href, o)?;
            if window.may_overlap(&e) {
                out.push(e);
            }
        }
    }
    // Overrides without their master in this object, as servers send
    // occurrences they expanded themselves.
    for props in &all {
        let uid = first(props, "UID").map(|p| p.value.trim());
        let is_override = props.iter().any(|p| p.name == "RECURRENCE-ID");
        let has_master = all.iter().any(|m| {
            !m.iter().any(|p| p.name == "RECURRENCE-ID")
                && first(m, "UID").map(|p| p.value.trim()) == uid
        });
        if is_override && !has_master {
            out.push(event(href, props)?);
        }
    }
    Ok(out)
}

fn first<'a>(props: &'a [Property], name: &str) -> Option<&'a Property> {
    props.iter().find(|p| p.name == name)
}

struct Window {
    from: Timestamp,
    to: Timestamp,
}

impl Window {
    /// Whether an event may overlap the range: exactly for fixed times,
    /// with a margin for floating ones.
    fn may_overlap(&self, e: &Event) -> bool {
        let Some((start, end)) = e.span(&TimeZone::UTC).or_else(|| {
            let start = utc(e.start)?;
            Some((start, start))
        }) else {
            return true;
        };
        let margin = if matches!(e.start, DateValue::Instant(_)) {
            SignedDuration::ZERO
        } else {
            FLOAT_MARGIN
        };
        let from = self.from.checked_sub(margin).unwrap_or(self.from);
        let to = self.to.checked_add(margin).unwrap_or(self.to);
        end > from && start < to || start == end && start >= from && start < to
    }
}

fn utc(value: DateValue) -> Option<Timestamp> {
    match value {
        DateValue::Instant(t) => Some(t),
        DateValue::Floating(dt) => TimeZone::UTC.to_timestamp(dt).ok(),
        DateValue::Date(d) => TimeZone::UTC
            .to_timestamp(d.to_datetime(civil::Time::midnight()))
            .ok(),
    }
}

/// How a start is to be read: in a time zone (also UTC), floating, or as
/// a date.
#[derive(Clone)]
enum Zone {
    Tz(TimeZone),
    Floating,
    Date,
}

/// A `DTSTART`-like value in its own local time.
#[derive(Clone)]
struct Local {
    at: civil::DateTime,
    zone: Zone,
}

impl Local {
    fn read(property: &Property, value: &str) -> Option<Self> {
        let value = value.trim();
        let is_date = property
            .param("VALUE")
            .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
            || (value.len() == 8 && !value.contains('T'));
        if is_date {
            let date = parse_date(value).ok()?;
            return Some(Self {
                at: date.to_datetime(civil::Time::midnight()),
                zone: Zone::Date,
            });
        }
        let (local, utc) = match value.strip_suffix(['Z', 'z']) {
            Some(local) => (local, true),
            None => (value, false),
        };
        let (date, time) = local.split_once(['T', 't'])?;
        let at = parse_date(date).ok()?.to_datetime(parse_time(time).ok()?);
        let zone = if utc {
            Zone::Tz(TimeZone::UTC)
        } else {
            match property.param("TZID").and_then(time_zone) {
                Some(tz) => Zone::Tz(tz),
                None => Zone::Floating,
            }
        };
        Some(Self { at, zone })
    }

    /// This value's local time read in another zone's terms: a fixed time
    /// becomes the local time of `zone`, if that is a time zone.
    fn in_zone_of(&self, zone: &Zone) -> civil::DateTime {
        match (&self.zone, zone) {
            (Zone::Tz(mine), Zone::Tz(theirs)) => mine
                .to_timestamp(self.at)
                .map_or(self.at, |t| theirs.to_datetime(t)),
            _ => self.at,
        }
    }

    fn value(&self, at: civil::DateTime) -> Option<DateValue> {
        match &self.zone {
            Zone::Tz(tz) => tz.to_timestamp(at).ok().map(DateValue::Instant),
            Zone::Floating => Some(DateValue::Floating(at)),
            Zone::Date => Some(DateValue::Date(at.date())),
        }
    }
}

/// The values of all `name` properties (comma-separated lists too), each
/// read with its own property's parameters.
fn values(props: &[Property], name: &str) -> Vec<Local> {
    props
        .iter()
        .filter(|p| p.name == name)
        .flat_map(|p| {
            p.value
                .split(',')
                // A PERIOD value (start/end or start/duration): its start.
                .filter_map(|v| Local::read(p, v.split('/').next().unwrap_or(v)))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Whether `other` (an `EXDATE` or `RECURRENCE-ID`) names the occurrence
/// at `at` of a series in `zone`. A date names the occurrence on that day.
fn names(other: &Local, at: civil::DateTime, zone: &Zone) -> bool {
    if matches!(other.zone, Zone::Date) && !matches!(zone, Zone::Date) {
        return other.at.date() == at.date();
    }
    other.in_zone_of(zone) == at
}

/// The occurrences of `master` in the window, or `None` if it does not
/// recur or its rule is not supported.
fn expand(
    master: &Event,
    props: &[Property],
    overrides: &[&Vec<Property>],
    window: &Window,
) -> Option<Vec<Event>> {
    if !master.recurring {
        return None;
    }
    let dtstart = first(props, "DTSTART")?;
    let start = Local::read(dtstart, &dtstart.value)?;
    let rules: Vec<&Property> = props.iter().filter(|p| p.name == "RRULE").collect();
    let rule = match rules.as_slice() {
        [] => None,
        [one] => Some(Rule::parse(&one.value, &start)?),
        _ => return None, // more than one RRULE is deprecated and rare
    };
    let length = Length::of(master, props, &start);

    // The end of the window in the event's local time, with room for
    // events that start before it ends.
    let limit = window
        .to
        .checked_add(FLOAT_MARGIN)
        .map_or(civil::DateTime::MAX, |t| match &start.zone {
            Zone::Tz(tz) => tz.to_datetime(t),
            _ => TimeZone::UTC.to_datetime(t),
        });

    let mut starts: Vec<civil::DateTime> = match &rule {
        Some(rule) => rule.occurrences(start.at, limit),
        None => vec![start.at],
    };
    for rdate in values(props, "RDATE") {
        starts.push(rdate.in_zone_of(&start.zone));
    }
    starts.sort();
    starts.dedup();
    let exdates = values(props, "EXDATE");
    let replaced: Vec<Local> = overrides
        .iter()
        .flat_map(|o| values(o, "RECURRENCE-ID"))
        .collect();

    let mut out = Vec::new();
    for at in starts {
        if exdates
            .iter()
            .chain(&replaced)
            .any(|x| names(x, at, &start.zone))
        {
            continue;
        }
        let Some(value) = start.value(at) else {
            continue;
        };
        let mut occurrence = master.clone();
        occurrence.start = value;
        occurrence.recurring = false;
        length.apply(&mut occurrence, &start, at);
        if window.may_overlap(&occurrence) {
            out.push(occurrence);
        }
        if out.len() >= MAX_OCCURRENCES {
            break;
        }
    }
    Some(out)
}

/// How long each occurrence takes, as the master does.
enum Length {
    /// `DTEND` of a time in a time zone: exact time.
    Exact(SignedDuration),
    /// `DTEND` of a floating time or a date: local time.
    Local(SignedDuration),
    /// `DURATION`, or no end: as the master has it.
    AsMaster,
}

impl Length {
    fn of(master: &Event, props: &[Property], start: &Local) -> Self {
        let Some(end) = first(props, "DTEND").and_then(|p| Local::read(p, &p.value)) else {
            return Self::AsMaster;
        };
        match (&start.zone, master.start, master.end) {
            (Zone::Tz(_), DateValue::Instant(s), Some(DateValue::Instant(e))) => {
                Self::Exact(e.duration_since(s))
            }
            _ => Self::Local(end.at.duration_since(start.at)),
        }
    }

    fn apply(&self, occurrence: &mut Event, start: &Local, at: civil::DateTime) {
        match self {
            Self::Exact(d) => {
                occurrence.end = match occurrence.start {
                    DateValue::Instant(s) => s.checked_add(*d).ok().map(DateValue::Instant),
                    _ => None,
                };
            }
            Self::Local(d) => {
                let end = at.checked_add(*d).ok();
                occurrence.end = end.map(|end| match start.zone {
                    Zone::Date => DateValue::Date(end.date()),
                    _ => DateValue::Floating(end),
                });
            }
            Self::AsMaster => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// An `RRULE` (RFC 5545, 3.3.10), as far as supported.
struct Rule {
    freq: Freq,
    interval: i32,
    count: Option<usize>,
    /// `UNTIL` in the series' local time.
    until: Option<civil::DateTime>,
    by_day: Vec<(Option<i32>, Weekday)>,
    by_month_day: Vec<i8>,
    by_month: Vec<i8>,
    by_set_pos: Vec<i32>,
    wkst: Weekday,
}

/// Reads a signed ordinal such as `2`, `+2` or `-1`: one optional sign
/// and ASCII digits, within `1..=max` either way.
fn ordinal(s: &str, max: u32) -> Option<i32> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i32 = s.parse().ok()?;
    (1..=max).contains(&n.unsigned_abs()).then_some(n)
}

/// One `BYDAY` value: a weekday with an optional ordinal (`MO`, `-1FR`,
/// `+2TU`). The text may hold anything, so it is split only on a
/// character boundary.
fn by_day(s: &str) -> Option<(Option<i32>, Weekday)> {
    let split = s.len().checked_sub(2)?;
    let day = weekday(s.get(split..)?)?;
    let n = s.get(..split)?;
    if n.is_empty() {
        return Some((None, day));
    }
    Some((Some(ordinal(n, 53)?), day))
}

fn weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "MO" => Weekday::Monday,
        "TU" => Weekday::Tuesday,
        "WE" => Weekday::Wednesday,
        "TH" => Weekday::Thursday,
        "FR" => Weekday::Friday,
        "SA" => Weekday::Saturday,
        "SU" => Weekday::Sunday,
        _ => return None,
    })
}

impl Rule {
    fn parse(text: &str, start: &Local) -> Option<Self> {
        let mut rule = Self {
            freq: Freq::Daily,
            interval: 1,
            count: None,
            until: None,
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_month: Vec::new(),
            by_set_pos: Vec::new(),
            wkst: Weekday::Monday,
        };
        let mut freq = None;
        for part in text.trim().split(';').filter(|p| !p.is_empty()) {
            let (key, value) = part.split_once('=')?;
            let value = value.trim().to_ascii_uppercase();
            let list = || value.split(',').map(str::trim);
            match key.trim().to_ascii_uppercase().as_str() {
                "FREQ" => {
                    freq = Some(match value.as_str() {
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        _ => return None,
                    });
                }
                "INTERVAL" => rule.interval = value.parse().ok().filter(|n| *n >= 1)?,
                "COUNT" => rule.count = Some(value.parse().ok()?),
                "UNTIL" => {
                    let until = Local::read(&Property::bare("UNTIL"), &value)?;
                    rule.until = Some(match until.zone {
                        // A date as UNTIL includes that whole day.
                        Zone::Date => until.at.date().to_datetime(civil::Time::MAX),
                        _ => until.in_zone_of(&start.zone),
                    });
                }
                "BYDAY" => {
                    for d in list() {
                        rule.by_day.push(by_day(d)?);
                    }
                }
                "BYMONTHDAY" => {
                    for d in list() {
                        let d: i8 = d.parse().ok()?;
                        if d == 0 || !(-31..=31).contains(&d) {
                            return None;
                        }
                        rule.by_month_day.push(d);
                    }
                }
                "BYMONTH" => {
                    for m in list() {
                        let m: i8 = m.parse().ok()?;
                        if !(1..=12).contains(&m) {
                            return None;
                        }
                        rule.by_month.push(m);
                    }
                }
                "BYSETPOS" => {
                    for p in list() {
                        rule.by_set_pos.push(ordinal(p, 366)?);
                    }
                }
                "WKST" => rule.wkst = weekday(&value)?,
                // BYHOUR, BYMINUTE, BYSECOND, BYWEEKNO, BYYEARDAY, RSCALE …
                _ => return None,
            }
        }
        rule.freq = freq?;
        // Ordinals only mean something in monthly and yearly rules.
        if matches!(rule.freq, Freq::Daily | Freq::Weekly)
            && rule.by_day.iter().any(|(n, _)| n.is_some())
        {
            return None;
        }
        Some(rule)
    }

    /// The occurrences from `dtstart` (always the first) up to `limit`,
    /// `COUNT` and `UNTIL`.
    fn occurrences(
        &self,
        dtstart: civil::DateTime,
        limit: civil::DateTime,
    ) -> Vec<civil::DateTime> {
        let time = dtstart.time();
        let first_day = dtstart.date();
        let mut out = vec![dtstart];
        let done = |out: &Vec<civil::DateTime>| {
            self.count.is_some_and(|c| out.len() >= c) || out.len() >= MAX_OCCURRENCES * 4
        };
        if done(&out) {
            return out;
        }
        let base = match self.freq {
            Freq::Daily => first_day,
            Freq::Weekly => {
                let back = (7 + first_day.weekday().to_monday_zero_offset()
                    - self.wkst.to_monday_zero_offset())
                    % 7;
                first_day
                    .checked_sub(i64::from(back).days())
                    .unwrap_or(first_day)
            }
            Freq::Monthly => first_day.first_of_month(),
            Freq::Yearly => first_day.first_of_year(),
        };
        for k in 0_i64.. {
            let step = k.saturating_mul(i64::from(self.interval));
            // `try_*`, as `days()` and the like panic on a step beyond what
            // a span holds, which a large INTERVAL soon reaches.
            let span = match self.freq {
                Freq::Daily => Span::new().try_days(step),
                Freq::Weekly => Span::new().try_weeks(step),
                Freq::Monthly => Span::new().try_months(step),
                Freq::Yearly => Span::new().try_years(step),
            };
            let Ok(period) = span.and_then(|span| base.checked_add(span)) else {
                break;
            };
            if period.to_datetime(civil::Time::midnight()) > limit {
                break;
            }
            let mut days = self.candidates(period, first_day);
            days.sort();
            days.dedup();
            let days = self.set_pos(days);
            for day in days {
                let at = day.to_datetime(time);
                if at <= dtstart {
                    continue;
                }
                if self.until.is_some_and(|u| at > u) || at > limit {
                    return out;
                }
                out.push(at);
                if done(&out) {
                    return out;
                }
            }
            if self
                .until
                .is_some_and(|u| period.to_datetime(civil::Time::midnight()) > u)
            {
                break;
            }
        }
        out
    }

    fn set_pos(&self, days: Vec<civil::Date>) -> Vec<civil::Date> {
        if self.by_set_pos.is_empty() {
            return days;
        }
        let n = i32::try_from(days.len()).unwrap_or(i32::MAX);
        let mut picked: Vec<civil::Date> = self
            .by_set_pos
            .iter()
            .filter_map(|&p| {
                let i = if p > 0 { p - 1 } else { n + p };
                usize::try_from(i).ok().and_then(|i| days.get(i).copied())
            })
            .collect();
        picked.sort();
        picked.dedup();
        picked
    }

    fn month_ok(&self, day: civil::Date) -> bool {
        self.by_month.is_empty() || self.by_month.contains(&day.month())
    }

    fn month_day_ok(&self, day: civil::Date) -> bool {
        self.by_month_day.is_empty()
            || self.by_month_day.iter().any(|&d| {
                let n = day.days_in_month();
                let want = if d > 0 { d } else { n + 1 + d };
                want == day.day()
            })
    }

    /// The days of the period starting at `period` that the rule picks,
    /// before `BYSETPOS`.
    fn candidates(&self, period: civil::Date, first_day: civil::Date) -> Vec<civil::Date> {
        let plain_days: Vec<Weekday> = self.by_day.iter().map(|(_, d)| *d).collect();
        match self.freq {
            Freq::Daily => {
                let ok = self.month_ok(period)
                    && self.month_day_ok(period)
                    && (plain_days.is_empty() || plain_days.contains(&period.weekday()));
                if ok { vec![period] } else { Vec::new() }
            }
            Freq::Weekly => {
                let days: Vec<Weekday> = if plain_days.is_empty() {
                    vec![first_day.weekday()]
                } else {
                    plain_days
                };
                (0..7)
                    .filter_map(|i| period.checked_add(i64::from(i).days()).ok())
                    .filter(|d| days.contains(&d.weekday()) && self.month_ok(*d))
                    .collect()
            }
            Freq::Monthly => {
                if !self.month_ok(period) {
                    return Vec::new();
                }
                self.in_month(period, first_day)
            }
            Freq::Yearly => {
                let months: Vec<i8> = if !self.by_month.is_empty() {
                    self.by_month.clone()
                } else if !self.by_month_day.is_empty()
                    || self.by_day.iter().any(|(n, _)| n.is_none())
                {
                    (1..=12).collect()
                } else if !self.by_day.is_empty() {
                    // Ordinal weekdays of the whole year.
                    return self.in_range(period, period.last_of_year());
                } else {
                    vec![first_day.month()]
                };
                months
                    .into_iter()
                    .filter_map(|m| civil::Date::new(period.year(), m, 1).ok())
                    .flat_map(|month| self.in_month(month, first_day))
                    .collect()
            }
        }
    }

    /// The days of the month starting at `month` that `BYMONTHDAY` and
    /// `BYDAY` pick, or the day of the month of `DTSTART`.
    fn in_month(&self, month: civil::Date, first_day: civil::Date) -> Vec<civil::Date> {
        if self.by_day.is_empty() && self.by_month_day.is_empty() {
            return civil::Date::new(month.year(), month.month(), first_day.day())
                .ok()
                .into_iter()
                .collect();
        }
        if self.by_day.is_empty() {
            return days_of(month, month.last_of_month())
                .into_iter()
                .filter(|d| self.month_day_ok(*d))
                .collect();
        }
        self.in_range(month, month.last_of_month())
            .into_iter()
            .filter(|d| self.month_day_ok(*d))
            .collect()
    }

    /// The days from `first` to `last` that `BYDAY` picks, ordinals
    /// counted within that range.
    fn in_range(&self, first: civil::Date, last: civil::Date) -> Vec<civil::Date> {
        let all = days_of(first, last);
        let mut out = Vec::new();
        for (n, wd) in &self.by_day {
            let matching: Vec<civil::Date> =
                all.iter().copied().filter(|d| d.weekday() == *wd).collect();
            match n {
                None => out.extend(matching),
                Some(n) => {
                    let count = i32::try_from(matching.len()).unwrap_or(i32::MAX);
                    let i = if *n > 0 { n - 1 } else { count + n };
                    if let Some(d) = usize::try_from(i).ok().and_then(|i| matching.get(i)) {
                        out.push(*d);
                    }
                }
            }
        }
        out
    }
}

fn days_of(first: civil::Date, last: civil::Date) -> Vec<civil::Date> {
    let mut out = Vec::new();
    let mut d = first;
    while d <= last {
        out.push(d);
        match d.tomorrow() {
            Ok(next) => d = next,
            Err(_) => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_events;

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn wrap(body: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}END:VCALENDAR\r\n")
    }

    fn spans(events: &[Event]) -> Vec<String> {
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let mut out: Vec<String> = events
            .iter()
            .filter_map(|e| e.span(&tz))
            .map(|(s, e)| {
                format!(
                    "{} {}",
                    tz.to_datetime(s).strftime("%a %Y-%m-%d %H:%M"),
                    tz.to_datetime(e).strftime("%H:%M")
                )
            })
            .collect();
        out.sort();
        out
    }

    /// A weekly meeting in Berlin across the change to winter time, with
    /// one occurrence moved and one cancelled by `EXDATE`.
    const WEEKLY: &str = "BEGIN:VEVENT\r\nUID:weekly\r\nDTSTAMP:20261001T000000Z\r\n\
        DTSTART;TZID=Europe/Berlin:20261014T090000\r\n\
        DTEND;TZID=Europe/Berlin:20261014T100000\r\n\
        RRULE:FREQ=WEEKLY;BYDAY=WE\r\n\
        EXDATE;TZID=Europe/Berlin:20261028T090000\r\n\
        SUMMARY:Weekly\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:weekly\r\nDTSTAMP:20261001T000000Z\r\n\
        RECURRENCE-ID;TZID=Europe/Berlin:20261021T090000\r\n\
        DTSTART;TZID=Europe/Berlin:20261022T140000\r\n\
        DTEND;TZID=Europe/Berlin:20261022T153000\r\n\
        SUMMARY:Weekly (moved)\r\nEND:VEVENT\r\n";

    #[test]
    fn a_weekly_event_with_a_moved_and_a_cancelled_occurrence() {
        let events = parse_events_in(
            "/c/w.ics",
            &wrap(WEEKLY),
            at("2026-10-12T00:00:00Z"),
            at("2026-11-12T00:00:00Z"),
        )
        .unwrap();
        assert_eq!(
            spans(&events),
            [
                "Thu 2026-10-22 14:00 15:30", // moved from Wednesday
                "Wed 2026-10-14 09:00 10:00",
                "Wed 2026-11-04 09:00 10:00", // 09:00 also in winter time
                "Wed 2026-11-11 09:00 10:00",
            ]
        );
        assert!(events.iter().all(|e| !e.recurring && e.uid == "weekly"));
    }

    #[test]
    fn only_occurrences_in_the_window_are_made() {
        let events = parse_events_in(
            "/c/w.ics",
            &wrap(WEEKLY),
            at("2026-11-01T00:00:00Z"),
            at("2026-11-08T00:00:00Z"),
        )
        .unwrap();
        assert_eq!(spans(&events), ["Wed 2026-11-04 09:00 10:00"]);
    }

    #[test]
    fn count_until_interval_and_floating_times() {
        let ev = |rule: &str, start: &str| {
            wrap(&format!(
                "BEGIN:VEVENT\r\nUID:r\r\nDTSTART{start}\r\nDURATION:PT30M\r\nRRULE:{rule}\r\nEND:VEVENT\r\n"
            ))
        };
        let read = |ics: String| {
            spans(
                &parse_events_in(
                    "/c/r.ics",
                    &ics,
                    at("2027-01-01T00:00:00Z"),
                    at("2027-03-01T00:00:00Z"),
                )
                .unwrap(),
            )
        };
        assert_eq!(
            read(ev("FREQ=DAILY;COUNT=3", ":20270104T080000Z")),
            [
                "Mon 2027-01-04 09:00 09:30",
                "Tue 2027-01-05 09:00 09:30",
                "Wed 2027-01-06 09:00 09:30"
            ]
        );
        assert_eq!(
            read(ev(
                "FREQ=WEEKLY;INTERVAL=2;UNTIL=20270201T000000Z",
                ":20270104T120000"
            )),
            ["Mon 2027-01-04 12:00 12:30", "Mon 2027-01-18 12:00 12:30",]
        );
        // The last Friday of the month, and the second Tuesday.
        assert_eq!(
            read(ev(
                "FREQ=MONTHLY;BYDAY=-1FR;COUNT=2",
                ";TZID=Europe/Berlin:20270129T160000"
            )),
            ["Fri 2027-01-29 16:00 16:30", "Fri 2027-02-26 16:00 16:30"]
        );
        assert_eq!(
            read(ev(
                "FREQ=MONTHLY;BYDAY=TU;BYSETPOS=2",
                ";TZID=Europe/Berlin:20270112T100000"
            )),
            ["Tue 2027-01-12 10:00 10:30", "Tue 2027-02-09 10:00 10:30"]
        );
        // Weekdays only, counted.
        assert_eq!(
            read(ev(
                "FREQ=DAILY;BYDAY=MO,TU,WE,TH,FR;COUNT=4",
                ";TZID=Europe/Berlin:20270107T070000"
            )),
            [
                "Fri 2027-01-08 07:00 07:30",
                "Mon 2027-01-11 07:00 07:30",
                "Thu 2027-01-07 07:00 07:30",
                "Tue 2027-01-12 07:00 07:30",
            ]
        );
    }

    #[test]
    fn all_day_and_yearly_events() {
        let ics = wrap(
            "BEGIN:VEVENT\r\nUID:b\r\nDTSTART;VALUE=DATE:20200215\r\nDTEND;VALUE=DATE:20200216\r\n\
             RRULE:FREQ=YEARLY\r\nRDATE;VALUE=DATE:20270101\r\nEND:VEVENT\r\n",
        );
        let events = parse_events_in(
            "/c/b.ics",
            &ics,
            at("2027-01-01T00:00:00Z"),
            at("2027-03-01T00:00:00Z"),
        )
        .unwrap();
        let days: Vec<DateValue> = events.iter().map(|e| e.start).collect();
        assert_eq!(
            days,
            [
                DateValue::Date(civil::date(2027, 1, 1)),
                DateValue::Date(civil::date(2027, 2, 15))
            ]
        );
        assert_eq!(
            events[1].end,
            Some(DateValue::Date(civil::date(2027, 2, 16)))
        );
    }

    #[test]
    fn a_rule_that_is_not_supported_keeps_the_first_occurrence() {
        let ics = wrap(
            "BEGIN:VEVENT\r\nUID:h\r\nDTSTART:20270104T080000Z\r\nDURATION:PT1H\r\n\
             RRULE:FREQ=HOURLY;COUNT=3\r\nEND:VEVENT\r\n",
        );
        let events = parse_events_in(
            "/c/h.ics",
            &ics,
            at("2027-01-01T00:00:00Z"),
            at("2027-02-01T00:00:00Z"),
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].recurring, "still marked as not expanded");
    }

    #[test]
    fn events_a_server_expanded_are_kept_as_they_are() {
        // What sabre/dav sends for <c:expand>: occurrences with a
        // RECURRENCE-ID each, no master.
        let ics = wrap(
            "BEGIN:VEVENT\r\nUID:x\r\nRECURRENCE-ID:20270104T080000Z\r\nDTSTART:20270104T080000Z\r\nDTEND:20270104T090000Z\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:x\r\nRECURRENCE-ID:20270111T080000Z\r\nDTSTART:20270111T080000Z\r\nDTEND:20270111T090000Z\r\nEND:VEVENT\r\n",
        );
        let from = at("2027-01-01T00:00:00Z");
        let to = at("2027-02-01T00:00:00Z");
        assert_eq!(
            parse_events_in("/c/x.ics", &ics, from, to).unwrap(),
            parse_events("/c/x.ics", &ics).unwrap()
        );
        // And a plain event too.
        let plain = wrap("BEGIN:VEVENT\r\nUID:p\r\nDTSTART:20270104T080000Z\r\nEND:VEVENT\r\n");
        assert_eq!(
            parse_events_in("/c/p.ics", &plain, from, to).unwrap(),
            parse_events("/c/p.ics", &plain).unwrap()
        );
    }

    fn start() -> Local {
        Local {
            at: civil::date(2027, 1, 4).at(8, 0, 0, 0),
            zone: Zone::Tz(TimeZone::UTC),
        }
    }

    fn with_rule(rule: &str) -> String {
        wrap(&format!(
            "BEGIN:VEVENT\r\nUID:m\r\nDTSTART:20270104T080000Z\r\nDURATION:PT1H\r\n\
             RRULE:{rule}\r\nEND:VEVENT\r\n"
        ))
    }

    #[test]
    fn a_non_ascii_byday_keeps_the_first_occurrence() {
        // Arrange: the case from the review, which panicked on a byte
        // index inside `é`.
        let ics = with_rule("FREQ=WEEKLY;BYDAY=éA");

        // Act
        let events = parse_events_in(
            "/c/m.ics",
            &ics,
            at("2027-01-01T00:00:00Z"),
            at("2027-02-01T00:00:00Z"),
        )
        .unwrap();

        // Assert
        assert_eq!(events.len(), 1);
        assert!(events[0].recurring, "still marked as not expanded");
    }

    #[test]
    fn malformed_rules_are_refused() {
        let malformed = [
            // Empty parts and values.
            "",
            ";;",
            "FREQ",
            "=DAILY",
            "FREQ=",
            "FREQ=WEEKLY;BYDAY=",
            "FREQ=WEEKLY;BYDAY=MO,,TU",
            "FREQ=WEEKLY;BYDAY=,",
            "FREQ=MONTHLY;BYSETPOS=;BYDAY=MO",
            "FREQ=DAILY;INTERVAL=",
            "FREQ=DAILY;COUNT=",
            "FREQ=DAILY;UNTIL=",
            // Huge numbers.
            "FREQ=DAILY;INTERVAL=2147483648",
            "FREQ=DAILY;COUNT=99999999999999999999999",
            "FREQ=MONTHLY;BYDAY=99999999999MO",
            "FREQ=MONTHLY;BYDAY=54MO",
            "FREQ=MONTHLY;BYMONTHDAY=128",
            "FREQ=MONTHLY;BYMONTHDAY=32",
            "FREQ=YEARLY;BYMONTH=13",
            "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=367",
            "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=-2147483648",
            // Signs.
            "FREQ=DAILY;INTERVAL=0",
            "FREQ=DAILY;INTERVAL=-1",
            "FREQ=DAILY;COUNT=-1",
            "FREQ=MONTHLY;BYDAY=0MO",
            "FREQ=MONTHLY;BYDAY=-0MO",
            "FREQ=MONTHLY;BYDAY=++1MO",
            "FREQ=MONTHLY;BYDAY=+-1MO",
            "FREQ=MONTHLY;BYDAY=-+1MO",
            "FREQ=MONTHLY;BYDAY=+MO",
            "FREQ=MONTHLY;BYDAY=-MO",
            "FREQ=MONTHLY;BYDAY=1 MO",
            "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=0",
            "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=++1",
            "FREQ=WEEKLY;BYDAY=1MO", // ordinals only in monthly and yearly rules
            // Non-ASCII in every part.
            "FRÉQ=DAILY",
            "FREQ=DAILÝ",
            "FREQ=WEEKLY;BYDAY=éA",
            "FREQ=WEEKLY;BYDAY=é",
            "FREQ=WEEKLY;BYDAY=日",
            "FREQ=WEEKLY;BYDAY=MOé",
            "FREQ=WEEKLY;BYDAY=Mé",
            "FREQ=MONTHLY;BYDAY=éMO",
            "FREQ=MONTHLY;BYDAY=１MO",
            "FREQ=MONTHLY;BYDAY=-١MO",
            "FREQ=WEEKLY;BYDAÝ=MO",
            "FREQ=DAILY;INTERVAL=２",
            "FREQ=DAILY;COUNT=3é",
            "FREQ=DAILY;UNTIL=20270201T000000Zé",
            "FREQ=DAILY;UNTIL=2027０201",
            "FREQ=MONTHLY;BYMONTHDAY=1é",
            "FREQ=YEARLY;BYMONTH=ü",
            "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=1🗓",
            "FREQ=WEEKLY;WKST=MÖ",
            "FREQ=WEEKLY;WKST=",
        ];
        for text in malformed {
            assert!(Rule::parse(text, &start()).is_none(), "{text:?}");
        }
    }

    #[test]
    fn rules_in_any_case_and_with_signed_ordinals_are_read() {
        let fine = [
            "freq=Weekly;byday=Mo,tU",
            "FREQ=DAILY;;",
            " FREQ = DAILY ; COUNT = 3 ",
            "FREQ=MONTHLY;BYDAY=+1MO,-1FR,53SU",
            "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=+1,-366",
            "FREQ=DAILY;INTERVAL=2147483647",
        ];
        for text in fine {
            assert!(Rule::parse(text, &start()).is_some(), "{text:?}");
        }
    }

    #[test]
    fn a_huge_interval_ends_the_series_after_its_first_occurrence() {
        for freq in ["DAILY", "WEEKLY", "MONTHLY", "YEARLY"] {
            // Arrange: a step far beyond what a jiff span holds.
            let ics = with_rule(&format!("FREQ={freq};INTERVAL=2147483647"));

            // Act
            let events = parse_events_in(
                "/c/m.ics",
                &ics,
                at("2027-01-01T00:00:00Z"),
                at("2100-01-01T00:00:00Z"),
            )
            .unwrap();

            // Assert
            assert_eq!(events.len(), 1, "{freq}");
            assert!(!events[0].recurring, "{freq}");
        }
    }

    /// A small xorshift generator, so the test needs no crate and always
    /// reads the same texts.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % u64::try_from(n).unwrap()).unwrap()
        }

        /// A text of rule-like pieces and arbitrary characters.
        fn text(&mut self) -> String {
            const PIECES: &[&str] = &[
                "FREQ",
                "=",
                "DAILY",
                "WEEKLY",
                "MONTHLY",
                "YEARLY",
                "HOURLY",
                ";",
                ",",
                ":",
                "BYDAY",
                "MO",
                "fr",
                "SU",
                "-1",
                "+2",
                "53",
                "0",
                "-",
                "+",
                "INTERVAL",
                "COUNT",
                "UNTIL",
                "BYMONTHDAY",
                "BYMONTH",
                "BYSETPOS",
                "WKST",
                "BYHOUR",
                "2147483647",
                "-2147483648",
                "99999999999999999999",
                "20270104",
                "T",
                "080000",
                "Z",
                "/",
                "PT1H",
                "VALUE=DATE",
                "TZID",
                "Europe/Berlin",
                "é",
                "ß",
                "日",
                "🗓",
                "\u{0}",
                " ",
                "\t",
                "1",
                "31",
                "-31",
                "366",
                "A",
                "\"",
            ];
            let mut out = String::new();
            for _ in 0..self.below(12) {
                if self.below(4) == 0 {
                    let code = u32::try_from(self.next() % 0x11_0000).unwrap();
                    out.extend(char::from_u32(code).filter(|c| !matches!(c, '\r' | '\n')));
                } else {
                    out.push_str(PIECES[self.below(PIECES.len())]);
                }
            }
            out
        }

        /// A rule of `KEY=value` parts, the values near valid ones, so
        /// that the texts get past the first checks of the parser.
        fn rule(&mut self) -> String {
            const FREQS: &[&str] = &["DAILY", "WEEKLY", "MONTHLY", "YEARLY", "hourly"];
            const KEYS: &[&str] = &[
                "BYDAY",
                "BYMONTHDAY",
                "BYMONTH",
                "BYSETPOS",
                "INTERVAL",
                "COUNT",
                "UNTIL",
                "WKST",
                "byday",
            ];
            const VALUES: &[&str] = &[
                "MO",
                "-1FR",
                "+2TU",
                "53SU",
                "1",
                "-3",
                "12",
                "366",
                "2147483647",
                "20270201T000000Z",
                "20270201",
            ];
            let mut out = format!("FREQ={}", FREQS[self.below(FREQS.len())]);
            for _ in 0..self.below(5) {
                out.push(';');
                out.push_str(KEYS[self.below(KEYS.len())]);
                out.push('=');
                for i in 0..=self.below(3) {
                    if i > 0 {
                        out.push(',');
                    }
                    match self.below(4) {
                        0 => out.push_str(&self.text()),
                        1 => {
                            let junk = self.text();
                            out.push_str(&junk);
                            out.push_str(VALUES[self.below(VALUES.len())]);
                        }
                        2 => {
                            out.push_str(VALUES[self.below(VALUES.len())]);
                            let junk = self.text();
                            out.push_str(&junk);
                        }
                        _ => out.push_str(VALUES[self.below(VALUES.len())]),
                    }
                }
            }
            out
        }
    }

    #[test]
    fn no_text_in_a_recurring_event_panics() {
        let mut noise = Noise(0x5eed_cafe_f00d_1234);
        let from = at("2027-01-01T00:00:00Z");
        let to = at("2027-03-01T00:00:00Z");
        for _ in 0..10_000 {
            let dtstart = if noise.below(4) == 0 {
                noise.text()
            } else {
                "20270104T080000Z".to_owned()
            };
            let ics = wrap(&format!(
                "BEGIN:VEVENT\r\nUID:f\r\nDTSTART:{dtstart}\r\nDTEND:20270104T090000Z\r\n\
                 RRULE:{}\r\nRDATE;{}:{}\r\nEXDATE;TZID={}:{}\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:f\r\nRECURRENCE-ID:{}\r\nDTSTART:20270111T100000Z\r\n\
                 END:VEVENT\r\n",
                if noise.below(4) == 0 {
                    noise.text()
                } else {
                    noise.rule()
                },
                noise.text(),
                noise.text(),
                noise.text(),
                noise.text(),
                noise.text(),
            ));
            let _ = parse_events_in("/c/f.ics", &ics, from, to);
        }
    }
}
