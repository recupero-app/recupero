//! Replanning around existing blocks. All local times are Europe/Berlin;
//! 2027-01-04 is a Monday. Working hours 09:00 to 17:00 on weekdays, no
//! buffer, 30 minutes frozen.

use jiff::civil::{date, time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_planner::{
    Avoid, Busy, Context, Day, Existing, Outcome, Plan, Rhythm, Settings, Split, Task, Travel,
    Window, replan,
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

const FREEZE: SignedDuration = SignedDuration::from_mins(30);

fn settings() -> Settings {
    let day = Day {
        windows: vec![Window {
            start: time(9, 0, 0, 0),
            end: time(17, 0, 0, 0),
        }],
        budget: None,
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
        split: Split::Yes { min_part: mins(30) },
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

fn block(uid: &str, start: Timestamp, end: Timestamp) -> Existing {
    Existing {
        uid: uid.into(),
        start,
        end,
        fixed: false,
    }
}

/// The blocks of one task: start, end and the existing block it is.
fn blocks(plan: &Plan, uid: &str) -> Vec<(Timestamp, Timestamp, Option<usize>)> {
    plan.blocks
        .iter()
        .filter(|b| b.uid == uid)
        .map(|b| (b.start, b.end, b.existing))
        .collect()
}

fn outcome(plan: &Plan, uid: &str) -> Outcome {
    plan.tasks.iter().find(|t| t.uid == uid).unwrap().outcome
}

fn run(tasks: &[Task], busy: &[Busy], existing: &[Existing], now: Timestamp) -> Plan {
    replan(tasks, busy, existing, &[], &settings(), now, FREEZE)
}

#[test]
fn a_new_task_does_not_move_existing_blocks() {
    // b sits later in the day than a fresh plan would put it.
    let existing = [block("b", at(5, 14, 0), at(5, 15, 0))];
    let p = run(&[task("a", 60), task("b", 60)], &[], &existing, at(4, 8, 0));
    assert_eq!(blocks(&p, "b"), [(at(5, 14, 0), at(5, 15, 0), Some(0))]);
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 0), at(4, 10, 0), None)]);
}

#[test]
fn a_busy_time_over_a_block_moves_only_that_block() {
    let existing = [
        block("a", at(4, 9, 0), at(4, 10, 0)),
        block("b", at(4, 10, 0), at(4, 11, 0)),
    ];
    let meeting = busy(at(4, 10, 30), at(4, 11, 30));
    let p = run(
        &[task("a", 60), task("b", 60)],
        &[meeting],
        &existing,
        at(4, 8, 0),
    );
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 0), at(4, 10, 0), Some(0))]);
    // b may be split: the half hour before the meeting, the rest after it.
    assert_eq!(
        blocks(&p, "b"),
        [
            (at(4, 10, 0), at(4, 10, 30), None),
            (at(4, 11, 30), at(4, 12, 0), None)
        ]
    );
}

#[test]
fn blocks_changed_by_hand_stay_even_over_busy_time() {
    let mut moved = block("a", at(4, 10, 0), at(4, 11, 0));
    moved.fixed = true;
    let p = run(
        &[task("a", 60)],
        &[busy(at(4, 10, 0), at(4, 11, 0))],
        &[moved],
        at(4, 8, 0),
    );
    assert_eq!(blocks(&p, "a"), [(at(4, 10, 0), at(4, 11, 0), Some(0))]);
    assert_eq!(outcome(&p, "a"), Outcome::Scheduled);
}

#[test]
fn the_near_future_is_frozen() {
    let now = at(4, 9, 0);
    // A block starting in 20 minutes stays although a fresh plan would
    // start right now; a new task does not start within 30 minutes.
    let soon = block("a", at(4, 9, 20), at(4, 9, 50));
    let p = run(
        &[task("a", 30), task("b", 30)],
        &[],
        std::slice::from_ref(&soon),
        now,
    );
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 20), at(4, 9, 50), Some(0))]);
    assert_eq!(blocks(&p, "b"), [(at(4, 9, 50), at(4, 10, 20), None)]);

    // A busy time over a frozen block removes it; the task goes after the
    // frozen time.
    let p = run(
        &[task("a", 30)],
        &[busy(at(4, 9, 15), at(4, 9, 45))],
        &[soon],
        now,
    );
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 45), at(4, 10, 15), None)]);
}

#[test]
fn closed_tasks_lose_their_future_blocks_but_not_the_running_one() {
    let existing = [
        block("done", at(4, 9, 0), at(4, 10, 0)),
        block("done", at(4, 11, 0), at(4, 12, 0)),
    ];
    let p = run(&[], &[], &existing, at(4, 9, 30));
    let kept: Vec<Option<usize>> = p.blocks.iter().map(|b| b.existing).collect();
    // The running block is part of the plan only as taken time; it is not
    // a task's block because the task is gone.
    assert_eq!(kept, Vec::<Option<usize>>::new());
    // A new task does not take the running block's time.
    let p = run(&[task("new", 30)], &[], &existing, at(4, 9, 30));
    assert_eq!(blocks(&p, "new"), [(at(4, 10, 0), at(4, 10, 30), None)]);
}

#[test]
fn a_deleted_block_is_avoided_by_its_task_only() {
    let avoid = [Avoid {
        uid: "a".into(),
        start: at(4, 9, 0),
        end: at(4, 10, 0),
    }];
    let p = replan(
        &[task("a", 60), task("b", 30)],
        &[],
        &[],
        &avoid,
        &settings(),
        at(4, 8, 0),
        FREEZE,
    );
    assert_eq!(blocks(&p, "a"), [(at(4, 10, 0), at(4, 11, 0), None)]);
    assert_eq!(blocks(&p, "b"), [(at(4, 9, 0), at(4, 9, 30), None)]);
}

#[test]
fn shorter_and_longer_tasks() {
    let existing = [
        block("a", at(4, 9, 0), at(4, 10, 0)),
        block("a", at(4, 13, 0), at(4, 14, 0)),
    ];
    // Shorter: the later block goes.
    let p = run(&[task("a", 60)], &[], &existing, at(4, 8, 0));
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 0), at(4, 10, 0), Some(0))]);
    // Longer: both stay, the rest is added.
    let p = run(&[task("a", 150)], &[], &existing, at(4, 8, 0));
    assert_eq!(
        blocks(&p, "a"),
        [
            (at(4, 9, 0), at(4, 10, 0), Some(0)),
            (at(4, 10, 0), at(4, 10, 30), None),
            (at(4, 13, 0), at(4, 14, 0), Some(1)),
        ]
    );
}

#[test]
fn an_earlier_due_date_moves_a_block_that_ends_too_late() {
    let existing = [block("a", at(5, 9, 0), at(5, 10, 0))];
    let mut a = task("a", 60);
    a.due = Some(at(4, 17, 0));
    let p = run(&[a], &[], &existing, at(4, 8, 0));
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 0), at(4, 10, 0), None)]);
    assert_eq!(outcome(&p, "a"), Outcome::Scheduled);
}

#[test]
fn due_dates_win_over_stability() {
    // Monday is full of existing blocks of a task without due date; an
    // urgent task due Monday 17:00 needs one of them.
    let existing: Vec<Existing> = (9..17)
        .map(|h| block("slow", at(4, h, 0), at(4, h + 1, 0)))
        .collect();
    let mut urgent = task("urgent", 60);
    urgent.due = Some(at(4, 17, 0));
    let p = run(&[task("slow", 480), urgent], &[], &existing, at(4, 8, 0));
    assert_eq!(outcome(&p, "urgent"), Outcome::Scheduled);
    assert_eq!(p.conflicts().count(), 0);
    assert_eq!(blocks(&p, "urgent"), [(at(4, 9, 0), at(4, 10, 0), None)]);
}

#[test]
fn a_task_that_may_not_be_split_keeps_only_a_whole_block() {
    let mut a = task("a", 90);
    a.split = Split::No;
    let existing = [block("a", at(4, 9, 0), at(4, 10, 0))];
    let p = run(&[a], &[], &existing, at(4, 8, 0));
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 0), at(4, 10, 30), None)]);
}

#[test]
fn a_block_lengthened_by_hand_pushes_the_next_ones_later() {
    // a's block was lengthened by hand to 10:30; b's frozen block at 10:15
    // and c's block at 11:00 follow.
    let mut lengthened = block("a", at(4, 9, 30), at(4, 10, 30));
    lengthened.fixed = true;
    let existing = [
        lengthened,
        block("b", at(4, 10, 15), at(4, 10, 45)),
        block("c", at(4, 10, 45), at(4, 11, 45)),
    ];
    let now = at(4, 10, 0);
    let p = run(
        &[task("a", 60), task("b", 30), task("c", 60)],
        &[],
        &existing,
        now,
    );
    assert_eq!(blocks(&p, "a"), [(at(4, 9, 30), at(4, 10, 30), Some(0))]);
    // The frozen block moves behind it with its length; the next one
    // gives way in turn.
    assert_eq!(blocks(&p, "b"), [(at(4, 10, 30), at(4, 11, 0), None)]);
    assert_eq!(blocks(&p, "c"), [(at(4, 11, 0), at(4, 12, 0), None)]);
}

#[test]
fn a_pushed_frozen_block_keeps_the_buffer() {
    let mut s = settings();
    s.buffer = mins(10);
    let mut lengthened = block("a", at(4, 9, 30), at(4, 10, 32));
    lengthened.fixed = true;
    let existing = [lengthened, block("b", at(4, 10, 15), at(4, 10, 45))];
    let p = replan(
        &[task("a", 60), task("b", 30)],
        &[],
        &existing,
        &[],
        &s,
        at(4, 10, 0),
        FREEZE,
    );
    // 10:32 plus 10 minutes of buffer, up to the grid.
    assert_eq!(blocks(&p, "b"), [(at(4, 10, 45), at(4, 11, 15), None)]);
}

#[test]
fn units_of_a_rhythm_stay_where_they_are() {
    let pomodoro = Rhythm {
        work: mins(25),
        short_break: mins(5),
        long_break: mins(15),
        long_break_after: 4,
    };
    let mut s = settings();
    s.buffer = mins(10);
    let mut a = task("a", 75);
    a.rhythm = Some(pomodoro);
    let first = replan(
        std::slice::from_ref(&a),
        &[],
        &[],
        &[],
        &s,
        at(4, 8, 0),
        FREEZE,
    );
    let existing: Vec<Existing> = first
        .blocks
        .iter()
        .map(|b| block("a", b.start, b.end))
        .collect();
    assert_eq!(existing.len(), 3);
    // Planning again keeps every unit, although the break is shorter than
    // the buffer.
    let again = replan(&[a.clone()], &[], &existing, &[], &s, at(4, 8, 0), FREEZE);
    assert!(
        again.blocks.iter().all(|b| b.existing.is_some()),
        "{again:?}"
    );
    // A block longer than a unit (from before the rhythm) is planned anew.
    let long = [block("a", at(4, 9, 0), at(4, 10, 15))];
    let p = replan(&[a], &[], &long, &[], &s, at(4, 8, 0), FREEZE);
    assert_eq!(p.blocks.len(), 3);
    assert!(p.blocks.iter().all(|b| b.existing.is_none()));
}

#[test]
fn a_block_after_the_latest_end_moves() {
    let existing = [block("a", at(5, 14, 0), at(5, 15, 0))];
    let mut a = task("a", 60);
    a.latest_end = Some(at(5, 12, 0));

    let p = run(&[a], &[], &existing, at(4, 8, 0));

    assert_eq!(blocks(&p, "a"), [(at(4, 9, 0), at(4, 10, 0), None)]);
}

#[test]
fn a_frozen_block_after_the_latest_end_is_dropped() {
    // Frozen (it starts within 30 minutes), but it would end after 10:30.
    let existing = [block("a", at(4, 10, 0), at(4, 11, 0))];
    let mut a = task("a", 60);
    a.latest_end = Some(at(4, 10, 30));

    let p = run(&[a], &[], &existing, at(4, 9, 50));

    assert_eq!(blocks(&p, "a"), []);
    assert_eq!(outcome(&p, "a"), Outcome::NoTime);
}

#[test]
fn a_frozen_block_before_the_latest_end_stays() {
    let existing = [block("a", at(4, 10, 0), at(4, 11, 0))];
    let mut a = task("a", 60);
    a.latest_end = Some(at(4, 11, 0));

    let p = run(&[a], &[], &existing, at(4, 9, 50));

    assert_eq!(blocks(&p, "a"), [(at(4, 10, 0), at(4, 11, 0), Some(0))]);
}

#[test]
fn a_block_longer_than_the_longest_part_moves() {
    let existing = [block("a", at(4, 14, 0), at(4, 16, 0))];
    let mut a = task("a", 120);
    a.max_part = Some(mins(60));

    let p = run(&[a], &[], &existing, at(4, 8, 0));

    assert_eq!(
        blocks(&p, "a"),
        [
            (at(4, 9, 0), at(4, 10, 0), None),
            (at(4, 10, 0), at(4, 11, 0), None),
        ]
    );
}

#[test]
fn blocks_within_the_longest_part_stay_even_if_the_task_may_not_be_split() {
    let existing = [
        block("a", at(4, 14, 0), at(4, 15, 0)),
        block("a", at(5, 14, 0), at(5, 15, 0)),
    ];
    let mut a = task("a", 120);
    a.split = Split::No;
    a.max_part = Some(mins(60));

    let p = run(&[a], &[], &existing, at(4, 8, 0));

    assert_eq!(
        blocks(&p, "a"),
        [
            (at(4, 14, 0), at(4, 15, 0), Some(0)),
            (at(5, 14, 0), at(5, 15, 0), Some(1)),
        ]
    );
}

#[test]
fn a_block_outside_the_window_moves_into_it() {
    let existing = [block("a", at(4, 9, 0), at(4, 10, 0))];
    let mut a = task("a", 60);
    a.window = Some(Window {
        start: time(13, 0, 0, 0),
        end: time(17, 0, 0, 0),
    });

    let p = run(&[a], &[], &existing, at(4, 8, 0));

    assert_eq!(blocks(&p, "a"), [(at(4, 13, 0), at(4, 14, 0), None)]);
}

/// Monday 09:00 to 17:00 full of hourly blocks of `uid`.
fn monday_full_of(uid: &str) -> Vec<Existing> {
    (9..17)
        .map(|h| block(uid, at(4, h, 0), at(4, h + 1, 0)))
        .collect()
}

fn with_priority(mut task: Task, priority: u8) -> Task {
    task.priority = Some(priority);
    task
}

#[test]
fn a_rebooked_task_of_higher_priority_takes_the_slot_of_a_lower_one() {
    let existing = monday_full_of("low");
    let low = with_priority(task("low", 480), 5);
    let high = with_priority(task("high", 60), 1);

    let p = run(&[low, high], &[], &existing, at(4, 8, 0));

    assert_eq!(blocks(&p, "high"), [(at(4, 9, 0), at(4, 10, 0), None)]);
    // low keeps its other blocks; the hour it lost goes to Tuesday.
    let mut low_blocks: Vec<_> = (10..17)
        .map(|h| {
            (
                at(4, h, 0),
                at(4, h + 1, 0),
                Some(usize::try_from(h - 9).unwrap()),
            )
        })
        .collect();
    low_blocks.push((at(5, 9, 0), at(5, 10, 0), None));
    assert_eq!(blocks(&p, "low"), low_blocks);
    assert_eq!(p.conflicts().count(), 0);
}

#[test]
fn equal_priorities_keep_their_places() {
    let existing = monday_full_of("first");
    let first = with_priority(task("first", 480), 3);
    let second = with_priority(task("second", 60), 3);

    let p = run(&[first, second], &[], &existing, at(4, 8, 0));

    let kept: Vec<Option<usize>> = blocks(&p, "first").iter().map(|b| b.2).collect();
    assert_eq!(kept, (0..8).map(Some).collect::<Vec<_>>());
    assert_eq!(blocks(&p, "second"), [(at(5, 9, 0), at(5, 10, 0), None)]);
}

#[test]
fn running_frozen_and_hand_edited_blocks_stay_for_a_higher_priority() {
    let mut edited = block("low", at(4, 10, 30), at(4, 11, 0));
    edited.fixed = true;
    let existing = [
        block("low", at(4, 9, 30), at(4, 10, 0)),
        block("low", at(4, 10, 0), at(4, 10, 30)),
        edited,
        block("low", at(4, 11, 0), at(4, 11, 30)),
    ];
    let low = with_priority(task("low", 120), 5);
    let high = with_priority(task("high", 30), 1);

    // 09:40: the first block runs, the second starts within the frozen
    // half hour, the third was changed by hand.
    let p = run(&[low, high], &[], &existing, at(4, 9, 40));

    assert_eq!(
        blocks(&p, "low"),
        [
            (at(4, 9, 30), at(4, 10, 0), Some(0)),
            (at(4, 10, 0), at(4, 10, 30), Some(1)),
            (at(4, 10, 30), at(4, 11, 0), Some(2)),
            (at(4, 11, 30), at(4, 12, 0), None),
        ]
    );
    assert_eq!(blocks(&p, "high"), [(at(4, 11, 0), at(4, 11, 30), None)]);
}

#[test]
fn a_due_date_beats_priority() {
    // Monday is just enough for a task of low priority due Monday 17:00.
    let existing = monday_full_of("due");
    let mut due = with_priority(task("due", 480), 5);
    due.due = Some(at(4, 17, 0));
    let high = with_priority(task("high", 60), 1);

    let p = run(&[due, high], &[], &existing, at(4, 8, 0));

    let kept: Vec<Option<usize>> = blocks(&p, "due").iter().map(|b| b.2).collect();
    assert_eq!(kept, (0..8).map(Some).collect::<Vec<_>>());
    assert_eq!(blocks(&p, "high"), [(at(5, 9, 0), at(5, 10, 0), None)]);
    assert_eq!(p.conflicts().count(), 0);
}

#[test]
fn a_block_of_higher_priority_moves_ahead_of_lower_ones() {
    // high's block is on Tuesday behind a Monday of blocks of low
    // priority, for example because its priority was raised.
    let mut existing = monday_full_of("low");
    existing.push(block("high", at(5, 9, 0), at(5, 10, 0)));
    let low = with_priority(task("low", 480), 5);
    let high = with_priority(task("high", 60), 1);

    let p = run(&[low, high], &[], &existing, at(4, 8, 0));

    assert_eq!(blocks(&p, "high"), [(at(4, 9, 0), at(4, 10, 0), None)]);
    assert_eq!(
        blocks(&p, "low").last(),
        Some(&(at(5, 9, 0), at(5, 10, 0), None))
    );
}

#[test]
fn a_free_gap_alone_does_not_move_a_block() {
    // Monday morning is free, but no block of lower priority is in the
    // way: high stays on Tuesday.
    let existing = [
        block("high", at(5, 9, 0), at(5, 10, 0)),
        block("low", at(4, 13, 0), at(4, 14, 0)),
    ];
    let low = with_priority(task("low", 60), 5);
    let high = with_priority(task("high", 60), 1);

    let p = run(&[low, high], &[], &existing, at(4, 8, 0));

    assert_eq!(blocks(&p, "high"), [(at(5, 9, 0), at(5, 10, 0), Some(0))]);
    assert_eq!(blocks(&p, "low"), [(at(4, 13, 0), at(4, 14, 0), Some(1))]);
}
