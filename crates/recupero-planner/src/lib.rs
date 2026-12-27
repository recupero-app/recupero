//! Task scheduler for Recupero.
//!
//! [`plan`] is a pure function: it gets the open tasks, the busy times and
//! the settings, and returns where each task goes. It does no I/O and reads
//! no clock, so the same input always gives the same plan.
//!
//! # Algorithm
//!
//! Tasks are taken one at a time and put into the earliest free time of
//! their context ("earliest fit"). The order is:
//!
//! 1. overdue tasks first,
//! 2. then by priority (1 highest, none last),
//! 3. then by due date, then by UID.
//!
//! A task may only go ahead of others if that does not make a task miss its
//! due date that would otherwise have met it. Before a task is placed, the
//! planner simulates the remaining tasks with a due date in due-date order
//! (earliest deadline first, which is optimal for meeting deadlines when
//! tasks can be split) and checks that no deadline is lost. If one would be,
//! the next task in line is tried.
//!
//! Earliest-deadline-first alone would ignore priority; priority alone would
//! break deadlines. The check combines both at a cost that does not matter
//! for the few dozen tasks of one person (a few milliseconds).
//!
//! [`replan`] keeps this order around the blocks already in the calendar:
//! a movable block is kept when its task's turn comes, so a task that is
//! overdue or has a higher priority may take its time first. Tasks of the
//! same rank (overdue, priority) keep their blocks for each other.
//!
//! # Limits per task
//!
//! A task may narrow where its blocks go:
//!
//! - [`Task::window`] is a local wall-clock window on every day. Each day
//!   the task may only use the part of its context's windows that lies in
//!   it; its travel too.
//! - [`Task::latest_end`] is a hard limit: no block ends after it, travel
//!   included. What does not fit before it is not planned. Unlike the due
//!   date, which a task may miss ([`Outcome::Late`]), it is never crossed;
//!   a task not fully planned with its latest end within the horizon is
//!   [`Outcome::NoTime`]. The deadline check protects it like a due date:
//!   a task counts as on time only if it is fully planned before its latest
//!   end (and its due date), and the simulation orders by whichever of the
//!   two comes first.
//! - [`Task::max_part`] caps every block. A task longer than it is split
//!   even if it may not be split otherwise, with parts of at least
//!   [`Settings::min_block`]. The shortest part allowed is then at most
//!   half the cap, so that every length can be split. Like splitting, it is
//!   ignored with a rhythm or travel.
//! - [`Split::Always`] cuts a task into blocks of exactly the given length.
//!   What is left after the last full one joins it, so no block is shorter;
//!   a task shorter than two such parts is one block. The parts may lie on
//!   the same day, the buffer between them. [`Task::max_part`] stays a hard
//!   limit: a part is never longer than it, and a rest that would make the
//!   last block longer is a block of its own.
//!
//! # Rhythms
//!
//! A task with a [`Rhythm`] (such as the Pomodoro technique) is planned in
//! work units of [`Rhythm::work`], each a block of its own. Between two
//! units of the task the rhythm's break stays free instead of the buffer;
//! after [`Rhythm::long_break_after`] units in a row the long break does.
//! The breaks are no work time: they count neither toward the task nor
//! toward the daily budget.
//!
//! # Travel time
//!
//! A task with [`Task::travel`] (an errand at a place) needs time to get
//! there before each of its blocks and to get back after it. That time is
//! planned with the block: it must be free and within the working hours
//! too, and it counts toward the daily budget, as it is no break. Travel to
//! and from events comes from [`trips`]; given to the planner as [`Busy`]
//! time with [`Busy::travel`] set, it moves blocks out of its way, but not
//! the blocks that must stay (running, changed by hand or frozen).
//!
//! Blocks at the same place ([`Travel::place`]) in the same context that
//! lie back to back are one visit: the way there comes before the first of
//! them and the way back after the last, none in between. A task at a place
//! goes right before or after a visit to it if it can, keeping its due
//! date, even if there is free time earlier: one trip is better than two.
//!
//! A [place] is text or coordinates, never a link; see there.

mod replan;
mod state;
mod travel;

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

pub use replan::{Avoid, Existing, replan};
use state::State;
pub use travel::{
    Appointment, FixedTimes, Leg, Legs, NEAR_METRES, TravelTimes, Trip, coordinates, errand, geo,
    label, place, same_place, trips,
};

/// Every block starts on this grid (counted from the Unix epoch, so on full
/// five minutes in every time zone with a whole-quarter-hour offset).
pub const GRID: SignedDuration = SignedDuration::from_mins(5);

/// What the planner needs to know besides tasks and busy times.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Time zone the working hours are in.
    pub time_zone: TimeZone,
    /// How many days, starting today, are planned.
    pub horizon_days: u16,
    /// Free gaps shorter than this are not used.
    pub min_block: SignedDuration,
    /// Free time kept before and after every busy time and every block.
    pub buffer: SignedDuration,
    /// Where and how much each kind of task may be planned. A
    /// [`Task::context`] is an index into this list.
    pub contexts: Vec<Context>,
}

/// A kind of work with its own hours and daily budget, such as work or
/// private.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub id: String,
    /// Hours for Monday to Sunday, Monday first.
    pub week: [Day; 7],
}

/// The hours of one weekday in a context.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Day {
    /// When tasks may be planned. No windows: not at all on that day.
    pub windows: Vec<Window>,
    /// How much time per day the context may take: busy times that count
    /// for it, also outside the windows, plus its blocks. `None`: no limit.
    pub budget: Option<SignedDuration>,
}

/// Local wall-clock times. `end` must be after `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub start: Time,
    pub end: Time,
}

/// A task as the planner sees it: every default already applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub uid: String,
    /// Index into [`Settings::contexts`].
    pub context: usize,
    /// Time still needed.
    pub duration: SignedDuration,
    pub due: Option<Timestamp>,
    /// Not before this time.
    pub earliest_start: Option<Timestamp>,
    /// 1 (highest) to 9; `None` comes after 9.
    pub priority: Option<u8>,
    /// Ignored with a [`rhythm`](Task::rhythm): its units are the parts.
    pub split: Split,
    /// Work in units with breaks in between, see the crate documentation.
    /// Ignored with [`travel`](Task::travel).
    pub rhythm: Option<Rhythm>,
    /// Travel time around each block, see the crate documentation.
    pub travel: Travel,
    /// No block is longer than this: a longer task is split, even with
    /// [`Split::No`]. Ignored with a [`rhythm`](Task::rhythm) or
    /// [`travel`](Task::travel). See the crate documentation.
    pub max_part: Option<SignedDuration>,
    /// No block, travel included, ends after this. Unlike [`Task::due`] a
    /// hard limit: what does not fit before it is not planned.
    pub latest_end: Option<Timestamp>,
    /// Only within this local wall-clock window on each day, intersected
    /// with the working hours of the context. Travel lies within it too.
    pub window: Option<Window>,
}

impl Task {
    /// The rhythm the task is worked in: none with travel.
    pub(crate) fn worked_in(&self) -> Option<Rhythm> {
        self.rhythm.filter(|_| self.travel.is_none())
    }

    /// The longest block the task may have: [`Task::max_part`], unless it
    /// is ignored (rhythm, travel) or not positive.
    pub(crate) fn part_limit(&self) -> Option<SignedDuration> {
        self.max_part
            .filter(|max| max.is_positive() && self.travel.is_none() && self.rhythm.is_none())
    }

    /// How the task is split, with [`Task::max_part`] applied: a task
    /// longer than it is split even with [`Split::No`] (parts then at
    /// least `min_block` long), and the shortest part allowed is at most
    /// half of it, so that every length can be split.
    pub(crate) fn split_with(&self, min_block: SignedDuration) -> Split {
        if let Split::Always { part } = self.split {
            // One block per trip; no parts without a length.
            if !self.travel.is_none() || !part.is_positive() {
                return Split::No;
            }
            return Split::Always {
                part: self.part_limit().map_or(part, |max| part.min(max)),
            };
        }
        let Some(max) = self.part_limit().filter(|max| self.duration > *max) else {
            return self.split;
        };
        let min_part = match self.split {
            Split::Yes { min_part } => min_part,
            Split::No | Split::Always { .. } => min_block,
        };
        Split::Yes {
            min_part: min_part.min(max / 2),
        }
    }

    /// The deadline the deadline check works with: the earlier of the due
    /// date and the [latest end](Task::latest_end).
    pub(crate) fn deadline(&self) -> Option<Timestamp> {
        match (self.due, self.latest_end) {
            (Some(due), Some(latest)) => Some(due.min(latest)),
            (due, latest) => due.or(latest),
        }
    }
}

/// Travel time a block needs around it: to get to its place before it and
/// back after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Travel {
    pub before: SignedDuration,
    pub after: SignedDuration,
    /// Which place the block is at, as a number the caller chooses: one per
    /// [same place](crate::same_place). Blocks at the same place in the
    /// same context that lie back to back are one visit: travel only before
    /// the first and after the last, see the crate documentation. Set it only
    /// with travel time. `None`: each block travels on its own.
    pub place: Option<u32>,
}

impl Travel {
    /// No travel at all.
    pub const NONE: Travel = Travel {
        before: SignedDuration::ZERO,
        after: SignedDuration::ZERO,
        place: None,
    };

    #[must_use]
    pub fn is_none(self) -> bool {
        !self.before.is_positive() && !self.after.is_positive()
    }

    /// The span a block at `[start, end)` takes with its travel.
    #[must_use]
    pub fn around(self, start: Timestamp, end: Timestamp) -> (Timestamp, Timestamp) {
        let before = self.before.max(SignedDuration::ZERO);
        let after = self.after.max(SignedDuration::ZERO);
        (
            start.checked_sub(before).unwrap_or(Timestamp::MIN),
            end.checked_add(after).unwrap_or(Timestamp::MAX),
        )
    }

    /// Both ways together.
    #[must_use]
    pub fn total(self) -> SignedDuration {
        self.before.max(SignedDuration::ZERO) + self.after.max(SignedDuration::ZERO)
    }
}

/// A working rhythm: units of work with breaks in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rhythm {
    /// Length of one unit. The last unit of a task is what is left; a rest
    /// shorter than [`Settings::min_block`] joins the unit before it.
    pub work: SignedDuration,
    /// Free time between two units of the same task.
    pub short_break: SignedDuration,
    /// Free time after [`Rhythm::long_break_after`] units in a row.
    pub long_break: SignedDuration,
    /// After how many units in a row the long break comes. `0`: never.
    /// Units are in a row while less than the long break lies between
    /// them.
    pub long_break_after: u32,
}

impl Rhythm {
    /// The next unit of a task that still needs `remaining`.
    pub(crate) fn unit(
        &self,
        remaining: SignedDuration,
        min_block: SignedDuration,
    ) -> SignedDuration {
        if remaining <= self.work || remaining - self.work < min_block {
            remaining
        } else {
            self.work
        }
    }

    /// A block of a task with this rhythm is never longer than this.
    pub(crate) fn max_unit(&self, min_block: SignedDuration) -> SignedDuration {
        self.work + min_block
    }

    /// The break needed before a unit that follows `in_row` units in a
    /// row.
    pub(crate) fn break_after(&self, in_row: u32) -> SignedDuration {
        if self.long_break_after > 0 && in_row > 0 && in_row.is_multiple_of(self.long_break_after) {
            self.long_break.max(self.short_break)
        } else {
            self.short_break
        }
    }

    /// Up to this gap, units count as in a row.
    pub(crate) fn row_gap(&self) -> SignedDuration {
        self.long_break.max(self.short_break)
    }
}

/// Whether a task may be spread over several blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    /// One block or nothing.
    No,
    /// Several blocks, none shorter than `min_part` (unless the whole task
    /// is shorter).
    Yes { min_part: SignedDuration },
    /// Blocks of exactly `part`, the rest joined to the last one, see the
    /// crate documentation. Ignored (one block) with
    /// [`travel`](Task::travel).
    Always { part: SignedDuration },
}

/// The blocks `remaining` time is cut into with [`Split::Always`]: how many
/// of `part`, and the length of the one that differs, if one does. That one
/// is `part` with the rest joined to it; the rest alone if there is no full
/// part or both together are longer than `max_part`.
pub(crate) fn cut(
    part: SignedDuration,
    max_part: Option<SignedDuration>,
    remaining: SignedDuration,
) -> (i128, Option<SignedDuration>) {
    let full = remaining.as_nanos() / part.as_nanos();
    let rest = SignedDuration::from_nanos_i128(remaining.as_nanos() % part.as_nanos());
    if !rest.is_positive() {
        (full, None)
    } else if full > 0 && max_part.is_none_or(|max| part + rest <= max) {
        (full - 1, Some(part + rest))
    } else {
        (full, Some(rest))
    }
}

/// A time in which no task may be planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Busy {
    pub start: Timestamp,
    pub end: Timestamp,
    /// Contexts whose daily budget this time counts toward (indexes into
    /// [`Settings::contexts`]). It blocks every context either way.
    pub budget_of: Vec<usize>,
    /// Travel time to or from an event. Blocks that must stay (running,
    /// changed by hand or frozen) stay even where it covers them; others
    /// move out of its way.
    pub travel: bool,
}

/// The result of [`plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Planning starts here (`now`).
    pub start: Timestamp,
    /// Planning ends here: midnight after the last day of the horizon.
    pub end: Timestamp,
    /// All blocks, sorted by start.
    pub blocks: Vec<Block>,
    /// One entry per task given, in the order given.
    pub tasks: Vec<TaskPlan>,
}

impl Plan {
    /// Tasks with a [conflict](Outcome::is_conflict).
    pub fn conflicts(&self) -> impl Iterator<Item = &TaskPlan> {
        self.tasks.iter().filter(|t| t.outcome.is_conflict())
    }
}

/// Time reserved for a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub uid: String,
    pub context: usize,
    pub start: Timestamp,
    pub end: Timestamp,
    /// With [`replan`]: the index of the [`Existing`] block this block is,
    /// unchanged. `None` for a new block.
    pub existing: Option<usize>,
}

/// What became of one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPlan {
    pub uid: String,
    /// The due date had already passed at `now`.
    pub overdue: bool,
    /// Sum of the task's blocks.
    pub planned: SignedDuration,
    /// End of its last block, if it has any.
    pub finish: Option<Timestamp>,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Fully planned, before its due date if it has one (overdue tasks:
    /// as early as possible).
    Scheduled,
    /// Fully planned, but it ends after its due date. A conflict.
    Late,
    /// Not (fully) planned although its due date is within the horizon or
    /// passed, or its [latest end](Task::latest_end) is within the
    /// horizon. A conflict.
    NoTime,
    /// Not (fully) planned, but nothing is lost yet: no due date, or one
    /// after the horizon, and no latest end within the horizon.
    Deferred,
}

impl Outcome {
    #[must_use]
    pub fn is_conflict(self) -> bool {
        matches!(self, Outcome::Late | Outcome::NoTime)
    }
}

/// Plans `tasks` into the free time from `now` to the end of the horizon.
///
/// Tasks with a context index outside [`Settings::contexts`] or without
/// positive duration are reported as [`Outcome::Deferred`] or
/// [`Outcome::Scheduled`] with no blocks.
#[must_use]
pub fn plan(tasks: &[Task], busy: &[Busy], settings: &Settings, now: Timestamp) -> Plan {
    let mut state = State::new(settings, busy, now);
    let blocks = schedule(&mut state, tasks, now, None);
    assemble(tasks, &blocks, now, state.end())
}

/// Whether a task may keep one of its movable blocks: arguments `state`,
/// the task's index, `start`, `end` and how much of its movable blocks it
/// keeps already.
pub(crate) type Keeps<'a> =
    dyn Fn(&State<'_>, usize, Timestamp, Timestamp, SignedDuration) -> bool + 'a;

/// Blocks already in the calendar that a task may keep when its turn comes,
/// see [`replan`].
pub(crate) struct Movable<'a> {
    /// Per task: its movable blocks, sorted by start, each with the index
    /// of the existing block it is.
    pub(crate) blocks: Vec<Vec<(Timestamp, Timestamp, usize)>>,
    pub(crate) fits: &'a Keeps<'a>,
}

/// Places `tasks` one after the other into what `state` leaves free, in
/// the order described in the crate documentation, and takes their time.
/// Returns the blocks per task, each with the index of the existing block
/// it is, if any.
///
/// With `movable`, a task keeps those of its movable blocks that still fit
/// when its turn comes (see [`turn`]), so that a task of a higher
/// [rank](rank) may take the time of blocks of a lower one.
pub(crate) fn schedule(
    state: &mut State<'_>,
    tasks: &[Task],
    now: Timestamp,
    movable: Option<&Movable<'_>>,
) -> Vec<Vec<(Timestamp, Timestamp, Option<usize>)>> {
    let movable = movable.filter(|m| m.blocks.iter().any(|b| !b.is_empty()));
    let contexts = state.context_count();
    let mut pending: Vec<usize> = (0..tasks.len())
        .filter(|&i| tasks[i].duration.is_positive() && tasks[i].context < contexts)
        .collect();
    pending.sort_by(|&a, &b| order_key(&tasks[a], now).cmp(&order_key(&tasks[b], now)));

    let mut placed: Vec<Vec<(Timestamp, Timestamp, Option<usize>)>> = vec![Vec::new(); tasks.len()];

    // The check of the task just placed is the baseline of the next round:
    // the same state and the same tasks still to place.
    let mut checked: Option<Vec<usize>> = None;
    while !pending.is_empty() {
        let deadlines: Vec<usize> = pending
            .iter()
            .copied()
            .filter(|&i| has_open_deadline(&tasks[i], now))
            .collect();
        let baseline = checked
            .take()
            .or_else(|| on_time_edf(state, tasks, &deadlines, now, &[]))
            .unwrap_or_default();

        let mut chosen = None;
        for (pos, &i) in pending.iter().enumerate() {
            let blocks = turn(state, tasks, i, &pending, now, movable);
            if baseline.is_empty() {
                chosen = Some((pos, blocks));
                break;
            }
            let mut trial = state.clone();
            trial.commit(&tasks[i], &spans(&blocks));
            if baseline.contains(&i) && !meets_due(&tasks[i], &spans(&blocks)) {
                continue;
            }
            let rest: Vec<usize> = deadlines.iter().copied().filter(|&d| d != i).collect();
            let must: Vec<usize> = baseline.iter().copied().filter(|&b| b != i).collect();
            let kept = on_time_edf(&trial, tasks, &rest, now, &must);
            if kept.is_some() {
                checked = kept;
                chosen = Some((pos, blocks));
                break;
            }
        }
        let (pos, blocks) = chosen.unwrap_or_else(|| {
            // Cannot happen in theory (the task EDF would take first keeps
            // the baseline); fall back to that task anyway.
            let pos = pending
                .iter()
                .position(|&i| has_open_deadline(&tasks[i], now))
                .unwrap_or(0);
            (
                pos,
                turn(state, tasks, pending[pos], &pending, now, movable),
            )
        });
        let i = pending.remove(pos);
        state.commit(&tasks[i], &spans(&blocks));
        placed[i] = blocks;
    }
    placed
}

/// Where task `i` goes when its turn comes, each block with the index of
/// the existing block it is, if any.
///
/// Without movable blocks: the earliest fit. With them, the movable blocks
/// of the other `pending` tasks of the same or a higher [rank](rank) are
/// held for them, as far as they still fit; those of a lower rank are free
/// to take. Task `i` keeps those of its own movable blocks that still fit
/// and gets the rest at the earliest fit.
///
/// A task does not move its own blocks earlier, even past blocks of a lower
/// rank: those may have been planned into time that was free then, and a
/// swap on the next run would move both again for nothing.
fn turn(
    state: &State<'_>,
    tasks: &[Task],
    i: usize,
    pending: &[usize],
    now: Timestamp,
    movable: Option<&Movable<'_>>,
) -> Vec<(Timestamp, Timestamp, Option<usize>)> {
    let fresh = |state: &State<'_>, task: &Task| -> Vec<(Timestamp, Timestamp, Option<usize>)> {
        state
            .place(task, now)
            .into_iter()
            .map(|(s, e)| (s, e, None))
            .collect()
    };
    let Some(movable) = movable else {
        return fresh(state, &tasks[i]);
    };
    let own = rank(&tasks[i], now);
    let mut held = state.clone();
    for &p in pending.iter().filter(|&&p| p != i) {
        if rank(&tasks[p], now) <= own {
            keep(&mut held, tasks, p, movable);
        }
    }

    let mut blocks = keep(&mut held, tasks, i, movable);
    let rest = Task {
        duration: (tasks[i].duration - total(&spans(&blocks))).max(SignedDuration::ZERO),
        ..tasks[i].clone()
    };
    if rest.duration.is_positive() {
        blocks.extend(fresh(&held, &rest));
    }
    blocks.sort_by_key(|b| b.0);
    blocks
}

/// Keeps those movable blocks of task `t` that still fit in `state`, in the
/// order of their start, and takes their time.
fn keep(
    state: &mut State<'_>,
    tasks: &[Task],
    t: usize,
    movable: &Movable<'_>,
) -> Vec<(Timestamp, Timestamp, Option<usize>)> {
    let mut kept = Vec::new();
    let mut taken = SignedDuration::ZERO;
    for &(start, end, index) in &movable.blocks[t] {
        if (movable.fits)(state, t, start, end, taken) {
            state.commit(&tasks[t], &[(start, end)]);
            kept.push((start, end, Some(index)));
            taken += end.duration_since(start);
        }
    }
    kept
}

fn spans(blocks: &[(Timestamp, Timestamp, Option<usize>)]) -> Vec<(Timestamp, Timestamp)> {
    blocks.iter().map(|&(s, e, _)| (s, e)).collect()
}

fn total(blocks: &[(Timestamp, Timestamp)]) -> SignedDuration {
    blocks.iter().fold(SignedDuration::ZERO, |sum, (s, e)| {
        sum + e.duration_since(*s)
    })
}

/// The plan from the blocks of every task (with the index of the existing
/// block each one keeps, if any).
pub(crate) fn assemble(
    tasks: &[Task],
    blocks: &[Vec<(Timestamp, Timestamp, Option<usize>)>],
    now: Timestamp,
    end: Timestamp,
) -> Plan {
    let mut all_blocks = Vec::new();
    let results = tasks
        .iter()
        .zip(blocks)
        .map(|(task, blocks)| {
            for &(start, stop, existing) in blocks {
                all_blocks.push(Block {
                    uid: task.uid.clone(),
                    context: task.context,
                    start,
                    end: stop,
                    existing,
                });
            }
            let spans: Vec<(Timestamp, Timestamp)> =
                blocks.iter().map(|&(s, e, _)| (s, e)).collect();
            outcome(task, &spans, now, end)
        })
        .collect();
    all_blocks.sort_by(|a, b| (a.start, &a.uid).cmp(&(b.start, &b.uid)));

    Plan {
        start: now,
        end,
        blocks: all_blocks,
        tasks: results,
    }
}

fn outcome(
    task: &Task,
    blocks: &[(Timestamp, Timestamp)],
    now: Timestamp,
    end: Timestamp,
) -> TaskPlan {
    let planned = blocks.iter().fold(SignedDuration::ZERO, |sum, (s, e)| {
        sum + e.duration_since(*s)
    });
    let finish = blocks.iter().map(|b| b.1).max();
    let overdue = task.due.is_some_and(|due| due <= now);
    let complete = planned >= task.duration;
    let outcome = if complete {
        match (task.due, finish) {
            (Some(due), Some(finish)) if !overdue && finish > due => Outcome::Late,
            _ => Outcome::Scheduled,
        }
    } else if overdue
        || task.due.is_some_and(|due| due <= end)
        || task.latest_end.is_some_and(|latest| latest <= end)
    {
        Outcome::NoTime
    } else {
        Outcome::Deferred
    };
    TaskPlan {
        uid: task.uid.clone(),
        overdue,
        planned,
        finish,
        outcome,
    }
}

/// The part of the main order by which a task may take the time of movable
/// blocks of others: overdue, then priority. Lower goes first.
fn rank(task: &Task, now: Timestamp) -> (bool, u8) {
    let (not_overdue, priority, ..) = order_key(task, now);
    (not_overdue, priority)
}

/// The priority as a rank: 1 (highest) to 9, then 10 for none.
pub(crate) fn priority_rank(task: &Task) -> u8 {
    task.priority.filter(|p| (1..=9).contains(p)).unwrap_or(10)
}

/// Sort key of the main order: overdue, priority, due date, UID.
fn order_key(task: &Task, now: Timestamp) -> (bool, u8, bool, Option<Timestamp>, &str) {
    let overdue = task.due.is_some_and(|due| due <= now);
    (
        !overdue,
        priority_rank(task),
        task.due.is_none(),
        task.due,
        &task.uid,
    )
}

/// A due date or latest end still ahead, which the deadline check protects.
fn has_open_deadline(task: &Task, now: Timestamp) -> bool {
    task.deadline().is_some_and(|deadline| deadline > now)
}

fn meets_due(task: &Task, blocks: &[(Timestamp, Timestamp)]) -> bool {
    let planned = blocks.iter().fold(SignedDuration::ZERO, |sum, (s, e)| {
        sum + e.duration_since(*s)
    });
    let finish = blocks.iter().map(|b| b.1).max();
    planned >= task.duration
        && match (task.due, finish) {
            (Some(due), Some(finish)) => finish <= due,
            _ => true,
        }
}

/// Which of `candidates` meet their due date if they are planned in due
/// date order from `state` on. A task that misses its due date takes no
/// time in this simulation: it is late anyway and must not push others
/// past theirs. `None` as soon as one of `must` misses its due date.
fn on_time_edf(
    state: &State,
    tasks: &[Task],
    candidates: &[usize],
    now: Timestamp,
    must: &[usize],
) -> Option<Vec<usize>> {
    let mut order = candidates.to_vec();
    order.sort_by(|&a, &b| {
        let (ta, tb) = (&tasks[a], &tasks[b]);
        (ta.deadline(), order_key(ta, now)).cmp(&(tb.deadline(), order_key(tb, now)))
    });
    let mut sim = state.clone();
    let mut on_time = Vec::new();
    for i in order {
        let blocks = sim.place(&tasks[i], now);
        if meets_due(&tasks[i], &blocks) {
            on_time.push(i);
            sim.commit(&tasks[i], &blocks);
        } else if must.contains(&i) {
            return None;
        }
    }
    Some(on_time)
}

/// The weekday index (Monday = 0) of a date.
fn weekday_index(date: Date) -> usize {
    usize::try_from(date.weekday().to_monday_zero_offset()).unwrap_or(0)
}

/// Where planning from `now` ends: midnight after the last day of the
/// horizon, in the settings' time zone.
#[must_use]
pub fn horizon_end(settings: &Settings, now: Timestamp) -> Timestamp {
    let tz = &settings.time_zone;
    let today = tz.to_datetime(now).date();
    let last = state::add_days(today, i32::from(settings.horizon_days));
    state::midnight(tz, last).max(now)
}
