//! Planning again around the blocks that are already in the calendar, so
//! that a change moves only the blocks it affects.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};

use crate::state::{State, round_up};
use crate::{
    Busy, Movable, Plan, Settings, Split, Task, Travel, assemble, cut, priority_rank, schedule,
};

/// A block that is already in the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    /// UID of the task.
    pub uid: String,
    pub start: Timestamp,
    pub end: Timestamp,
    /// Changed by hand: it stays where it is as long as its task is open.
    pub fixed: bool,
}

/// A time a task must not be planned into, such as a block of it that was
/// deleted by hand. Other tasks may use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Avoid {
    /// UID of the task.
    pub uid: String,
    pub start: Timestamp,
    pub end: Timestamp,
}

/// Plans `tasks` like [`plan`](crate::plan), but keeps the `existing`
/// blocks that are still valid, so that a change moves only what it
/// affects.
///
/// - Blocks that have ended are left out: they are not part of the plan.
///   [`Task::duration`] must already be what is left after them.
/// - A running block stays. So does a block changed by hand
///   ([`Existing::fixed`]) and one that starts within `freeze` of `now`,
///   unless a busy time now covers it; travel time ([`Busy::travel`]) does
///   not move it. A frozen block that ends, with its travel, after the
///   task's [latest end](Task::latest_end) is planned anew; its task's
///   window and [longest part](Task::max_part) do not move it, just as the
///   working hours do not. A frozen block that a running or fixed block now reaches
///   into (one lengthened by hand, say) moves later, behind it, with its
///   length, if it fits there; else its time is planned anew.
/// - Any other block stays if it still fits: its task is open and needs the
///   time, no busy time or other block is too close to it or its travel
///   ([`Task::travel`], shared within a visit, see [`Travel::place`]), it
///   lies with its travel in the working hours and the daily budget of its
///   context and the task's [window](Task::window), after the task's start
///   and before its due date and [latest end](Task::latest_end), is no
///   longer than its [longest part](Task::max_part), has one of the lengths
///   its task is still cut into with [`Split::Always`], and is not in a time
///   the task must [avoid](Avoid). It is checked when its task's turn comes
///   in the order of [`plan`](crate::plan): a task that is overdue or has a
///   higher priority goes first and may take its time, unless that makes a
///   due date fail. Blocks of tasks of the same rank stay for each other. A
///   task keeps its own blocks that still fit and does not move them
///   earlier, not even past blocks of a lower rank.
/// - Blocks of tasks that are not in `tasks` (completed, cancelled,
///   deleted) are dropped, unless they are running.
/// - What a task still needs is planned into the free time, no block
///   starting within `freeze` of `now`.
///
/// If keeping blocks leaves tasks in conflict, all movable blocks are also
/// planned anew, and the plan whose conflicts matter less wins: first by
/// priority (from the highest down, the first difference decides; a plan
/// that has no further conflict there wins), then by time (the later
/// deadline may be missed). On a tie the existing blocks stay. Blocks that
/// end up where an existing one is count as that
/// one ([`Block::existing`](crate::Block::existing)).
#[must_use]
pub fn replan(
    tasks: &[Task],
    busy: &[Busy],
    existing: &[Existing],
    avoid: &[Avoid],
    settings: &Settings,
    now: Timestamp,
    freeze: SignedDuration,
) -> Plan {
    let input = Input {
        tasks,
        busy,
        existing,
        avoid,
        settings,
        now,
        freeze,
    };
    let stable = attempt(&input, true);
    let mut plan = if stable.conflicts().next().is_none() {
        stable
    } else {
        let fresh = attempt(&input, false);
        if leeway(&fresh, tasks) > leeway(&stable, tasks) {
            fresh
        } else {
            stable
        }
    };
    adopt(&mut plan, existing);
    plan
}

/// How little the conflicts of a plan matter, to compare plans of the same
/// `tasks`: the greater, the better. The priorities of the tasks in
/// conflict, most important first, then their deadlines in the same order.
fn leeway(plan: &Plan, tasks: &[Task]) -> (Vec<u8>, Vec<Timestamp>) {
    let mut conflicts: Vec<(u8, Timestamp)> = plan
        .tasks
        .iter()
        .zip(tasks)
        .filter(|(planned, _)| planned.outcome.is_conflict())
        .map(|(_, task)| {
            let deadline = task.deadline().unwrap_or(Timestamp::MAX);
            (priority_rank(task), deadline)
        })
        .collect();
    conflicts.sort_unstable();
    let (mut priorities, deadlines): (Vec<u8>, Vec<Timestamp>) = conflicts.into_iter().unzip();
    // No further conflict is better than one of any priority.
    priorities.push(u8::MAX);
    (priorities, deadlines)
}

struct Input<'a> {
    tasks: &'a [Task],
    busy: &'a [Busy],
    existing: &'a [Existing],
    avoid: &'a [Avoid],
    settings: &'a Settings,
    now: Timestamp,
    freeze: SignedDuration,
}

/// One plan: with `keep_movable`, valid movable blocks stay; without, only
/// the blocks that must stay do.
#[expect(
    clippy::too_many_lines,
    reason = "the kinds of existing blocks in the order they are kept, read top to bottom"
)]
fn attempt(input: &Input<'_>, keep_movable: bool) -> Plan {
    let &Input {
        tasks,
        busy,
        existing,
        avoid,
        settings,
        now,
        freeze,
    } = input;
    let frozen_until = now.checked_add(freeze).unwrap_or(now);
    let mut state = State::new(settings, busy, now);
    for a in avoid {
        state.avoid(&a.uid, a.start, a.end);
    }
    let index: BTreeMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.uid.as_str(), i))
        .collect();
    let mut blocks: Vec<Vec<(Timestamp, Timestamp, Option<usize>)>> = vec![Vec::new(); tasks.len()];
    let mut taken = vec![SignedDuration::ZERO; tasks.len()];
    let covered = |start: Timestamp, end: Timestamp| {
        busy.iter()
            .any(|b| !b.travel && b.end > b.start && b.start < end && b.end > start)
    };

    let mut order: Vec<usize> = (0..existing.len())
        .filter(|&i| existing[i].end > now && existing[i].end > existing[i].start)
        .collect();
    order.sort_by_key(|&i| (existing[i].start, i));

    // First the blocks that must stay (running or changed by hand), then
    // the frozen ones, which give way to those, so that the movable ones
    // are checked against all of them.
    let mut frozen = Vec::new();
    let mut movable = Vec::new();
    // Blocks that stay, with their task, to push frozen blocks away from.
    let mut pinned: Vec<(Option<usize>, Timestamp, Timestamp)> = Vec::new();
    for &i in &order {
        let e = &existing[i];
        let task = index.get(e.uid.as_str()).copied();
        match task {
            None if e.start < now => {}
            None => continue,
            Some(_) if e.start < now || e.fixed => {}
            Some(_) if e.start < frozen_until => {
                if !covered(e.start, e.end) {
                    frozen.push(i);
                }
                continue;
            }
            Some(_) => {
                if keep_movable {
                    movable.push(i);
                }
                continue;
            }
        }
        let context = task
            .map(|t| tasks[t].context)
            .filter(|&c| c < settings.contexts.len());
        let travel = task.map_or(Travel::NONE, |t| tasks[t].travel);
        state.occupy(&e.uid, context, travel, &[(e.start, e.end)]);
        pinned.push((task, e.start, e.end));
        if let Some(t) = task {
            blocks[t].push((e.start, e.end, Some(i)));
            taken[t] += e.end.duration_since(e.start);
        }
    }

    // A frozen block stays, unless a block that must stay (one lengthened
    // by hand, say) now reaches into it: then it moves later, behind that
    // block, with its length, if it fits there.
    for i in frozen {
        let e = &existing[i];
        let t = index[e.uid.as_str()];
        let task = &tasks[t];
        let length = e.end.duration_since(e.start);
        let start = push_back(&pinned, tasks, t, e.start, length, settings.buffer);
        let end = start.checked_add(length).unwrap_or(start);
        let shifted = start != e.start;
        let in_time = task
            .latest_end
            .is_none_or(|latest| task.travel.around(start, end).1 <= latest);
        let fits = in_time
            && (!shifted
                || (task.context < settings.contexts.len()
                    && !covered(start, end)
                    && room(&state, task, start, end)));
        if fits {
            let context = Some(task.context).filter(|&c| c < settings.contexts.len());
            state.occupy(&task.uid, context, task.travel, &[(start, end)]);
            pinned.push((Some(t), start, end));
            blocks[t].push((start, end, (!shifted).then_some(i)));
            taken[t] += length;
        }
    }

    // A movable block is kept, if it still fits, when its task's turn
    // comes: tasks of a higher rank go first and may take its time.
    let mut kept_movable: Vec<Vec<(Timestamp, Timestamp, usize)>> = vec![Vec::new(); tasks.len()];
    for i in movable {
        let e = &existing[i];
        kept_movable[index[e.uid.as_str()]].push((e.start, e.end, i));
    }
    let fits = |state: &State<'_>, t: usize, start: Timestamp, end: Timestamp, kept| {
        let task = &tasks[t];
        let length = end.duration_since(start);
        let so_far = taken[t] + kept;
        let shape = if let Some(rhythm) = task.worked_in() {
            length <= rhythm.max_unit(settings.min_block)
        } else {
            let max_part = task.part_limit();
            max_part.is_none_or(|max| length <= max)
                && match task.split_with(settings.min_block) {
                    Split::Yes { .. } => true,
                    Split::No => length == task.duration && so_far == SignedDuration::ZERO,
                    // One of the blocks that what is left is cut into; the
                    // rest is then cut into the others.
                    Split::Always { part } => {
                        let (full, last) = cut(part, max_part, task.duration - so_far);
                        (full > 0 && length == part) || last == Some(length)
                    }
                }
        };
        task.context < settings.contexts.len()
            && task.earliest_start.is_none_or(|s| start >= s)
            && task.due.is_none_or(|due| due <= now || end <= due)
            && so_far + length <= task.duration
            && shape
            && room(state, task, start, end)
    };
    let movable = Movable {
        blocks: kept_movable,
        fits: &fits,
    };

    // Plan what is still missing, not before the frozen time.
    let rest: Vec<Task> = tasks
        .iter()
        .zip(&taken)
        .map(|(task, &taken)| Task {
            duration: (task.duration - taken).max(SignedDuration::ZERO),
            earliest_start: Some(
                task.earliest_start
                    .map_or(frozen_until, |s| s.max(frozen_until)),
            ),
            ..task.clone()
        })
        .collect();
    for (t, placed) in schedule(&mut state, &rest, now, Some(&movable))
        .into_iter()
        .enumerate()
    {
        blocks[t].extend(placed);
    }
    for list in &mut blocks {
        list.sort_by_key(|b| b.0);
    }
    assemble(tasks, &blocks, now, state.end())
}

/// Marks new blocks that sit exactly where an unused existing block of the
/// same task is as that block.
fn adopt(plan: &mut Plan, existing: &[Existing]) {
    let mut used: Vec<bool> = vec![false; existing.len()];
    for b in &plan.blocks {
        if let Some(i) = b.existing {
            used[i] = true;
        }
    }
    for b in plan.blocks.iter_mut().filter(|b| b.existing.is_none()) {
        if let Some(i) = (0..existing.len()).find(|&i| {
            !used[i]
                && existing[i].uid == b.uid
                && existing[i].start == b.start
                && existing[i].end == b.end
        }) {
            used[i] = true;
            b.existing = Some(i);
        }
    }
}

/// Where a frozen block of task `t` that starts at `start` can begin
/// without reaching into a `pinned` block: `start` itself, or later, behind
/// the blocks in the way. The gap kept is the buffer, or between blocks of
/// the same task with a rhythm, its break. Blocks at the same place in the
/// same context need none: they are one visit.
fn push_back(
    pinned: &[(Option<usize>, Timestamp, Timestamp)],
    tasks: &[Task],
    t: usize,
    mut start: Timestamp,
    length: SignedDuration,
    buffer: SignedDuration,
) -> Timestamp {
    let task = &tasks[t];
    let same_visit = |other: usize| {
        let other = &tasks[other];
        task.travel.place.is_some()
            && other.travel.place == task.travel.place
            && other.context == task.context
    };
    let gap = |other: Option<usize>| match (other, task.worked_in()) {
        (Some(o), Some(rhythm)) if o == t => rhythm.short_break,
        (Some(o), _) if same_visit(o) => SignedDuration::ZERO,
        _ => buffer,
    };
    let add = |t: Timestamp, d: SignedDuration| t.checked_add(d).unwrap_or(Timestamp::MAX);
    let sub = |t: Timestamp, d: SignedDuration| t.checked_sub(d).unwrap_or(Timestamp::MIN);
    while let Some(end) = pinned
        .iter()
        .filter(|&&(o, s, e)| sub(s, gap(o)) < add(start, length) && add(e, gap(o)) > start)
        .map(|&(o, _, e)| add(e, gap(o)))
        .max()
    {
        start = round_up(end);
    }
    start
}

/// Whether a block of `task` at `[start, end)` is free, lies in a window of
/// the working hours of its context and fits that day's budget, all with
/// its travel (that of its visit, see [`Travel::place`]).
fn room(state: &State<'_>, task: &Task, start: Timestamp, end: Timestamp) -> bool {
    state.fits(task, start, end)
}
