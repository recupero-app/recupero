//! Travel time: places, trips around appointments, and errands planned
//! with their travel. All local times are Europe/Berlin; 2027-01-04 is a
//! Monday. Working hours 09:00 to 17:00 on weekdays, no buffer.

use jiff::civil::{date, time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_planner::{
    Appointment, Busy, Context, Day, Existing, FixedTimes, Leg, Legs, Outcome, Plan, Settings,
    Split, Task, Travel, TravelTimes, Window, coordinates, errand, geo, label, place, plan, replan,
    same_place, trips,
};

fn tz() -> TimeZone {
    TimeZone::get("Europe/Berlin").unwrap()
}

fn at(day: i8, h: i8, m: i8) -> Timestamp {
    tz().to_timestamp(date(2027, 1, day).to_datetime(time(h, m, 0, 0)))
        .unwrap()
}

fn mins(m: i64) -> SignedDuration {
    SignedDuration::from_mins(m)
}

fn settings(budget: Option<i64>) -> Settings {
    let day = Day {
        windows: vec![Window {
            start: time(9, 0, 0, 0),
            end: time(17, 0, 0, 0),
        }],
        budget: budget.map(mins),
    };
    let mut week: [Day; 7] = Default::default();
    for d in &mut week[..5] {
        *d = day.clone();
    }
    Settings {
        time_zone: tz(),
        horizon_days: 7,
        min_block: mins(15),
        buffer: SignedDuration::ZERO,
        contexts: vec![Context {
            id: "work".into(),
            week,
        }],
    }
}

fn task(uid: &str, minutes: i64) -> Task {
    Task {
        uid: uid.into(),
        context: 0,
        duration: mins(minutes),
        due: None,
        earliest_start: None,
        priority: None,
        split: Split::No,
        rhythm: None,
        travel: Travel::NONE,
        max_part: None,
        latest_end: None,
        window: None,
    }
}

fn errand_task(uid: &str, minutes: i64, before: i64, after: i64) -> Task {
    Task {
        travel: Travel {
            before: mins(before),
            after: mins(after),
            place: None,
        },
        ..task(uid, minutes)
    }
}

fn busy(start: Timestamp, end: Timestamp) -> Busy {
    Busy {
        start,
        end,
        budget_of: vec![],
        travel: false,
    }
}

fn travel_busy(start: Timestamp, end: Timestamp) -> Busy {
    Busy {
        travel: true,
        ..busy(start, end)
    }
}

fn spans(plan: &Plan, uid: &str) -> Vec<(Timestamp, Timestamp)> {
    plan.blocks
        .iter()
        .filter(|b| b.uid == uid)
        .map(|b| (b.start, b.end))
        .collect()
}

const BOTH: Legs = Legs {
    to: true,
    back: true,
};

fn times() -> FixedTimes {
    FixedTimes::new(
        mins(20),
        &[
            ("Musterstraße 1", mins(45)),
            ("home office", SignedDuration::ZERO),
        ],
    )
}

fn appointment(start: Timestamp, end: Timestamp, location: &str) -> Appointment {
    Appointment {
        start,
        end,
        place: place(location).unwrap(),
        budget_of: vec![0],
    }
}

/// The trips as (appointment, leg, start, end).
fn legs_of(appointments: &[Appointment], legs: Legs) -> Vec<(usize, Leg, Timestamp, Timestamp)> {
    trips(appointments, &times(), legs, &tz())
        .into_iter()
        .map(|t| (t.appointment, t.leg, t.start, t.end))
        .collect()
}

#[test]
fn links_alone_are_no_place() {
    for online in [
        "",
        "   ",
        "https://meet.example.test/abc-def",
        " <https://example.test/j/1?pwd=x>, tel:+493023125000 ",
        "www.example.test/room; sip:room@example.test",
    ] {
        assert_eq!(place(online), None, "{online:?}");
    }
    assert_eq!(
        place("  Musterstraße   1,\n Berlin "),
        Some("musterstraße 1, berlin".into())
    );
    // A room and a link: the room is the place, without the link.
    assert_eq!(
        place("Room 4, https://meet.example.test/x"),
        Some("room 4".into())
    );
    assert_eq!(
        place("https://meet.example.test/x; Room 4 (www.example.test) - Floor 2"),
        Some("room 4 - floor 2".into())
    );
    assert_eq!(
        label("Room 4, HTTPS://meet.example.test/x"),
        Some("Room 4".into())
    );
}

#[test]
fn plausible_coordinates_are_a_place() {
    for written in [
        "48.137154, 11.576124",
        "48.137154,11.576124",
        "  48.137154;  11.576124 ",
        "48.137154 11.576124",
        "+48.137154, +11.576124",
        "geo:48.137154,11.576124;u=35",
        "GEO:48.137154,11.576124,520",
        "https://maps.example.test/x 48.137154, 11.576124",
    ] {
        assert_eq!(
            place(written).as_deref(),
            Some("48.137154,11.576124"),
            "{written:?}"
        );
    }
    assert_eq!(
        place("-33.8568, 151.2153").as_deref(),
        Some("-33.856800,151.215300")
    );
    assert_eq!(
        coordinates("48.137154,11.576124"),
        Some((48.137_154, 11.576_124))
    );
    // Not coordinates, but text: out of range, no decimal point, three
    // numbers, or the null point.
    for text in [
        "91.0, 11.5",
        "48.1, 181.0",
        "48, 11",
        "1.0 2.0 3.0",
        "0.0, 0.0",
    ] {
        assert_eq!(place(text), Some(text.to_owned()), "{text:?}");
        assert_eq!(coordinates(text), None, "{text:?}");
    }
    assert_eq!(
        geo("48.137154;11.576124").as_deref(),
        Some("48.137154,11.576124")
    );
    for value in ["", "48.1", "91;11", "a;b", "48.1,11.5"] {
        assert_eq!(geo(value), None, "{value:?}");
    }
}

#[test]
fn coordinates_match_nearby_coordinates() {
    let times = FixedTimes::new(mins(20), &[("48.1372, 11.5756", mins(30)), ("1", mins(5))]);
    // About 50 m away: the same place. About 1 km away: another.
    let near = place("48.13765, 11.57560").unwrap();
    let far = place("48.1462, 11.5756").unwrap();
    assert_eq!(times.of(&near), mins(30));
    assert_eq!(times.of(&far), mins(20));
    // Text rules never match coordinates (the "1" in them, say), nor
    // coordinate rules text.
    assert_eq!(times.of(&place("Room 1").unwrap()), mins(5));
    assert!(same_place(&near, &place("48.1372,11.5756").unwrap()));
    assert!(!same_place(&near, &far));
    assert!(!same_place(&near, "48.137650,11.575600 office"));
}

#[test]
fn fixed_times_by_place() {
    let t = times();
    let main = place("Office, MUSTERSTRAẞE 1").unwrap();
    let other = place("Dentist").unwrap();
    assert_eq!(t.of(&main), mins(45));
    assert_eq!(t.of(&other), mins(20));
    assert_eq!(t.duration(None, Some(&main)), mins(45));
    assert_eq!(t.duration(Some(&other), None), mins(20));
    // Between two places: the longer of the two.
    assert_eq!(t.duration(Some(&other), Some(&main)), mins(45));
    assert_eq!(t.duration(None, None), SignedDuration::ZERO);
    assert_eq!(
        errand(
            &other,
            &t,
            Legs {
                to: true,
                back: false
            }
        ),
        Travel {
            before: mins(20),
            after: SignedDuration::ZERO,
            place: None,
        }
    );
}

#[test]
fn there_and_back_around_one_appointment() {
    let a = [appointment(at(4, 10, 0), at(4, 11, 0), "Dentist")];
    assert_eq!(
        legs_of(&a, BOTH),
        [
            (0, Leg::To, at(4, 9, 40), at(4, 10, 0)),
            (0, Leg::Back, at(4, 11, 0), at(4, 11, 20)),
        ]
    );
    let to = Legs {
        to: true,
        back: false,
    };
    assert_eq!(legs_of(&a, to), [(0, Leg::To, at(4, 9, 40), at(4, 10, 0))]);
    let none = Legs {
        to: false,
        back: false,
    };
    assert_eq!(legs_of(&a, none), []);
    // Budget follows the appointment.
    let t = trips(&a, &times(), BOTH, &tz());
    assert!(t.iter().all(|t| t.budget_of == [0]));
}

#[test]
fn the_same_place_twice_a_day_needs_no_trip_between() {
    let a = [
        appointment(at(4, 14, 0), at(4, 15, 0), "office"),
        appointment(at(4, 10, 0), at(4, 11, 0), "Office"),
    ];
    assert_eq!(
        legs_of(&a, BOTH),
        [
            (1, Leg::To, at(4, 9, 40), at(4, 10, 0)),
            (0, Leg::Back, at(4, 15, 0), at(4, 15, 20)),
        ]
    );
}

#[test]
fn another_place_the_same_day_is_one_trip_from_a_to_b() {
    let a = [
        appointment(at(4, 10, 0), at(4, 11, 0), "Dentist"),
        appointment(at(4, 13, 0), at(4, 14, 0), "Musterstraße 1"),
    ];
    let got = trips(&a, &times(), BOTH, &tz());
    let between = &got[1];
    assert_eq!(
        (between.appointment, between.leg, between.from, between.to),
        (1, Leg::To, Some(0), Some(1))
    );
    // Right before B, the longer time of the two places.
    assert_eq!((between.start, between.end), (at(4, 12, 15), at(4, 13, 0)));
    assert_eq!(got.len(), 3);
    // Only the way back wanted: the trip goes right after A, as A's.
    let back = Legs {
        to: false,
        back: true,
    };
    assert_eq!(
        legs_of(&a, back),
        [
            (0, Leg::Back, at(4, 11, 0), at(4, 11, 45)),
            (1, Leg::Back, at(4, 14, 0), at(4, 14, 45)),
        ]
    );
}

#[test]
fn an_appointment_inside_another_one_does_not_end_the_visit() {
    // At the same place: no trip between them, home after the outer one.
    let a = [
        appointment(at(4, 9, 0), at(4, 17, 0), "Musterstraße 1"),
        appointment(at(4, 10, 0), at(4, 11, 0), "Musterstraße 1"),
    ];
    assert_eq!(
        legs_of(&a, BOTH),
        [
            (0, Leg::To, at(4, 8, 15), at(4, 9, 0)),
            (0, Leg::Back, at(4, 17, 0), at(4, 17, 45)),
        ]
    );
    // At another place: a trip there, but home still after the outer one.
    let a = [
        appointment(at(4, 9, 0), at(4, 17, 0), "Musterstraße 1"),
        appointment(at(4, 11, 0), at(4, 12, 0), "Dentist"),
    ];
    assert_eq!(
        legs_of(&a, BOTH),
        [
            (0, Leg::To, at(4, 8, 15), at(4, 9, 0)),
            (1, Leg::To, at(4, 10, 15), at(4, 11, 0)),
            (0, Leg::Back, at(4, 17, 0), at(4, 17, 45)),
        ]
    );
    // Only the way back wanted: none from the outer one to the inner one,
    // which is over by then.
    let back = Legs {
        to: false,
        back: true,
    };
    assert_eq!(
        legs_of(&a, back),
        [(0, Leg::Back, at(4, 17, 0), at(4, 17, 45))]
    );
}

#[test]
fn the_next_trip_starts_from_the_appointment_that_ends_last() {
    let a = [
        appointment(at(4, 9, 0), at(4, 15, 0), "Musterstraße 1"),
        appointment(at(4, 10, 0), at(4, 11, 0), "Dentist"),
        appointment(at(4, 16, 0), at(4, 17, 0), "Dentist"),
    ];
    let got = trips(&a, &times(), BOTH, &tz());
    let ways: Vec<_> = got.iter().map(|t| (t.from, t.to)).collect();
    assert_eq!(
        ways,
        [
            (None, Some(0)),
            (Some(0), Some(1)),
            (Some(0), Some(2)),
            (Some(2), None),
        ]
    );
}

#[test]
fn overlapping_appointments_go_home_after_the_latest_end() {
    let a = [
        appointment(at(4, 9, 0), at(4, 12, 0), "Musterstraße 1"),
        appointment(at(4, 11, 0), at(4, 14, 0), "Dentist"),
    ];
    assert_eq!(
        legs_of(&a, BOTH),
        [
            (0, Leg::To, at(4, 8, 15), at(4, 9, 0)),
            (1, Leg::To, at(4, 10, 15), at(4, 11, 0)),
            (1, Leg::Back, at(4, 14, 0), at(4, 14, 20)),
        ]
    );
}

#[test]
fn an_appointment_within_one_of_several_days_adds_no_trip_home() {
    let a = [
        appointment(at(4, 9, 0), at(6, 17, 0), "Musterstraße 1"),
        appointment(at(5, 10, 0), at(5, 11, 0), "Musterstraße 1"),
    ];
    assert_eq!(
        legs_of(&a, BOTH),
        [
            (0, Leg::To, at(4, 8, 15), at(4, 9, 0)),
            (0, Leg::Back, at(6, 17, 0), at(6, 17, 45)),
        ]
    );
}
#[test]
fn another_day_starts_from_elsewhere() {
    let a = [
        appointment(at(4, 10, 0), at(4, 11, 0), "Dentist"),
        appointment(at(5, 10, 0), at(5, 11, 0), "Dentist"),
    ];
    let got: Vec<(usize, Leg)> = legs_of(&a, BOTH).into_iter().map(|t| (t.0, t.1)).collect();
    assert_eq!(
        got,
        [(0, Leg::To), (0, Leg::Back), (1, Leg::To), (1, Leg::Back)]
    );
}

#[test]
fn places_without_travel_time_are_left_out() {
    // The home office in between does not break the day at the dentist's.
    let a = [
        appointment(at(4, 9, 0), at(4, 10, 0), "Dentist"),
        appointment(at(4, 11, 0), at(4, 12, 0), "Home office"),
        appointment(at(4, 13, 0), at(4, 14, 0), "Dentist"),
    ];
    assert_eq!(
        legs_of(&a, BOTH),
        [
            (0, Leg::To, at(4, 8, 40), at(4, 9, 0)),
            (2, Leg::Back, at(4, 14, 0), at(4, 14, 20)),
        ]
    );
}

#[test]
fn an_errand_is_planned_with_its_travel() {
    // A meeting until 10:00, then the errand: 20 minutes there, 30 back.
    let p = plan(
        &[errand_task("post", 30, 20, 30)],
        &[busy(at(4, 9, 0), at(4, 10, 0))],
        &settings(None),
        at(4, 8, 0),
    );
    assert_eq!(spans(&p, "post"), [(at(4, 10, 20), at(4, 10, 50))]);
    // The way back must end within the working hours.
    let p = plan(
        &[errand_task("post", 30, 20, 30), task("x", 390)],
        &[],
        &settings(None),
        at(4, 8, 0),
    );
    let post = spans(&p, "post")[0];
    assert!(post.1.checked_add(mins(30)).unwrap() <= at(4, 17, 0) || post.0 >= at(5, 9, 0));
    // Nothing else may sit in the travel time.
    let other = spans(&p, "x")[0];
    assert!(
        other.1 <= post.0.checked_sub(mins(20)).unwrap()
            || other.0 >= post.1.checked_add(mins(30)).unwrap()
    );
}

#[test]
fn travel_counts_toward_the_budget() {
    // 60 minutes a day: a 30-minute errand with 20 minutes each way does
    // not fit; without travel it would.
    let s = settings(Some(60));
    let p = plan(&[errand_task("post", 30, 20, 20)], &[], &s, at(4, 8, 0));
    assert_eq!(p.tasks[0].outcome, Outcome::Deferred);
    let p = plan(&[errand_task("post", 30, 15, 15)], &[], &s, at(4, 8, 0));
    assert_eq!(spans(&p, "post"), [(at(4, 9, 15), at(4, 9, 45))]);
    // And then nothing else fits that day.
    let p = plan(
        &[errand_task("post", 30, 15, 15), task("x", 15)],
        &[],
        &s,
        at(4, 8, 0),
    );
    assert!(spans(&p, "x")[0].0 >= at(5, 9, 0));
    // An event's travel, as busy time of the context, counts too.
    let p = plan(&[task("x", 15)], &[trip_with(45)], &s, at(4, 8, 0));
    assert_eq!(spans(&p, "x"), [(at(4, 9, 0), at(4, 9, 15))]);
    let p = plan(&[task("x", 15)], &[trip_with(50)], &s, at(4, 8, 0));
    assert!(spans(&p, "x")[0].0 >= at(5, 9, 0));
}

fn trip_with(minutes: i64) -> Busy {
    Busy {
        budget_of: vec![0],
        ..travel_busy(
            at(4, 12, 0),
            at(4, 12, 0).checked_add(mins(minutes)).unwrap(),
        )
    }
}

fn existing(uid: &str, start: Timestamp, end: Timestamp, fixed: bool) -> Existing {
    Existing {
        uid: uid.into(),
        start,
        end,
        fixed,
    }
}

#[test]
fn travel_moves_movable_blocks_but_not_those_that_must_stay() {
    let tasks = [task("movable", 60), task("frozen", 30), task("fixed", 30)];
    let blocks = [
        existing("frozen", at(4, 9, 15), at(4, 9, 45), false),
        existing("fixed", at(4, 11, 0), at(4, 11, 30), true),
        existing("movable", at(4, 13, 0), at(4, 14, 0), false),
    ];
    // Travel to three events now covers each of the blocks.
    let travel = [
        travel_busy(at(4, 9, 0), at(4, 9, 30)),
        travel_busy(at(4, 10, 45), at(4, 11, 15)),
        travel_busy(at(4, 13, 30), at(4, 14, 0)),
    ];
    let p = replan(
        &tasks,
        &travel,
        &blocks,
        &[],
        &settings(None),
        at(4, 9, 0),
        mins(30),
    );
    assert_eq!(spans(&p, "frozen"), [(at(4, 9, 15), at(4, 9, 45))]);
    assert_eq!(spans(&p, "fixed"), [(at(4, 11, 0), at(4, 11, 30))]);
    let moved = spans(&p, "movable");
    assert_eq!(moved.len(), 1);
    assert_ne!(moved[0].0, at(4, 13, 0));
    for (start, end) in [
        (at(4, 9, 0), at(4, 9, 30)),
        (at(4, 10, 45), at(4, 11, 15)),
        (at(4, 13, 30), at(4, 14, 0)),
    ] {
        assert!(moved[0].1 <= start || moved[0].0 >= end);
    }
    // An event (not travel) over the frozen block still moves it.
    let p = replan(
        &tasks,
        &[busy(at(4, 9, 0), at(4, 9, 30))],
        &blocks,
        &[],
        &settings(None),
        at(4, 9, 0),
        mins(30),
    );
    assert_ne!(spans(&p, "frozen"), [(at(4, 9, 15), at(4, 9, 45))]);
}

#[test]
fn existing_errand_blocks_keep_their_travel_free() {
    // The errand's block stays; another task must not take its travel.
    let tasks = [errand_task("post", 30, 20, 20), task("x", 30)];
    let blocks = [existing("post", at(4, 10, 0), at(4, 10, 30), false)];
    let p = replan(
        &tasks,
        &[busy(at(4, 9, 0), at(4, 9, 30))],
        &blocks,
        &[],
        &settings(None),
        at(4, 8, 0),
        mins(30),
    );
    assert_eq!(spans(&p, "post"), [(at(4, 10, 0), at(4, 10, 30))]);
    assert_eq!(spans(&p, "x"), [(at(4, 10, 50), at(4, 11, 20))]);
    // Its travel would reach into a busy time now: it moves.
    let p = replan(
        &tasks,
        &[busy(at(4, 9, 0), at(4, 9, 50))],
        &blocks,
        &[],
        &settings(None),
        at(4, 8, 0),
        mins(30),
    );
    assert_ne!(spans(&p, "post"), [(at(4, 10, 0), at(4, 10, 30))]);
}

#[test]
fn an_errand_ignores_its_rhythm_and_needs_one_trip() {
    use recupero_planner::Rhythm;
    let mut t = errand_task("post", 60, 10, 10);
    t.rhythm = Some(Rhythm {
        work: mins(25),
        short_break: mins(5),
        long_break: SignedDuration::ZERO,
        long_break_after: 0,
    });
    let p = plan(&[t], &[], &settings(None), at(4, 8, 0));
    assert_eq!(spans(&p, "post"), [(at(4, 9, 10), at(4, 10, 10))]);
}

/// An errand at place number `place`: 20 minutes there and back.
fn visiting(uid: &str, minutes: i64, place: u32) -> Task {
    Task {
        travel: Travel {
            before: mins(20),
            after: mins(20),
            place: Some(place),
        },
        ..task(uid, minutes)
    }
}

#[test]
fn blocks_at_the_same_place_are_one_visit() {
    let p = plan(
        &[
            visiting("a", 30, 1),
            visiting("b", 30, 1),
            visiting("c", 30, 2),
            task("x", 60),
        ],
        &[],
        &settings(None),
        at(4, 8, 0),
    );
    // There 09:00, a and b back to back, back by 10:40.
    assert_eq!(spans(&p, "a"), [(at(4, 9, 20), at(4, 9, 50))]);
    assert_eq!(spans(&p, "b"), [(at(4, 9, 50), at(4, 10, 20))]);
    // Another place: a trip of its own.
    assert_eq!(spans(&p, "c"), [(at(4, 11, 0), at(4, 11, 30))]);
    assert_eq!(spans(&p, "x"), [(at(4, 11, 50), at(4, 12, 50))]);
}

#[test]
fn a_visit_is_preferred_to_earlier_free_time_but_not_to_the_due_date() {
    let later = Task {
        earliest_start: Some(at(4, 13, 0)),
        ..visiting("a", 30, 1)
    };
    // b could go at 09:20, but goes right before a: one trip for both.
    let p = plan(
        &[later.clone(), visiting("b", 30, 1)],
        &[],
        &settings(None),
        at(4, 8, 0),
    );
    assert_eq!(spans(&p, "a"), [(at(4, 13, 20), at(4, 13, 50))]);
    assert_eq!(spans(&p, "b"), [(at(4, 12, 50), at(4, 13, 20))]);
    // Not if that breaks its due date.
    let due = Task {
        due: Some(at(4, 12, 0)),
        ..visiting("b", 30, 1)
    };
    let p = plan(&[later, due], &[], &settings(None), at(4, 8, 0));
    assert_eq!(spans(&p, "b"), [(at(4, 9, 20), at(4, 9, 50))]);
    assert_eq!(spans(&p, "a"), [(at(4, 13, 20), at(4, 13, 50))]);
    // b keeps its due date.
    assert_eq!(p.tasks[1].outcome, Outcome::Scheduled);
}

#[test]
fn a_visit_counts_its_travel_once() {
    // 100 minutes a day: two 30-minute errands with 20 minutes each way fit
    // as one visit (100), not as two trips (140).
    let p = plan(
        &[visiting("a", 30, 1), visiting("b", 30, 1), task("x", 15)],
        &[],
        &settings(Some(100)),
        at(4, 8, 0),
    );
    assert_eq!(spans(&p, "a"), [(at(4, 9, 20), at(4, 9, 50))]);
    assert_eq!(spans(&p, "b"), [(at(4, 9, 50), at(4, 10, 20))]);
    assert!(spans(&p, "x")[0].0 >= at(5, 9, 0));
    // At two places the second errand waits for the next day.
    let p = plan(
        &[visiting("a", 30, 1), visiting("b", 30, 2)],
        &[],
        &settings(Some(100)),
        at(4, 8, 0),
    );
    assert!(spans(&p, "b")[0].0 >= at(5, 9, 0));
}

#[test]
fn existing_blocks_of_a_visit_stay_together() {
    // Back to back at one place: each one's travel would reach into the
    // other, but within a visit there is none.
    let tasks = [visiting("a", 30, 1), visiting("b", 30, 1), task("x", 30)];
    let blocks = [
        existing("a", at(4, 10, 0), at(4, 10, 30), false),
        existing("b", at(4, 10, 30), at(4, 11, 0), false),
    ];
    let p = replan(
        &tasks,
        &[busy(at(4, 9, 0), at(4, 9, 40))],
        &blocks,
        &[],
        &settings(None),
        at(4, 8, 0),
        mins(30),
    );
    assert_eq!(spans(&p, "a"), [(at(4, 10, 0), at(4, 10, 30))]);
    assert_eq!(spans(&p, "b"), [(at(4, 10, 30), at(4, 11, 0))]);
    assert_eq!(p.blocks.iter().filter(|b| b.existing.is_some()).count(), 2);
    // Nothing in the way back.
    assert_eq!(spans(&p, "x"), [(at(4, 11, 20), at(4, 11, 50))]);
}

#[test]
fn frozen_blocks_of_a_visit_are_not_pushed_apart_by_the_buffer() {
    let mut s = settings(None);
    s.buffer = mins(10);
    let tasks = [visiting("a", 15, 1), visiting("b", 30, 1)];
    let blocks = [
        existing("a", at(4, 10, 0), at(4, 10, 15), false),
        existing("b", at(4, 10, 15), at(4, 10, 45), false),
    ];
    // Both start within the frozen half hour; then a is running.
    for now in [at(4, 9, 50), at(4, 10, 5)] {
        let p = replan(&tasks, &[], &blocks, &[], &s, now, mins(30));
        assert_eq!(spans(&p, "a"), [(at(4, 10, 0), at(4, 10, 15))]);
        assert_eq!(spans(&p, "b"), [(at(4, 10, 15), at(4, 10, 45))]);
    }
}
