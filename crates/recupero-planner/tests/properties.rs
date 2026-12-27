//! Rules every plan must keep, checked with random tasks, busy times and
//! settings. A failing case is saved in `proptest-regressions/` and run
//! first from then on: commit that file.

use std::collections::BTreeMap;

use jiff::civil::{Date, time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use recupero_planner::{
    Block, Busy, Context, Day, Existing, GRID, Outcome, Plan, Rhythm, Settings, Split, Task,
    Travel, Window, plan, replan,
};

/// 2027-03-26 00:00 UTC, the Friday before the change to summer time in
/// `Europe/Berlin`, so that many cases plan across it.
const EPOCH: i64 = 1_806_019_200;
const HORIZON_DAYS: u16 = 6;

fn at(minutes: i64) -> Timestamp {
    Timestamp::from_second(EPOCH + minutes * 60).unwrap()
}

fn mins(m: i64) -> SignedDuration {
    SignedDuration::from_mins(m)
}

#[derive(Debug, Clone)]
struct Input {
    tasks: Vec<Task>,
    busy: Vec<Busy>,
    settings: Settings,
    now: Timestamp,
}

impl Input {
    fn plan(&self) -> Plan {
        plan(&self.tasks, &self.busy, &self.settings, self.now)
    }

    fn replan(&self, existing: &[Existing], freeze: SignedDuration) -> Plan {
        replan(
            &self.tasks,
            &self.busy,
            existing,
            &[],
            &self.settings,
            self.now,
            freeze,
        )
    }

    fn task(&self, block: &Block) -> &Task {
        self.tasks.iter().find(|t| t.uid == block.uid).unwrap()
    }

    fn date(&self, t: Timestamp) -> Date {
        self.settings.time_zone.to_datetime(t).date()
    }

    fn day(&self, context: usize, date: Date) -> &Day {
        let weekday = usize::try_from(date.weekday().to_monday_zero_offset()).unwrap();
        &self.settings.contexts[context].week[weekday]
    }

    fn local(&self, date: Date, at: jiff::civil::Time) -> Timestamp {
        let tz = &self.settings.time_zone;
        tz.to_timestamp(date.to_datetime(at)).unwrap()
    }
}

/// A local window on full quarters of an hour, at least an hour long.
fn window() -> impl Strategy<Value = Window> {
    (0_i8..20, 0_i8..4, 1_i8..12).prop_map(|(hour, quarter, hours)| Window {
        start: time(hour, quarter * 15, 0, 0),
        end: time((hour + hours).min(23), quarter * 15, 0, 0),
    })
}

fn day() -> impl Strategy<Value = Day> {
    let budget = option::weighted(0.4, (30_i64..600).prop_map(mins));
    (window(), option::weighted(0.3, window()), budget).prop_map(|(first, second, budget)| {
        let mut windows = vec![first];
        // In order and without overlap, as the configuration demands.
        windows.extend(second.filter(|w| w.start >= first.end));
        Day { windows, budget }
    })
}

fn context() -> impl Strategy<Value = Context> {
    proptest::array::uniform7(prop_oneof![4 => day(), 1 => Just(Day::default())]).prop_map(|week| {
        Context {
            id: "context".into(),
            week,
        }
    })
}

fn settings() -> impl Strategy<Value = Settings> {
    (vec(context(), 1..3), 5_i64..45, 0_i64..20).prop_map(|(contexts, min_block, buffer)| {
        Settings {
            time_zone: TimeZone::get("Europe/Berlin").unwrap(),
            horizon_days: HORIZON_DAYS,
            min_block: mins(min_block),
            buffer: mins(buffer),
            contexts,
        }
    })
}

/// Minutes from [`EPOCH`] within the horizon, or a little around it.
fn minute() -> impl Strategy<Value = i64> {
    -600_i64..(i64::from(HORIZON_DAYS) + 1) * 1440
}

fn busy() -> impl Strategy<Value = Busy> {
    (minute(), 1_i64..600, vec(0_usize..2, 0..2), any::<bool>()).prop_map(
        |(start, length, budget_of, travel)| Busy {
            start: at(start),
            end: at(start + length),
            budget_of,
            travel,
        },
    )
}

fn split() -> impl Strategy<Value = Split> {
    prop_oneof![
        Just(Split::No),
        (5_i64..90).prop_map(|m| Split::Yes { min_part: mins(m) }),
        (5_i64..90).prop_map(|m| Split::Always { part: mins(m) }),
    ]
}

fn rhythm() -> impl Strategy<Value = Rhythm> {
    (10_i64..60, 0_i64..15, 0_i64..40, 0_u32..5).prop_map(|(work, short, long, after)| Rhythm {
        work: mins(work),
        short_break: mins(short),
        long_break: mins(long),
        long_break_after: after,
    })
}

fn travel() -> impl Strategy<Value = Travel> {
    (0_i64..60, 0_i64..60, option::of(0_u32..2)).prop_map(|(before, after, place)| Travel {
        before: mins(before),
        after: mins(after),
        // Only what has travel time is at a place.
        place: place.filter(|_| before + after > 0),
    })
}

fn task() -> impl Strategy<Value = Task> {
    let limits = (
        option::weighted(0.2, (10_i64..180).prop_map(mins)),
        option::weighted(0.2, minute().prop_map(at)),
        option::weighted(0.2, window()),
    );
    (
        (0_usize..2, 5_i64..400),
        option::of(minute().prop_map(at)),
        option::weighted(0.2, minute().prop_map(at)),
        option::of(1_u8..10),
        split(),
        option::weighted(0.2, rhythm()),
        prop_oneof![4 => Just(Travel::NONE), 1 => travel()],
        limits,
    )
        .prop_map(
            |((context, minutes), due, earliest_start, priority, split, rhythm, travel, limits)| {
                Task {
                    uid: String::new(),
                    context,
                    duration: mins(minutes),
                    due,
                    earliest_start,
                    priority,
                    split,
                    rhythm,
                    travel,
                    max_part: limits.0,
                    latest_end: limits.1,
                    window: limits.2,
                }
            },
        )
}

fn input() -> impl Strategy<Value = Input> {
    (
        vec(task(), 0..7),
        vec(busy(), 0..8),
        settings(),
        0_i64..1440,
    )
        .prop_map(|(mut tasks, mut busy, settings, now)| {
            let contexts = settings.contexts.len();
            for (i, task) in tasks.iter_mut().enumerate() {
                task.uid = format!("task-{i}");
                task.context %= contexts;
            }
            for b in &mut busy {
                b.budget_of.retain(|&c| c < contexts);
            }
            Input {
                tasks,
                busy,
                settings,
                now: at(now),
            }
        })
}

/// The blocks of `plan` as they lie in the calendar on the next run.
fn as_existing(plan: &Plan) -> Vec<Existing> {
    plan.blocks
        .iter()
        .map(|b| Existing {
            uid: b.uid.clone(),
            start: b.start,
            end: b.end,
            fixed: false,
        })
        .collect()
}

/// Checks what holds for every block of a plan in which none has to stay.
fn check(input: &Input, plan: &Plan) -> Result<(), TestCaseError> {
    for block in &plan.blocks {
        check_place(input, block)?;
    }
    for pair in plan.blocks.windows(2) {
        prop_assert!(pair[0].end <= pair[1].start, "overlap: {pair:?}");
    }
    for busy in &input.busy {
        let hit = plan
            .blocks
            .iter()
            .find(|b| b.start < busy.end && busy.start < b.end);
        prop_assert!(hit.is_none(), "{hit:?} overlaps {busy:?}");
    }
    for (task, planned) in input.tasks.iter().zip(&plan.tasks) {
        let blocks = plan.blocks.iter().filter(|b| b.uid == task.uid);
        let sum = blocks.fold(SignedDuration::ZERO, |sum, b| {
            sum + b.end.duration_since(b.start)
        });
        prop_assert_eq!(planned.planned, sum);
        prop_assert!(sum <= task.duration, "{}: {sum:?} planned", task.uid);
    }
    check_budget(input, plan)
}

/// A block, with its travel, lies in one window of its context and within
/// the limits of its task, on the grid.
fn check_place(input: &Input, block: &Block) -> Result<(), TestCaseError> {
    let task = input.task(block);
    prop_assert!(block.end > block.start);
    prop_assert_eq!(block.start.as_second().rem_euclid(GRID.as_secs()), 0);
    // The travel of a visit is shared, so only the block itself counts.
    let (start, end) = match task.travel.place {
        Some(_) => (block.start, block.end),
        None => task.travel.around(block.start, block.end),
    };
    // The way to a block that was there before may have begun already.
    let begin = if block.existing.is_some() {
        block.start
    } else {
        start
    };
    prop_assert!(begin >= input.now, "{block:?} starts in the past");
    prop_assert!(task.earliest_start.is_none_or(|s| begin >= s));
    prop_assert!(task.latest_end.is_none_or(|latest| end <= latest));

    let date = input.date(block.start);
    let within =
        |w: &Window| input.local(date, w.start) <= start && end <= input.local(date, w.end);
    prop_assert!(
        input.day(block.context, date).windows.iter().any(within),
        "{block:?} lies outside the working hours"
    );
    prop_assert!(
        task.window.as_ref().is_none_or(within),
        "{block:?} lies outside the window of its task"
    );
    Ok(())
}

/// On a day with a block, the busy time and blocks of its context stay
/// within the budget.
fn check_budget(input: &Input, plan: &Plan) -> Result<(), TestCaseError> {
    let mut used: BTreeMap<(usize, Date), SignedDuration> = BTreeMap::new();
    for block in &plan.blocks {
        let travel = input.task(block).travel;
        // A shared trip is not known here; leaving it out only makes the
        // check weaker.
        let trips = travel
            .place
            .map_or(travel.total(), |_| SignedDuration::ZERO);
        *used
            .entry((block.context, input.date(block.start)))
            .or_default() += block.end.duration_since(block.start) + trips;
    }
    for ((context, date), planned) in used {
        let Some(budget) = input.day(context, date).budget else {
            continue;
        };
        let (start, end) = (
            input.local(date, time(0, 0, 0, 0)),
            input.local(date.tomorrow().unwrap(), time(0, 0, 0, 0)),
        );
        let minutes = (0..end.duration_since(start).as_mins()).filter(|&m| {
            let t = start + mins(m);
            input
                .busy
                .iter()
                .any(|b| b.budget_of.contains(&context) && b.start <= t && t < b.end)
        });
        let busy = mins(i64::try_from(minutes.count()).unwrap());
        prop_assert!(
            planned + busy <= budget,
            "{date}: {planned:?} planned and {busy:?} busy of {budget:?}"
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "proptest-regressions/properties.txt",
        ))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn a_plan_keeps_hours_limits_and_budget(input in input()) {
        check(&input, &input.plan())?;
    }

    #[test]
    fn the_same_input_gives_the_same_plan_in_any_order(input in input()) {
        let first = input.plan();
        prop_assert_eq!(&first, &input.plan());

        let mut reversed = input.clone();
        reversed.tasks.reverse();
        reversed.busy.reverse();
        prop_assert_eq!(first.blocks, reversed.plan().blocks);
    }

    #[test]
    fn a_replan_around_other_blocks_keeps_hours_limits_and_budget(
        input in input(),
        blocks in vec((0_usize..7, minute(), 1_i64..50), 0..10),
    ) {
        let existing: Vec<Existing> = blocks
            .into_iter()
            .map(|(task, start, length)| Existing {
                uid: format!("task-{task}"),
                start: at(start - start.rem_euclid(5)),
                end: at(start - start.rem_euclid(5) + length * 5),
                fixed: false,
            })
            .filter(|e| e.start >= input.now)
            .collect();
        check(&input, &input.replan(&existing, SignedDuration::ZERO))?;
    }

    #[test]
    fn a_complete_plan_is_not_changed_by_planning_again(
        input in input(),
        freeze in 0_i64..120,
    ) {
        let first = input.plan();
        prop_assume!(first.tasks.iter().all(|t| t.outcome == Outcome::Scheduled));

        let second = input.replan(&as_existing(&first), mins(freeze));

        let places = |p: &Plan| -> Vec<(String, Timestamp, Timestamp)> {
            p.blocks.iter().map(|b| (b.uid.clone(), b.start, b.end)).collect()
        };
        prop_assert_eq!(places(&first), places(&second));
        prop_assert!(second.blocks.iter().all(|b| b.existing.is_some()));
    }
}
