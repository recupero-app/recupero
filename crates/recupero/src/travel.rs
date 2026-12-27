//! Travel time as Recupero writes it: blocks of their own before and after
//! events and to-dos with a location (`planning.travel`).
//!
//! - Events: those that block time and have a location that is a place
//!   (not only a link, as an online meeting has), not all-day ones and not
//!   Recupero's own. Their trips come from [`planner::trips`] and go to the
//!   planner as busy time, so that blocks move out of their way.
//! - To-dos with a location (errands): the planner keeps the time to get
//!   there and back free around each of their blocks
//!   ([`planner::Task::travel`]); those trips are written after planning.
//!
//! A travel block is linked to its event or to-do by
//! `X-RECUPERO-RELATED-TO` and says which way it goes in
//! `X-RECUPERO-TRAVEL`; its key in the ledger is the [`UnitKey`] of that
//! event or unit with [`UnitKey::travel`] set.

use std::collections::BTreeMap;

use jiff::tz::TimeZone;
use recupero_caldav::{DateValue, Event};
use recupero_config::{Conflict, ConflictReason, Instance};
use recupero_planner::{self as planner, Block, Leg, Plan};

use crate::blocks::{Content, Wanted};
use crate::text::{trip_description, trip_title};
use crate::units::{Unit, UnitKey, legs, located, times};

/// The trips to and from `events` (those that block time, with their
/// [`planner::Busy`]), with their titles and descriptions. Empty unless
/// travel time is on.
#[must_use]
pub fn event_trips(
    instance: &Instance,
    tz: &TimeZone,
    events: &[(&Event, planner::Busy)],
) -> (Vec<Wanted>, BTreeMap<UnitKey, Content>) {
    let planning = &instance.planning;
    if !planning.travel.enabled {
        return (Vec::new(), BTreeMap::new());
    }
    let mut found: Vec<(&Event, String)> = Vec::new();
    let mut appointments = Vec::new();
    for (event, busy) in events {
        if matches!(event.start, DateValue::Date(_)) {
            continue;
        }
        let Some(at) = located(event.location.as_deref(), event.geo.as_deref()) else {
            continue;
        };
        found.push((event, at.label));
        appointments.push(planner::Appointment {
            start: busy.start,
            end: busy.end,
            place: at.place,
            budget_of: busy.budget_of.clone(),
        });
    }

    let mut wanted = Vec::new();
    let mut content = BTreeMap::new();
    for trip in planner::trips(&appointments, &times(planning), legs(planning), tz) {
        let event = found[trip.appointment].0;
        let key = UnitKey::task(&event.uid).trip(trip.leg);
        let route = (
            trip.from.map(|i| found[i].1.as_str()),
            trip.to.map(|i| found[i].1.as_str()),
        );
        content
            .entry(key.clone())
            .or_insert_with(|| trip_content(trip.leg, event.summary.as_deref(), route, None));
        wanted.push(Wanted {
            key,
            start: trip.start,
            end: trip.end,
            budget_of: trip.budget_of,
        });
    }
    (wanted, content)
}

/// The trips around the planned blocks of errands (units with travel),
/// with their titles and descriptions. Blocks at the same place in the same
/// context that lie back to back are one visit: one way there before the
/// first, belonging to its unit, and one way back after the last,
/// belonging to that one; titled by the errand, or for several, by the
/// place. `units` maps the planner's `UID`s to
/// the units.
#[must_use]
pub fn errand_trips(
    plan: &Plan,
    units: &BTreeMap<&str, &Unit>,
) -> (Vec<Wanted>, BTreeMap<UnitKey, Content>) {
    let mut stops: Vec<(&Block, &Unit)> = plan
        .blocks
        .iter()
        .filter_map(|b| Some((b, *units.get(b.uid.as_str())?)))
        .filter(|(_, u)| !u.task.travel.is_none())
        .collect();
    stops.sort_by_key(|(b, u)| (u.task.travel.place, b.context, b.start, b.end));
    // Blocks at one place in one context that lie back to back, as the
    // planner sees them: one visit.
    let mut visits: Vec<Vec<(&Block, &Unit)>> = Vec::new();
    for stop in stops {
        match visits.last_mut() {
            Some(visit)
                if visit.iter().all(|(b, u)| {
                    u.task.travel.place.is_some()
                        && u.task.travel.place == stop.1.task.travel.place
                        && b.context == stop.0.context
                }) && visit.iter().any(|(b, _)| stop.0.start <= b.end) =>
            {
                visit.push(stop);
            }
            _ => visits.push(vec![stop]),
        }
    }

    let mut wanted = Vec::new();
    let mut content = BTreeMap::new();
    for visit in &visits {
        let (Some(&(first_block, first)), Some(&(last_block, last))) =
            (visit.first(), visit.iter().max_by_key(|(b, _)| b.end))
        else {
            continue;
        };
        let location = first.location.as_deref().map(str::trim);
        // One errand: its title; several: where they are.
        let title = if visit.len() == 1 {
            Some(first.title.as_str())
        } else {
            location
        };
        let ends = [
            (Leg::To, first, first_block, first.task.travel.before),
            (Leg::Back, last, last_block, last.task.travel.after),
        ];
        for (leg, unit, block, length) in ends {
            if !length.is_positive() {
                continue;
            }
            let (start, end) = match leg {
                Leg::To => (block.start.checked_sub(length).ok(), Some(block.start)),
                Leg::Back => (Some(block.end), block.end.checked_add(length).ok()),
            };
            let (Some(start), Some(end)) = (start, end) else {
                continue;
            };
            let key = unit.key.trip(leg);
            let route = match leg {
                Leg::To => (None, location),
                Leg::Back => (location, None),
            };
            content
                .entry(key.clone())
                .or_insert_with(|| trip_content(leg, title, route, unit.color.as_deref()));
            wanted.push(Wanted {
                key,
                start,
                end,
                budget_of: vec![block.context],
            });
        }
    }
    wanted.sort_by_key(|w| (w.start, w.end));
    (wanted, content)
}

/// The keys of the trips errand units may have, whether planned or not.
pub fn errand_keys(units: &[Unit]) -> impl Iterator<Item = UnitKey> + '_ {
    units
        .iter()
        .filter(|u| !u.task.travel.is_none())
        .flat_map(|u| [u.key.trip(Leg::To), u.key.trip(Leg::Back)])
}

/// Title and description of a trip (see [`crate::text`]), and its color:
/// that of the errand it goes to or comes from.
fn trip_content(
    leg: Leg,
    title: Option<&str>,
    (from, to): (Option<&str>, Option<&str>),
    color: Option<&str>,
) -> Content {
    Content {
        title: trip_title(leg, title),
        description: trip_description(from, to),
        color: color.map(str::to_owned),
    }
}

/// The tasks with a block that stays in the way of a trip (not one of its
/// own): the planner moves every other block out of the way, so these are
/// running, changed by hand or frozen. `keys` maps the planner's `UID`s to
/// units.
#[must_use]
pub fn overlaps(plan: &Plan, keys: &BTreeMap<String, UnitKey>, trips: &[Wanted]) -> Vec<Conflict> {
    let mut out = Vec::new();
    for block in &plan.blocks {
        let Some(key) = keys.get(&block.uid) else {
            continue;
        };
        let in_the_way = trips.iter().any(|t| {
            let own = t.key.task == key.task && t.key.item == key.item;
            !own && t.start < block.end && t.end > block.start
        });
        if in_the_way {
            out.push(Conflict {
                uid: key.task.clone(),
                reason: ConflictReason::TravelOverlap,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::{Date, date, time};
    use jiff::{SignedDuration, Timestamp};
    use recupero_caldav::{Controls, EventStatus};
    use recupero_config::parse;
    use recupero_planner::Block;

    use crate::schedule::blocking;
    use crate::units::Located;

    /// A trip as (event, leg, start, end, contexts).
    type Row<'a> = (&'a str, Option<Leg>, Timestamp, Timestamp, &'a [usize]);

    const CONFIG: &str = r#"{
        "schema_version": 3, "timezone": "Europe/Berlin",
        "accounts": [{"id": "home", "type": "caldav", "url": "https://dav.example.test/",
                      "username": "alex", "password": {"secret_file": "pw"}}],
        "calendars": [
            {"id": "main", "account": "home", "collection": "/c/main/", "role": "target"},
            {"id": "work", "account": "home", "collection": "/c/work/", "role": "busy"}
        ],
        "planning": {
            "contexts": [
                {"id": "private", "hours": {"sat": {"windows": [{"start": "10:00", "end": "16:00"}]}}},
                {"id": "work", "default": true, "calendars": ["work"],
                 "hours": {"mon": {"windows": [{"start": "08:00", "end": "18:00"}]}}}
            ],
            "travel": {"enabled": true, "default_minutes": 20,
                       "places": [{"location": "Musterstraße 1", "minutes": 40}]}
        }
    }"#;

    fn local(d: Date, h: i8, m: i8) -> Timestamp {
        TimeZone::get("Europe/Berlin")
            .unwrap()
            .to_timestamp(d.to_datetime(time(h, m, 0, 0)))
            .unwrap()
    }

    fn at(h: i8, m: i8) -> Timestamp {
        local(date(2027, 1, 4), h, m)
    }

    fn event(uid: &str, start: Timestamp, end: Timestamp, location: Option<&str>) -> Event {
        Event {
            uid: uid.into(),
            href: format!("/c/{uid}.ics"),
            start: DateValue::Instant(start),
            end: Some(DateValue::Instant(end)),
            duration: None,
            transparent: false,
            status: EventStatus::Confirmed,
            categories: Vec::new(),
            color: None,
            recupero_task: None,
            recupero_hash: None,
            recupero_item: None,
            recupero_travel: None,
            summary: Some(format!("Event {uid}")),
            description: None,
            location: location.map(Into::into),
            geo: None,
            recurring: false,
            etag: None,
        }
    }

    fn trips_of(
        instance: &Instance,
        events: &[(&str, &Event)],
    ) -> (Vec<Wanted>, BTreeMap<UnitKey, Content>) {
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let blocking = blocking(instance, &tz, events);
        event_trips(instance, &tz, &blocking)
    }

    #[test]
    fn events_with_a_place_get_trips() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let dentist = event(
            "dentist",
            at(10, 0),
            at(11, 0),
            Some("Dr. Who, Musterstraße 1"),
        );
        let online = event(
            "call",
            at(12, 0),
            at(13, 0),
            Some("https://meet.example.test/x"),
        );
        let none = event("lunch", at(13, 0), at(14, 0), None);
        let mut free = event("free", at(15, 0), at(16, 0), Some("Park"));
        free.transparent = true;
        let mut all_day = event("trip", at(0, 0), at(0, 0), Some("Hamburg"));
        all_day.start = DateValue::Date(date(2027, 1, 4));
        all_day.end = Some(DateValue::Date(date(2027, 1, 5)));
        let mut own = event("recupero-x-1", at(16, 0), at(17, 0), Some("Office"));
        own.recupero_task = Some("task".into());
        let review = event("review", at(17, 0), at(18, 0), Some("Office"));
        let events = [
            ("work", &dentist),
            ("main", &online),
            ("main", &none),
            ("main", &free),
            ("main", &all_day),
            ("main", &own),
            ("main", &review),
        ];
        let (wanted, content) = trips_of(&instance, &events);
        let got: Vec<Row<'_>> = wanted
            .iter()
            .map(|w| {
                (
                    w.key.task.as_str(),
                    w.key.travel,
                    w.start,
                    w.end,
                    w.budget_of.as_slice(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("dentist", Some(Leg::To), at(9, 20), at(10, 0), &[1][..]),
                // From the dentist's to the office, the same day: one trip,
                // the longer time of the two.
                ("review", Some(Leg::To), at(16, 20), at(17, 0), &[][..]),
                ("review", Some(Leg::Back), at(18, 0), at(18, 20), &[][..]),
            ]
        );
        let to_review = &content[&UnitKey::task("review").trip(Leg::To)];
        assert_eq!(to_review.title, "Travel: Event review");
        assert_eq!(
            to_review.description.as_deref(),
            Some("From: Dr. Who, Musterstraße 1\nTo: Office")
        );
        let back = &content[&UnitKey::task("review").trip(Leg::Back)];
        assert_eq!(back.title, "Travel back: Event review");
        assert_eq!(back.description.as_deref(), Some("From: Office"));

        // Off: no trips.
        let mut off = instance.clone();
        off.planning.travel.enabled = false;
        assert_eq!(trips_of(&off, &events).0, []);
    }

    #[test]
    fn errands_get_trips_around_their_blocks_and_overlaps_are_reported() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let mut todo = todo("post", Some("Station Road 2"), None, 0);
        todo.summary = Some("Post office".into());
        todo.list_color = Some("olive".into());
        let units = crate::units::units(
            &instance,
            &tz,
            &[("todos", &todo)],
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let unit = &units[0];
        assert_eq!(unit.task.travel.before, SignedDuration::from_mins(20));
        assert_eq!(unit.task.travel.after, SignedDuration::from_mins(20));
        assert_eq!(errand_keys(&units).count(), 2);
        let block = |uid: &str, start, end| Block {
            uid: uid.into(),
            context: 1,
            start,
            end,
            existing: None,
        };
        let plan = Plan {
            start: at(8, 0),
            end: at(23, 0),
            blocks: vec![
                block("post", at(10, 0), at(10, 30)),
                // A frozen block of another task, in the way back.
                block("other", at(10, 40), at(11, 0)),
            ],
            tasks: vec![],
        };
        let by_uid = BTreeMap::from([("post", unit)]);
        let (wanted, content) = errand_trips(&plan, &by_uid);
        let spans: Vec<(Option<Leg>, Timestamp, Timestamp)> = wanted
            .iter()
            .map(|w| (w.key.travel, w.start, w.end))
            .collect();
        assert_eq!(
            spans,
            [
                (Some(Leg::To), at(9, 40), at(10, 0)),
                (Some(Leg::Back), at(10, 30), at(10, 50)),
            ]
        );
        assert_eq!(
            content[&unit.key.trip(Leg::To)].title,
            "Travel: Post office"
        );
        assert_eq!(
            content[&unit.key.trip(Leg::To)].description.as_deref(),
            Some("To: Station Road 2")
        );
        // Both trips in the errand's color.
        for leg in [Leg::To, Leg::Back] {
            assert_eq!(content[&unit.key.trip(leg)].color.as_deref(), Some("olive"));
        }
        let keys = BTreeMap::from([
            ("post".to_owned(), UnitKey::task("post")),
            ("other".to_owned(), UnitKey::task("other")),
        ]);
        let conflicts = overlaps(&plan, &keys, &wanted);
        assert_eq!(
            conflicts,
            [Conflict {
                uid: "other".into(),
                reason: ConflictReason::TravelOverlap
            }]
        );

        // An online location or travel time off: a plain task.
        todo.location = Some("https://meet.example.test/x".into());
        let online = crate::units::units(
            &instance,
            &tz,
            &[("todos", &todo)],
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert!(online[0].task.travel.is_none());
        assert_eq!(online[0].location, None);

        // A link with a room: the room, shown without the link.
        todo.location = Some("Room 4, https://meet.example.test/x".into());
        let room = crate::units::units(
            &instance,
            &tz,
            &[("todos", &todo)],
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert_eq!(room[0].location.as_deref(), Some("Room 4"));
        assert!(!room[0].task.travel.is_none());
    }

    #[test]
    fn located_is_text_without_links_else_coordinates() {
        let at = |place: &str, label: &str| {
            Some(Located {
                place: place.into(),
                label: label.into(),
            })
        };
        assert_eq!(
            located(Some("Room 4, https://x.example.test"), Some("48.1;11.5")),
            at("room 4", "Room 4")
        );
        assert_eq!(
            located(Some(" 48.1372, 11.5756 "), None),
            at("48.137200,11.575600", "48.1372, 11.5756")
        );
        // Only a link: the coordinates of GEO, if plausible.
        assert_eq!(
            located(Some("https://x.example.test"), Some("48.1372;11.5756")),
            at("48.137200,11.575600", "48.137200,11.575600")
        );
        assert_eq!(located(Some("https://x.example.test"), Some("91;11")), None);
        assert_eq!(located(None, None), None);
    }

    #[test]
    fn events_at_coordinates_get_trips() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let mut site = event(
            "site",
            at(10, 0),
            at(11, 0),
            Some("https://maps.example.test/x"),
        );
        site.geo = Some("52.520008;13.404954".into());
        let (wanted, content) = trips_of(&instance, &[("main", &site)]);
        assert_eq!(wanted.len(), 2);
        assert_eq!(
            content[&UnitKey::task("site").trip(Leg::To)]
                .description
                .as_deref(),
            Some("To: 52.520008,13.404954")
        );
    }

    fn todo(
        uid: &str,
        location: Option<&str>,
        parent: Option<&str>,
        minutes: i64,
    ) -> recupero_caldav::Task {
        recupero_caldav::Task {
            uid: uid.into(),
            href: format!("/t/{uid}.ics"),
            etag: None,
            summary: Some(format!("Task {uid}")),
            description: None,
            location: location.map(Into::into),
            geo: None,
            parent: parent.map(Into::into),
            due: None,
            start: None,
            priority: None,
            status: recupero_caldav::TaskStatus::NeedsAction,
            completed: None,
            percent_complete: None,
            estimate: (minutes > 0).then(|| recupero_caldav::Estimate {
                duration: SignedDuration::from_mins(minutes),
                source: recupero_caldav::EstimateSource::EstimatedDuration,
            }),
            categories: Vec::new(),
            color: None,
            run: None,
            list_color: None,
            controls: Controls::default(),
        }
    }

    #[test]
    fn subtasks_inherit_the_place_and_a_visit_gets_one_trip() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let mut shop = todo("shop", Some("Hardware store"), None, 60);
        shop.description = Some("- [ ] Screws\n- [ ] Paint".into());
        // A parent with no estimate of its own is not planned, but its
        // subtasks are done where it is.
        let trip = todo(
            "trip",
            Some("hardware  STORE, https://shop.example.test"),
            None,
            0,
        );
        let child = todo("child", None, Some("trip"), 30);
        let mut online = todo(
            "online",
            Some("https://meet.example.test/x"),
            Some("trip"),
            30,
        );
        online.summary = None;
        let far = todo("far", Some("Station Road 2"), None, 30);
        let todos = [&shop, &trip, &child, &online, &far];
        let sources: Vec<(&str, &recupero_caldav::Task)> =
            todos.iter().map(|t| ("todos", *t)).collect();
        let units =
            crate::units::units(&instance, &tz, &sources, &BTreeMap::new(), &BTreeMap::new());
        let by_uid: BTreeMap<&str, &Unit> =
            units.iter().map(|u| (u.task.uid.as_str(), u)).collect();
        let (screws, paint) = (by_uid["shop\n0000"], by_uid["shop\n0001"]);
        let child_unit = by_uid["child"];
        assert_eq!(child_unit.location.as_deref(), Some("hardware STORE"));
        // One place for the shop's items and the subtask; another for far.
        let place = screws.task.travel.place;
        assert!(place.is_some());
        assert_eq!(paint.task.travel.place, place);
        assert_eq!(child_unit.task.travel.place, place);
        assert_ne!(by_uid["far"].task.travel.place, place);
        // Its own link-only location: no place, the parent's does not count.
        assert!(by_uid["online"].task.travel.is_none());

        let block = |uid: &str, start, end| Block {
            uid: uid.into(),
            context: 1,
            start,
            end,
            existing: None,
        };
        let plan = Plan {
            start: at(8, 0),
            end: at(23, 0),
            blocks: vec![
                block("shop\n0000", at(10, 0), at(10, 30)),
                block("shop\n0001", at(10, 30), at(11, 0)),
                block("child", at(11, 0), at(11, 30)),
                block("far", at(14, 0), at(14, 30)),
            ],
            tasks: vec![],
        };
        let (wanted, content) = errand_trips(&plan, &by_uid);
        let got: Vec<(UnitKey, Timestamp, Timestamp)> = wanted
            .iter()
            .map(|w| (w.key.clone(), w.start, w.end))
            .collect();
        assert_eq!(
            got,
            [
                (screws.key.trip(Leg::To), at(9, 40), at(10, 0)),
                (child_unit.key.trip(Leg::Back), at(11, 30), at(11, 50)),
                (by_uid["far"].key.trip(Leg::To), at(13, 40), at(14, 0)),
                (by_uid["far"].key.trip(Leg::Back), at(14, 30), at(14, 50)),
            ]
        );
        // Several errands: titled by the place they are at.
        assert_eq!(
            content[&screws.key.trip(Leg::To)].title,
            "Travel: Hardware store"
        );
        assert_eq!(
            content[&by_uid["far"].key.trip(Leg::To)].title,
            "Travel: Task far"
        );
    }
}
