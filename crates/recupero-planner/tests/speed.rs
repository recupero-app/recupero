//! How long planning takes with many to-dos. Not part of the normal test
//! run; see "Development" in the README:
//!
//! ```sh
//! cargo test --release --locked -p recupero-planner --test speed -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::time::{Duration, Instant};

use jiff::civil::{date, time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan};
use recupero_planner::{
    Busy, Context, Day, Existing, Plan, Settings, Split, Task, Travel, Window, plan, replan,
};

const DAYS: u16 = 28;
const FREEZE: SignedDuration = SignedDuration::from_mins(30);

fn mins(m: i64) -> SignedDuration {
    SignedDuration::from_mins(m)
}

/// `day` days after Monday, 2027-01-04, in local time.
fn at(day: usize, hour: i8, minute: i8) -> Timestamp {
    let date = date(2027, 1, 4) + i64::try_from(day).unwrap().days();
    TimeZone::get("Europe/Berlin")
        .unwrap()
        .to_timestamp(date.to_datetime(time(hour, minute, 0, 0)))
        .unwrap()
}

fn context(id: &str, from: i8, to: i8, budget: Option<i64>, weekend: bool) -> Context {
    let day = Day {
        windows: vec![Window {
            start: time(from, 0, 0, 0),
            end: time(to, 0, 0, 0),
        }],
        budget: budget.map(mins),
    };
    let mut week: [Day; 7] = Default::default();
    for d in &mut week[..if weekend { 7 } else { 5 }] {
        *d = day.clone();
    }
    Context {
        id: id.into(),
        week,
    }
}

/// Four weeks of work and evenings.
fn settings() -> Settings {
    Settings {
        time_zone: TimeZone::get("Europe/Berlin").unwrap(),
        horizon_days: DAYS,
        min_block: mins(15),
        buffer: mins(5),
        contexts: vec![
            context("work", 8, 18, Some(480), false),
            context("private", 18, 22, Some(180), true),
        ],
    }
}

/// Three meetings on every weekday and something every third evening.
fn calendar() -> Vec<Busy> {
    let event = |start: Timestamp, minutes, context| Busy {
        start,
        end: start + mins(minutes),
        budget_of: vec![context],
        travel: false,
    };
    let mut out = Vec::new();
    for day in 0..usize::from(DAYS) {
        if day % 7 < 5 {
            out.push(event(at(day, 9, 0), 30, 0));
            out.push(event(at(day, 11, 0), 60, 0));
            out.push(event(at(day, 14, 30), 45, 0));
        }
        if day % 3 == 0 {
            out.push(event(at(day, 19, 0), 90, 1));
        }
    }
    out
}

/// `count` to-dos of 15 minutes to two hours: every third is private,
/// half have a due date, two of three a priority.
fn tasks(count: usize) -> Vec<Task> {
    (0..count)
        .map(|i| Task {
            uid: format!("task-{i:03}"),
            context: usize::from(i % 3 == 0),
            duration: mins([30, 15, 60, 45, 120, 20, 90][i % 7]),
            due: (i % 2 == 0).then(|| at(1 + i * 11 % 40, 17, 0)),
            earliest_start: None,
            priority: [Some(1), Some(5), None, Some(5), Some(9), None][i % 6],
            split: Split::Yes { min_part: mins(30) },
            rhythm: None,
            travel: Travel::NONE,
            max_part: None,
            latest_end: None,
            window: None,
        })
        .collect()
}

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

/// The fastest of up to three runs, as other load only ever adds time. A
/// slow one is not repeated.
fn fastest<T>(run: impl Fn() -> T) -> (Duration, T) {
    let measured = || {
        let start = Instant::now();
        let result = black_box(run());
        (start.elapsed(), result)
    };
    let mut best = measured();
    for _ in 0..2 {
        if best.0 > Duration::from_secs(2) {
            break;
        }
        let next = measured();
        if next.0 < best.0 {
            best = next;
        }
    }
    best
}

#[test]
#[ignore = "a benchmark, run by hand in a release build"]
fn planning_time_by_number_of_tasks() {
    let (settings, busy, now) = (settings(), calendar(), at(0, 7, 0));
    println!("to-dos  blocks  conflicts  first plan  planned again");
    for count in [50, 200, 500] {
        let tasks = tasks(count);
        let (first, result) = fastest(|| plan(&tasks, &busy, &settings, now));
        let existing = as_existing(&result);
        let (again, _) = fastest(|| replan(&tasks, &busy, &existing, &[], &settings, now, FREEZE));
        println!(
            "{count:>6}  {:>6}  {:>9}  {:>7} ms  {:>10} ms",
            result.blocks.len(),
            result.conflicts().count(),
            first.as_millis(),
            again.as_millis(),
        );
    }
}
