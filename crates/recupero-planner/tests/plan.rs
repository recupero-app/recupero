//! Table tests for the planner. All local times are Europe/Berlin;
//! 2027-01-04 is a Monday.

use jiff::civil::{Date, date, time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_planner::{
    Busy, Context, Day, Outcome, Plan, Rhythm, Settings, Split, Task, Travel, Window, plan,
};

fn tz() -> TimeZone {
    TimeZone::get("Europe/Berlin").unwrap()
}

/// Local time on a day in January 2027.
fn at(day: i8, h: i8, m: i8) -> Timestamp {
    on(date(2027, 1, day), h, m)
}

fn on(d: Date, h: i8, m: i8) -> Timestamp {
    tz().to_timestamp(d.to_datetime(time(h, m, 0, 0))).unwrap()
}

fn mins(m: i64) -> SignedDuration {
    SignedDuration::from_mins(m)
}

fn window(from: (i8, i8), to: (i8, i8)) -> Window {
    Window {
        start: time(from.0, from.1, 0, 0),
        end: time(to.0, to.1, 0, 0),
    }
}

/// Monday to Friday with the given windows and budget, weekend off.
fn weekdays(id: &str, windows: &[Window], budget: Option<i64>) -> Context {
    let day = Day {
        windows: windows.to_vec(),
        budget: budget.map(mins),
    };
    let off = Day::default();
    Context {
        id: id.into(),
        week: [
            day.clone(),
            day.clone(),
            day.clone(),
            day.clone(),
            day,
            off.clone(),
            off,
        ],
    }
}

fn settings() -> Settings {
    Settings {
        time_zone: tz(),
        horizon_days: 7,
        min_block: mins(15),
        buffer: SignedDuration::ZERO,
        contexts: vec![weekdays("work", &[window((9, 0), (17, 0))], None)],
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

fn busy(start: Timestamp, end: Timestamp) -> Busy {
    Busy {
        start,
        end,
        budget_of: vec![],
        travel: false,
    }
}

/// The blocks of one task.
fn blocks(plan: &Plan, uid: &str) -> Vec<(Timestamp, Timestamp)> {
    plan.blocks
        .iter()
        .filter(|b| b.uid == uid)
        .map(|b| (b.start, b.end))
        .collect()
}

fn outcome(plan: &Plan, uid: &str) -> Outcome {
    plan.tasks.iter().find(|t| t.uid == uid).unwrap().outcome
}

#[test]
fn earliest_fit_on_the_grid() {
    let p = plan(&[task("a", 60)], &[], &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "a"), vec![(at(4, 9, 0), at(4, 10, 0))]);
    assert_eq!(outcome(&p, "a"), Outcome::Scheduled);

    // Inside a window, the start is rounded up to five minutes.
    let p = plan(&[task("a", 60)], &[], &settings(), at(4, 9, 52));
    assert_eq!(blocks(&p, "a"), vec![(at(4, 9, 55), at(4, 10, 55))]);
}

#[test]
fn horizon_ends_at_midnight_after_the_last_day() {
    let p = plan(&[], &[], &settings(), at(4, 8, 0));
    assert_eq!(p.end, at(11, 0, 0));
}

#[test]
fn no_free_time() {
    let all = busy(at(1, 0, 0), at(20, 0, 0));
    let mut due = task("due", 30);
    due.due = Some(at(6, 12, 0));
    let mut later = task("later", 30);
    later.due = Some(at(19, 12, 0));
    let tasks = [due, later, task("none", 30)];

    let p = plan(&tasks, &[all], &settings(), at(4, 8, 0));
    assert_eq!(p.blocks, []);
    let expected = [
        ("due", Outcome::NoTime),
        ("later", Outcome::Deferred),
        ("none", Outcome::Deferred),
    ];
    for (name, want) in expected {
        assert_eq!(outcome(&p, name), want, "{name}");
    }
    assert_eq!(p.conflicts().count(), 1);
}

/// Busy all week except 09:00-10:00 and 11:00-12:00 every day.
fn one_hour_gaps() -> Vec<Busy> {
    (4..=8)
        .flat_map(|d| {
            [
                busy(at(d, 10, 0), at(d, 11, 0)),
                busy(at(d, 12, 0), at(d, 17, 0)),
            ]
        })
        .collect()
}

#[test]
fn task_longer_than_any_gap() {
    let mut whole = task("whole", 120);
    whole.due = Some(at(8, 17, 0));
    let p = plan(&[whole.clone()], &one_hour_gaps(), &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "whole"), []);
    assert_eq!(outcome(&p, "whole"), Outcome::NoTime);

    // Split, it fills the first two gaps.
    whole.split = Split::Yes { min_part: mins(30) };
    let p = plan(&[whole], &one_hour_gaps(), &settings(), at(4, 8, 0));
    assert_eq!(
        blocks(&p, "whole"),
        vec![(at(4, 9, 0), at(4, 10, 0)), (at(4, 11, 0), at(4, 12, 0))]
    );
    assert_eq!(outcome(&p, "whole"), Outcome::Scheduled);
}

#[test]
fn split_never_leaves_a_part_shorter_than_the_minimum() {
    let mut t = task("t", 80);
    t.split = Split::Yes { min_part: mins(30) };
    let p = plan(&[t], &one_hour_gaps(), &settings(), at(4, 8, 0));
    // 60 + 20 would leave 20 < 30: it becomes 50 + 30.
    assert_eq!(
        blocks(&p, "t"),
        vec![(at(4, 9, 0), at(4, 9, 50)), (at(4, 11, 0), at(4, 11, 30))]
    );
}

#[test]
fn gaps_below_the_minimum_block_are_skipped() {
    let b = [busy(at(4, 9, 10), at(4, 12, 0))];
    let p = plan(&[task("a", 5)], &b, &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "a"), vec![(at(4, 12, 0), at(4, 12, 5))]);
}

#[test]
fn buffer_around_busy_time_and_blocks() {
    let mut s = settings();
    s.buffer = mins(10);
    let b = [busy(at(4, 10, 0), at(4, 11, 0))];
    let p = plan(&[task("a", 45), task("b", 45)], &b, &s, at(4, 8, 0));
    assert_eq!(blocks(&p, "a"), vec![(at(4, 9, 0), at(4, 9, 45))]);
    assert_eq!(blocks(&p, "b"), vec![(at(4, 11, 10), at(4, 11, 55))]);
}

#[test]
fn earliest_start_is_respected() {
    let mut t = task("t", 30);
    t.earliest_start = Some(at(6, 14, 2));
    let p = plan(&[t], &[], &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "t"), vec![(at(6, 14, 5), at(6, 14, 35))]);
}

#[test]
fn overdue_goes_first_and_is_no_conflict() {
    let mut old = task("old", 30);
    old.due = Some(at(1, 12, 0));
    old.priority = Some(9);
    let mut important = task("important", 30);
    important.priority = Some(1);
    let p = plan(&[important, old], &[], &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "old"), vec![(at(4, 9, 0), at(4, 9, 30))]);
    assert_eq!(blocks(&p, "important"), vec![(at(4, 9, 30), at(4, 10, 0))]);
    let old = p.tasks.iter().find(|t| t.uid == "old").unwrap();
    assert!(old.overdue);
    assert_eq!(old.outcome, Outcome::Scheduled);
    assert_eq!(p.conflicts().count(), 0);
}

#[test]
fn priority_goes_first_only_if_no_deadline_breaks() {
    let mut important = task("important", 240);
    important.priority = Some(1);
    let mut deadline = task("deadline", 120);
    deadline.priority = Some(9);

    // Due 17:00: there is room for both, priority wins.
    deadline.due = Some(at(4, 17, 0));
    let p = plan(
        &[important.clone(), deadline.clone()],
        &[],
        &settings(),
        at(4, 8, 0),
    );
    assert_eq!(blocks(&p, "important"), vec![(at(4, 9, 0), at(4, 13, 0))]);
    assert_eq!(blocks(&p, "deadline"), vec![(at(4, 13, 0), at(4, 15, 0))]);

    // Due 13:00: priority first would break it, so the deadline goes first.
    deadline.due = Some(at(4, 13, 0));
    let p = plan(&[important, deadline], &[], &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "deadline"), vec![(at(4, 9, 0), at(4, 11, 0))]);
    assert_eq!(blocks(&p, "important"), vec![(at(4, 11, 0), at(4, 15, 0))]);
    assert_eq!(p.conflicts().count(), 0);
}

#[test]
fn a_lost_deadline_does_not_cost_another_one() {
    // Monday is full; Tuesday 09:00-17:00 is all there is before Wednesday.
    let monday = busy(at(4, 0, 0), at(5, 0, 0));
    let mut lost = task("lost", 360);
    lost.due = Some(at(4, 17, 0));
    lost.priority = Some(1);
    let mut kept = task("kept", 240);
    kept.due = Some(at(5, 17, 0));
    kept.priority = Some(5);
    let mut s = settings();
    s.horizon_days = 2;

    // "lost" is late whatever happens; it must not take Tuesday from
    // "kept", even with the higher priority.
    let p = plan(&[lost, kept], &[monday], &s, at(4, 8, 0));
    assert_eq!(blocks(&p, "kept"), vec![(at(5, 9, 0), at(5, 13, 0))]);
    assert_eq!(outcome(&p, "kept"), Outcome::Scheduled);
    assert_eq!(outcome(&p, "lost"), Outcome::NoTime);
}

#[test]
fn a_deadline_that_cannot_hold_is_planned_late() {
    let mut t = task("t", 180);
    t.due = Some(at(4, 10, 0));
    let p = plan(&[t], &[], &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "t"), vec![(at(4, 9, 0), at(4, 12, 0))]);
    assert_eq!(outcome(&p, "t"), Outcome::Late);
}

#[test]
fn equal_tasks_by_due_then_uid() {
    let mut x = task("x", 30);
    x.due = Some(at(8, 12, 0));
    let mut y = task("y", 30);
    y.due = Some(at(5, 12, 0));
    let p = plan(
        &[task("b", 30), task("a", 30), x, y],
        &[],
        &settings(),
        at(4, 8, 0),
    );
    let order: Vec<&str> = p.blocks.iter().map(|b| b.uid.as_str()).collect();
    assert_eq!(order, ["y", "x", "a", "b"]);
}

#[test]
fn deterministic_whatever_the_input_order() {
    let mut tasks: Vec<Task> = (0..8)
        .map(|i| {
            let mut t = task(&format!("t{i}"), 30 + 15 * i);
            t.priority = Some(u8::try_from(i % 3).unwrap() + 1);
            t.due = (i % 2 == 0).then(|| at(5 + i8::try_from(i).unwrap() / 2, 15, 0));
            t.split = Split::Yes { min_part: mins(30) };
            t
        })
        .collect();
    let first = plan(&tasks, &one_hour_gaps(), &settings(), at(4, 8, 0));
    tasks.reverse();
    let second = plan(&tasks, &one_hour_gaps(), &settings(), at(4, 8, 0));
    assert_eq!(first.blocks, second.blocks);
}

#[test]
fn daily_budget_counts_busy_time_and_blocks() {
    let mut s = settings();
    s.contexts = vec![weekdays("work", &[window((8, 0), (18, 0))], Some(510))];
    // Seven hours of meetings that count for work, one that does not.
    let mut meetings = busy(at(4, 8, 0), at(4, 15, 0));
    meetings.budget_of = vec![0];
    let dentist = busy(at(4, 15, 0), at(4, 15, 30));
    let mut t = task("t", 180);
    t.split = Split::Yes { min_part: mins(30) };

    let p = plan(&[t], &[meetings, dentist], &s, at(4, 7, 0));
    // 8.5 h - 7 h = 1.5 h left on Monday, the rest on Tuesday.
    assert_eq!(
        blocks(&p, "t"),
        vec![(at(4, 15, 30), at(4, 17, 0)), (at(5, 8, 0), at(5, 9, 30))]
    );
}

#[test]
fn busy_time_outside_the_working_hours_counts_toward_the_budget() {
    let mut s = settings();
    s.contexts = vec![weekdays("work", &[window((9, 0), (17, 0))], Some(480))];
    let counted = |start, end| Busy {
        budget_of: vec![0],
        ..busy(start, end)
    };
    // Monday: two hours, one of them before work, and a dinner of three.
    // Until midnight one more hour, the rest of it is Tuesday's.
    let events = [
        counted(at(4, 8, 0), at(4, 10, 0)),
        counted(at(4, 18, 0), at(4, 21, 0)),
        counted(at(4, 23, 0), at(5, 1, 0)),
    ];
    let mut t = task("t", 180);
    t.split = Split::Yes { min_part: mins(30) };

    let p = plan(&[t], &events, &s, at(4, 7, 0));

    // 8 h - 6 h = 2 h left on Monday.
    assert_eq!(
        blocks(&p, "t"),
        vec![(at(4, 10, 0), at(4, 12, 0)), (at(5, 9, 0), at(5, 10, 0))]
    );
    // Tuesday: 8 h - 1 h.
    let mut long = task("long", 480);
    long.split = Split::Yes { min_part: mins(30) };
    let p = plan(&[long], &events[2..], &s, at(5, 0, 30));
    assert_eq!(
        blocks(&p, "long"),
        vec![(at(5, 9, 0), at(5, 16, 0)), (at(6, 9, 0), at(6, 10, 0))]
    );
}

#[test]
fn blocks_count_toward_the_budget() {
    let mut s = settings();
    s.contexts = vec![weekdays("work", &[window((8, 0), (18, 0))], Some(120))];
    let p = plan(&[task("a", 90), task("b", 60)], &[], &s, at(4, 7, 0));
    assert_eq!(blocks(&p, "a"), vec![(at(4, 8, 0), at(4, 9, 30))]);
    assert_eq!(blocks(&p, "b"), vec![(at(5, 8, 0), at(5, 9, 0))]);
}

#[test]
fn each_context_uses_its_own_hours() {
    let mut s = settings();
    let mut private = weekdays("private", &[window((18, 0), (21, 0))], None);
    private.week[5].windows = vec![window((10, 0), (16, 0))];
    s.contexts.push(private);
    let mut shopping = task("shopping", 60);
    shopping.context = 1;
    let p = plan(&[shopping, task("report", 60)], &[], &s, at(4, 8, 0));
    assert_eq!(blocks(&p, "report"), vec![(at(4, 9, 0), at(4, 10, 0))]);
    assert_eq!(blocks(&p, "shopping"), vec![(at(4, 18, 0), at(4, 19, 0))]);

    // Busy time from any calendar blocks every context.
    let evening = busy(at(4, 17, 0), at(4, 22, 0));
    let mut shopping = task("shopping", 60);
    shopping.context = 1;
    let p = plan(&[shopping], &[evening], &s, at(4, 8, 0));
    assert_eq!(blocks(&p, "shopping"), vec![(at(5, 18, 0), at(5, 19, 0))]);
}

#[test]
fn clock_change_in_spring() {
    // 2027-03-28 (Sunday): 02:00 CET becomes 03:00 CEST.
    let sunday = date(2027, 3, 28);
    let mut s = settings();
    let mut night = Context {
        id: "night".into(),
        week: Default::default(),
    };
    night.week[6].windows = vec![window((1, 30), (3, 30))];
    s.contexts = vec![night];
    s.horizon_days = 1;
    let now = on(sunday, 0, 0);

    // The window is two hours on the clock but one hour long.
    let p = plan(&[task("long", 90)], &[], &s, now);
    assert_eq!(outcome(&p, "long"), Outcome::Deferred);
    let p = plan(&[task("fits", 60)], &[], &s, now);
    assert_eq!(
        blocks(&p, "fits"),
        vec![(on(sunday, 1, 30), on(sunday, 3, 30))]
    );
    assert_eq!(p.blocks[0].end.duration_since(p.blocks[0].start), mins(60));
}

#[test]
fn clock_change_keeps_local_hours() {
    // Friday before is CET (UTC+1), Monday after is CEST (UTC+2).
    let s = settings();
    let now = on(date(2027, 3, 26), 17, 30);
    let p = plan(&[task("t", 60)], &[], &s, now);
    let monday = date(2027, 3, 29);
    assert_eq!(blocks(&p, "t"), vec![(on(monday, 9, 0), on(monday, 10, 0))]);
    assert_eq!(on(monday, 9, 0).to_string(), "2027-03-29T07:00:00Z");
}

#[test]
fn clock_change_in_autumn() {
    // 2027-10-31 (Sunday): 03:00 CEST becomes 02:00 CET; 02:00-03:00 twice.
    let sunday = date(2027, 10, 31);
    let mut s = settings();
    let mut night = Context {
        id: "night".into(),
        week: Default::default(),
    };
    night.week[6].windows = vec![window((1, 30), (3, 30))];
    s.contexts = vec![night];
    s.horizon_days = 1;
    let p = plan(&[task("t", 180)], &[], &s, on(sunday, 0, 0));
    // Three real hours fit into 01:30-03:30 on that night.
    assert_eq!(outcome(&p, "t"), Outcome::Scheduled);
    assert_eq!(p.blocks[0].end.duration_since(p.blocks[0].start), mins(180));
}

#[test]
fn ignores_tasks_without_duration_or_context() {
    let mut nowhere = task("nowhere", 30);
    nowhere.context = 5;
    let p = plan(&[task("zero", 0), nowhere], &[], &settings(), at(4, 8, 0));
    assert_eq!(p.blocks, []);
    assert_eq!(outcome(&p, "zero"), Outcome::Scheduled);
    assert_eq!(outcome(&p, "nowhere"), Outcome::Deferred);
}

/// Pomodoro: 25 minutes of work, 5 of break, 15 after four units.
fn pomodoro() -> Rhythm {
    Rhythm {
        work: mins(25),
        short_break: mins(5),
        long_break: mins(15),
        long_break_after: 4,
    }
}

#[test]
fn a_rhythm_plans_units_with_breaks() {
    let mut s = settings();
    s.buffer = mins(10);
    let mut a = task("a", 150);
    a.rhythm = Some(pomodoro());
    let p = plan(&[a, task("b", 30)], &[], &s, at(4, 8, 0));
    // Five units in a row: the short break between them, the long one
    // after the fourth; the breaks stay free.
    assert_eq!(
        blocks(&p, "a"),
        [
            (at(4, 9, 0), at(4, 9, 25)),
            (at(4, 9, 30), at(4, 9, 55)),
            (at(4, 10, 0), at(4, 10, 25)),
            (at(4, 10, 30), at(4, 10, 55)),
            (at(4, 11, 10), at(4, 11, 35)),
            (at(4, 11, 40), at(4, 12, 5)),
        ]
    );
    // Toward other work the buffer applies.
    assert_eq!(blocks(&p, "b"), [(at(4, 12, 15), at(4, 12, 45))]);
    assert_eq!(outcome(&p, "a"), Outcome::Scheduled);
}

#[test]
fn a_short_rest_joins_the_last_unit() {
    let mut a = task("a", 60);
    a.rhythm = Some(pomodoro());
    let p = plan(&[a], &[], &settings(), at(4, 8, 0));
    // 25 + 35: a rest of 10 minutes is shorter than the minimum block.
    assert_eq!(
        blocks(&p, "a"),
        [(at(4, 9, 0), at(4, 9, 25)), (at(4, 9, 30), at(4, 10, 5))]
    );
}

#[test]
fn units_go_whole_into_gaps_and_breaks_do_not_use_the_budget() {
    let mut s = settings();
    s.contexts = vec![weekdays("work", &[window((9, 0), (17, 0))], Some(60))];
    let mut a = task("a", 100);
    a.rhythm = Some(pomodoro());
    // A 20 minute gap at 09:00 is too short for a unit.
    let meeting = busy(at(4, 9, 20), at(4, 10, 0));
    let p = plan(&[a], &[meeting], &s, at(4, 8, 0));
    // Two units fit Monday's hour of budget (the break does not count),
    // the rest goes to Tuesday.
    assert_eq!(
        blocks(&p, "a"),
        [
            (at(4, 10, 0), at(4, 10, 25)),
            (at(4, 10, 30), at(4, 10, 55)),
            (at(5, 9, 0), at(5, 9, 25)),
            (at(5, 9, 30), at(5, 9, 55)),
        ]
    );
}

#[test]
fn the_longest_part_splits_a_task_that_may_not_be_split() {
    let mut s = settings();
    s.buffer = mins(10);
    let mut long = task("long", 120);
    long.max_part = Some(mins(45));
    let mut short = task("short", 30);
    short.max_part = Some(mins(45));

    let p = plan(&[long, short], &[], &s, at(4, 8, 0));

    // The parts follow each other in the same gap, the buffer between them.
    assert_eq!(
        blocks(&p, "long"),
        vec![
            (at(4, 9, 0), at(4, 9, 45)),
            (at(4, 9, 55), at(4, 10, 40)),
            (at(4, 10, 50), at(4, 11, 20)),
        ]
    );
    assert_eq!(blocks(&p, "short"), vec![(at(4, 11, 30), at(4, 12, 0))]);
    assert_eq!(outcome(&p, "long"), Outcome::Scheduled);
}

#[test]
fn the_longest_part_leaves_a_rest_that_can_still_be_a_part() {
    let mut a = task("a", 50);
    a.split = Split::Yes { min_part: mins(15) };
    a.max_part = Some(mins(45));
    // 25 minutes with parts of at most 20: the shortest part drops to 10.
    let mut b = task("b", 25);
    b.max_part = Some(mins(20));

    let p = plan(&[a, b], &[], &settings(), at(4, 8, 0));

    assert_eq!(
        blocks(&p, "a"),
        vec![(at(4, 9, 0), at(4, 9, 35)), (at(4, 9, 35), at(4, 9, 50))]
    );
    assert_eq!(
        blocks(&p, "b"),
        vec![(at(4, 9, 50), at(4, 10, 5)), (at(4, 10, 5), at(4, 10, 15))]
    );
}

#[test]
fn the_longest_part_is_ignored_with_a_rhythm_or_travel() {
    let mut units = task("units", 50);
    units.rhythm = Some(pomodoro());
    units.max_part = Some(mins(15));
    let mut errand = task("errand", 60);
    errand.travel = Travel {
        before: mins(10),
        after: mins(10),
        place: None,
    };
    errand.max_part = Some(mins(15));
    errand.earliest_start = Some(at(5, 0, 0));

    let p = plan(&[units, errand], &[], &settings(), at(4, 8, 0));

    assert_eq!(
        blocks(&p, "units"),
        vec![(at(4, 9, 0), at(4, 9, 25)), (at(4, 9, 30), at(4, 9, 55))]
    );
    assert_eq!(blocks(&p, "errand"), vec![(at(5, 9, 10), at(5, 10, 10))]);
}

#[test]
fn a_window_narrows_the_working_hours() {
    let mut afternoon = task("afternoon", 60);
    afternoon.window = Some(window((13, 0), (15, 0)));
    // Only 09:00 to 09:30 of 07:00 to 09:30 lies in the working hours.
    let mut early = task("early", 60);
    early.split = Split::Yes { min_part: mins(15) };
    early.window = Some(window((7, 0), (9, 30)));

    let p = plan(&[afternoon, early], &[], &settings(), at(4, 8, 0));

    assert_eq!(blocks(&p, "afternoon"), vec![(at(4, 13, 0), at(4, 14, 0))]);
    assert_eq!(
        blocks(&p, "early"),
        vec![(at(4, 9, 0), at(4, 9, 30)), (at(5, 9, 0), at(5, 9, 30))]
    );
}

#[test]
fn a_window_holds_the_travel_too() {
    let mut errand = task("errand", 60);
    errand.travel = Travel {
        before: mins(15),
        after: mins(15),
        place: None,
    };
    errand.window = Some(window((10, 0), (11, 30)));

    let p = plan(&[errand], &[], &settings(), at(4, 8, 0));

    assert_eq!(blocks(&p, "errand"), vec![(at(4, 10, 15), at(4, 11, 15))]);
}

#[test]
fn nothing_ends_after_the_latest_end() {
    let mut whole = task("whole", 120);
    whole.latest_end = Some(at(4, 10, 0));
    let mut split = task("split", 120);
    split.split = Split::Yes { min_part: mins(30) };
    split.latest_end = Some(at(4, 10, 0));

    let p = plan(&[whole, split], &[], &settings(), at(4, 8, 0));

    assert_eq!(blocks(&p, "whole"), vec![]);
    assert_eq!(outcome(&p, "whole"), Outcome::NoTime);
    assert_eq!(blocks(&p, "split"), vec![(at(4, 9, 0), at(4, 10, 0))]);
    assert_eq!(outcome(&p, "split"), Outcome::NoTime);
}

#[test]
fn a_latest_end_after_the_horizon_loses_nothing_yet() {
    let mut later = task("later", 60);
    later.latest_end = Some(at(20, 0, 0));
    let all = busy(at(4, 0, 0), at(20, 0, 0));

    let p = plan(&[later], &[all], &settings(), at(4, 8, 0));

    assert_eq!(outcome(&p, "later"), Outcome::Deferred);
}

#[test]
fn the_latest_end_counts_the_travel() {
    let mut errand = task("errand", 60);
    errand.travel = Travel {
        before: mins(15),
        after: mins(15),
        place: None,
    };

    errand.latest_end = Some(at(4, 10, 30));
    let p = plan(&[errand.clone()], &[], &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "errand"), vec![(at(4, 9, 15), at(4, 10, 15))]);

    errand.latest_end = Some(at(4, 10, 25));
    let p = plan(&[errand], &[], &settings(), at(4, 8, 0));
    assert_eq!(blocks(&p, "errand"), vec![]);
}

#[test]
fn priority_does_not_push_a_task_past_its_latest_end() {
    let mut important = task("important", 240);
    important.priority = Some(1);
    // Due on Friday, but it must be done by 13:00 today; once without a
    // due date at all.
    let mut today = task("today", 120);
    today.priority = Some(9);
    today.due = Some(at(8, 17, 0));
    today.latest_end = Some(at(4, 13, 0));
    let undated = Task {
        due: None,
        ..today.clone()
    };

    for t in [today, undated] {
        let p = plan(&[important.clone(), t], &[], &settings(), at(4, 8, 0));
        assert_eq!(blocks(&p, "today"), vec![(at(4, 9, 0), at(4, 11, 0))]);
        assert_eq!(blocks(&p, "important"), vec![(at(4, 11, 0), at(4, 15, 0))]);
        assert_eq!(p.conflicts().count(), 0);
    }
}

/// Always split into parts of 30 minutes.
fn always(uid: &str, minutes: i64) -> Task {
    Task {
        split: Split::Always { part: mins(30) },
        ..task(uid, minutes)
    }
}

/// The lengths of a task's blocks in minutes, by start.
fn lengths(plan: &Plan, uid: &str) -> Vec<i64> {
    blocks(plan, uid)
        .iter()
        .map(|(s, e)| e.duration_since(*s).as_mins())
        .collect()
}

#[test]
fn always_split_cuts_exact_parts_with_the_buffer_between_them() {
    let mut s = settings();
    s.buffer = mins(10);

    let p = plan(&[always("a", 100)], &[], &s, at(4, 8, 0));

    // The rest of 10 minutes joins the last part.
    assert_eq!(
        blocks(&p, "a"),
        vec![
            (at(4, 9, 0), at(4, 9, 30)),
            (at(4, 9, 40), at(4, 10, 10)),
            (at(4, 10, 20), at(4, 11, 0)),
        ]
    );
    assert_eq!(outcome(&p, "a"), Outcome::Scheduled);
}

#[test]
fn always_split_lengths() {
    for (minutes, want) in [
        (180, vec![30; 6]),
        (60, vec![30, 30]),
        // Too short for two parts: one block.
        (59, vec![59]),
        (30, vec![30]),
        (20, vec![20]),
        (89, vec![30, 59]),
    ] {
        let p = plan(&[always("a", minutes)], &[], &settings(), at(4, 8, 0));
        assert_eq!(lengths(&p, "a"), want, "{minutes} min");
    }
}

#[test]
fn always_split_never_exceeds_the_longest_part() {
    for (minutes, max, want) in [
        // The rest still fits into the last block.
        (100, 45, vec![30, 30, 40]),
        // It does not: it is a block of its own.
        (110, 45, vec![30, 30, 30, 20]),
        (100, 30, vec![30, 30, 30, 10]),
        // A longest part below the shortest one is the length.
        (60, 20, vec![20, 20, 20]),
    ] {
        let mut a = always("a", minutes);
        a.max_part = Some(mins(max));
        let p = plan(&[a], &[], &settings(), at(4, 8, 0));
        assert_eq!(lengths(&p, "a"), want, "{minutes} min, at most {max}");
    }
}

#[test]
fn always_split_is_ignored_with_a_rhythm_or_travel() {
    let mut units = always("units", 50);
    units.rhythm = Some(pomodoro());
    let mut errand = always("errand", 90);
    errand.travel = Travel {
        before: mins(10),
        after: mins(10),
        place: None,
    };

    let p = plan(&[units, errand], &[], &settings(), at(4, 8, 0));

    assert_eq!(lengths(&p, "units"), [25, 25]);
    assert_eq!(lengths(&p, "errand"), [90]);
}

#[test]
fn always_split_goes_on_the_next_day_when_the_budget_is_used_up() {
    let mut s = settings();
    s.contexts = vec![weekdays("work", &[window((9, 0), (17, 0))], Some(75))];

    let p = plan(&[always("a", 100)], &[], &s, at(4, 8, 0));

    // 15 minutes are left on Monday, too short for the last part.
    assert_eq!(
        blocks(&p, "a"),
        vec![
            (at(4, 9, 0), at(4, 9, 30)),
            (at(4, 9, 30), at(4, 10, 0)),
            (at(5, 9, 0), at(5, 9, 40)),
        ]
    );
}

#[test]
fn always_split_keeps_a_due_date_ahead_of_priority() {
    let mut due = always("due", 420);
    due.due = Some(at(4, 17, 0));
    due.priority = Some(9);
    let mut high = always("high", 120);
    high.priority = Some(1);

    let p = plan(&[due, high], &[], &settings(), at(4, 8, 0));

    assert_eq!(lengths(&p, "due"), [30; 14]);
    assert_eq!(lengths(&p, "high"), [30; 4]);
    assert_eq!(p.conflicts().count(), 0);
}

#[test]
fn always_split_without_a_length_is_one_block() {
    let mut a = task("a", 60);
    a.split = Split::Always {
        part: SignedDuration::ZERO,
    };
    let p = plan(&[a], &[], &settings(), at(4, 8, 0));
    assert_eq!(lengths(&p, "a"), [60]);
}

#[test]
fn parts_in_two_windows_keep_the_buffer() {
    let mut s = settings();
    s.contexts = vec![weekdays(
        "work",
        &[window((9, 0), (12, 0)), window((12, 5), (17, 0))],
        None,
    )];
    s.buffer = mins(15);
    let mut t = task("t", 240);
    t.split = Split::Yes { min_part: mins(30) };

    let p = plan(&[t], &[], &s, at(4, 8, 0));

    assert_eq!(
        blocks(&p, "t"),
        vec![(at(4, 9, 0), at(4, 12, 0)), (at(4, 12, 15), at(4, 13, 15))]
    );
}

#[test]
fn units_without_breaks_stay_on_the_grid() {
    let mut t = task("t", 56);
    t.rhythm = Some(Rhythm {
        work: mins(28),
        short_break: SignedDuration::ZERO,
        long_break: SignedDuration::ZERO,
        long_break_after: 0,
    });

    let p = plan(&[t], &[], &settings(), at(4, 9, 0));

    let starts: Vec<_> = blocks(&p, "t").iter().map(|b| b.0).collect();
    assert_eq!(starts, vec![at(4, 9, 0), at(4, 9, 30)]);
}
