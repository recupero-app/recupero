//! What is taken so far: busy and planned time, and each context's budget.

use std::borrow::Cow;
use std::collections::BTreeMap;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use crate::{Busy, GRID, Rhythm, Settings, Split, Task, horizon_end, weekday_index};

/// How many units of a task lie in a row right before `at`, and when the
/// last of them ends. `own` holds the task's blocks, sorted. `None` if no
/// block ends before `at`, or the last one ended a long break or more
/// earlier.
fn row_before(
    own: &[(Timestamp, Timestamp)],
    at: Timestamp,
    rhythm: Rhythm,
) -> Option<(u32, Timestamp)> {
    let gap = rhythm.row_gap();
    let before: Vec<&(Timestamp, Timestamp)> = own.iter().filter(|b| b.1 <= at).collect();
    let last = **before.last()?;
    if at.duration_since(last.1) >= gap {
        return None;
    }
    let mut in_row = 1;
    let mut start = last.0;
    for &&(s, e) in before.iter().rev().skip(1) {
        if e > start || start.duration_since(e) >= gap {
            break;
        }
        in_row += 1;
        start = s;
    }
    Some((in_row, last.1))
}

/// One working-hours window on one day, as absolute times.
#[derive(Debug, Clone, Copy)]
struct Slot {
    start: Timestamp,
    end: Timestamp,
    date: Date,
}

#[derive(Debug, Clone)]
pub(crate) struct State<'a> {
    settings: &'a Settings,
    /// Per context, its windows from `now` to the end, sorted.
    slots: Vec<Vec<Slot>>,
    /// Busy times and blocks, widened by the buffer, sorted, merged.
    occupied: Vec<(Timestamp, Timestamp)>,
    /// Busy times alone, widened by the buffer, sorted, merged.
    busy: Vec<(Timestamp, Timestamp)>,
    /// Blocks taken so far with the UID of their task (empty if unknown).
    blocks: Vec<(String, Timestamp, Timestamp)>,
    /// Budget already used per context and local day.
    used: BTreeMap<(usize, Date), SignedDuration>,
    /// Per task UID, times that task must not be planned into.
    avoid: BTreeMap<String, Vec<(Timestamp, Timestamp)>>,
    end: Timestamp,
}

impl<'a> State<'a> {
    pub(crate) fn new(settings: &'a Settings, busy: &[Busy], now: Timestamp) -> Self {
        let tz = &settings.time_zone;
        let today = tz.to_datetime(now).date();
        let last = add_days(today, i32::from(settings.horizon_days));
        let end = horizon_end(settings, now);

        let slots: Vec<Vec<Slot>> = settings
            .contexts
            .iter()
            .map(|context| {
                let mut slots = Vec::new();
                let mut date = today;
                while date < last {
                    for window in &context.week[weekday_index(date)].windows {
                        let start = local(tz, date, window.start);
                        let stop = local(tz, date, window.end);
                        if stop > start {
                            slots.push(Slot {
                                start,
                                end: stop,
                                date,
                            });
                        }
                    }
                    date = add_days(date, 1);
                }
                slots.sort_by_key(|s| s.start);
                slots
            })
            .collect();

        let mut occupied = Vec::new();
        for b in busy {
            if b.end > b.start {
                insert(
                    &mut occupied,
                    (sub(b.start, settings.buffer), add(b.end, settings.buffer)),
                );
            }
        }

        let mut used = BTreeMap::new();
        for (c, context_slots) in slots.iter().enumerate() {
            let mut counted = Vec::new();
            for b in busy
                .iter()
                .filter(|b| b.budget_of.contains(&c) && b.end > b.start)
            {
                insert(&mut counted, (b.start, b.end));
            }
            for slot in context_slots {
                let overlap = counted.iter().fold(SignedDuration::ZERO, |sum, &(s, e)| {
                    let (s, e) = (s.max(slot.start), e.min(slot.end));
                    if e > s {
                        sum + e.duration_since(s)
                    } else {
                        sum
                    }
                });
                if overlap.is_positive() {
                    *used.entry((c, slot.date)).or_insert(SignedDuration::ZERO) += overlap;
                }
            }
        }

        Self {
            settings,
            slots,
            busy: occupied.clone(),
            occupied,
            blocks: Vec::new(),
            used,
            avoid: BTreeMap::new(),
            end,
        }
    }

    /// Keeps `task_uid` out of `[start, end)`.
    pub(crate) fn avoid(&mut self, task_uid: &str, start: Timestamp, end: Timestamp) {
        if end > start {
            insert(
                self.avoid.entry(task_uid.to_owned()).or_default(),
                (start, end),
            );
        }
    }

    pub(crate) fn context_count(&self) -> usize {
        self.settings.contexts.len()
    }

    pub(crate) fn end(&self) -> Timestamp {
        self.end
    }

    /// Where `task` would go now: earliest fit in its context's free time.
    /// Returns fewer blocks than needed if it does not fit completely; a task
    /// that may not be split gets one block or none.
    pub(crate) fn place(&self, task: &Task, now: Timestamp) -> Vec<(Timestamp, Timestamp)> {
        if let Some(rhythm) = task.rhythm {
            return self.place_units(task, rhythm, now);
        }
        let from = task.earliest_start.map_or(now, |s| s.max(now));
        let mut remaining = task.duration;
        let mut blocks = Vec::new();
        let mut spent: BTreeMap<Date, SignedDuration> = BTreeMap::new();
        let occupied = self.occupied_for(task);

        for slot in &self.slots[task.context] {
            if slot.end <= from {
                continue;
            }
            for (gap_start, gap_end) in free(&occupied, slot.start.max(from), slot.end) {
                let start = round_up(gap_start);
                if gap_end <= start {
                    continue;
                }
                let gap = gap_end.duration_since(start);
                if gap < self.settings.min_block {
                    continue;
                }
                let left = self.budget_left(task.context, slot.date).map(|b| {
                    b - spent
                        .get(&slot.date)
                        .copied()
                        .unwrap_or(SignedDuration::ZERO)
                });
                let available = left.map_or(gap, |l| gap.min(l));
                if !available.is_positive() {
                    continue;
                }
                let piece = match task.split {
                    Split::No => {
                        if available < remaining {
                            continue;
                        }
                        remaining
                    }
                    Split::Yes { min_part } => {
                        let mut piece = available.min(remaining);
                        let rest = remaining - piece;
                        if rest.is_positive() && rest < min_part {
                            // Leave a remainder that can still be a part.
                            piece = remaining - min_part;
                        }
                        if piece < min_part.min(remaining) || !piece.is_positive() {
                            continue;
                        }
                        piece
                    }
                };
                blocks.push((start, add(start, piece)));
                *spent.entry(slot.date).or_insert(SignedDuration::ZERO) += piece;
                remaining -= piece;
                if !remaining.is_positive() {
                    return blocks;
                }
            }
        }
        blocks
    }

    /// [`State::place`] for a task with a rhythm: one block per unit, the
    /// rhythm's breaks kept free between them.
    fn place_units(
        &self,
        task: &Task,
        rhythm: Rhythm,
        now: Timestamp,
    ) -> Vec<(Timestamp, Timestamp)> {
        let from = task.earliest_start.map_or(now, |s| s.max(now));
        let min_block = self.settings.min_block;
        let mut remaining = task.duration;
        let mut blocks: Vec<(Timestamp, Timestamp)> = Vec::new();
        let mut spent: BTreeMap<Date, SignedDuration> = BTreeMap::new();
        let occupied = self.occupied_for(task);
        let committed: Vec<(Timestamp, Timestamp)> = self
            .blocks
            .iter()
            .filter(|(uid, _, _)| *uid == task.uid)
            .map(|&(_, s, e)| (s, e))
            .collect();

        for slot in &self.slots[task.context] {
            if slot.end <= from {
                continue;
            }
            for (gap_start, gap_end) in free(&occupied, slot.start.max(from), slot.end) {
                let mut cursor = round_up(gap_start);
                loop {
                    let mut own: Vec<(Timestamp, Timestamp)> =
                        committed.iter().chain(&blocks).copied().collect();
                    own.sort_unstable();
                    if let Some((in_row, last_end)) = row_before(&own, cursor, rhythm) {
                        cursor = cursor.max(round_up(add(last_end, rhythm.break_after(in_row))));
                    }
                    if cursor >= gap_end {
                        break;
                    }
                    let gap = gap_end.duration_since(cursor);
                    let piece = rhythm.unit(remaining, min_block);
                    if gap < piece || gap < min_block {
                        break;
                    }
                    let used = spent
                        .get(&slot.date)
                        .copied()
                        .unwrap_or(SignedDuration::ZERO);
                    if self
                        .budget_left(task.context, slot.date)
                        .is_some_and(|left| left - used < piece)
                    {
                        break;
                    }
                    let end = add(cursor, piece);
                    blocks.push((cursor, end));
                    *spent.entry(slot.date).or_insert(SignedDuration::ZERO) += piece;
                    remaining -= piece;
                    if !remaining.is_positive() {
                        return blocks;
                    }
                    cursor = end;
                }
            }
        }
        blocks
    }

    /// What `task` must keep out of: everything occupied, its own blocks
    /// with the rhythm's break around them instead of the buffer, and the
    /// times it must avoid.
    fn occupied_for(&self, task: &Task) -> Cow<'_, [(Timestamp, Timestamp)]> {
        let own_break = task
            .rhythm
            .filter(|_| self.blocks.iter().any(|(uid, _, _)| *uid == task.uid));
        let avoid = self.avoid.get(&task.uid);
        if own_break.is_none() && avoid.is_none() {
            return Cow::Borrowed(&self.occupied);
        }
        let mut all = match own_break {
            Some(rhythm) => {
                let mut all = self.busy.clone();
                for (uid, start, end) in &self.blocks {
                    let pad = if *uid == task.uid {
                        rhythm.short_break
                    } else {
                        self.settings.buffer
                    };
                    insert(&mut all, (sub(*start, pad), add(*end, pad)));
                }
                all
            }
            None => self.occupied.clone(),
        };
        for &interval in avoid.into_iter().flatten() {
            insert(&mut all, interval);
        }
        Cow::Owned(all)
    }

    /// Takes the blocks: they become occupied and use the budget.
    pub(crate) fn commit(&mut self, task: &Task, blocks: &[(Timestamp, Timestamp)]) {
        self.occupy(&task.uid, Some(task.context), blocks);
    }

    /// Takes the blocks of the task `owner` (empty if unknown): they become
    /// occupied and, with a context, use its budget.
    pub(crate) fn occupy(
        &mut self,
        owner: &str,
        context: Option<usize>,
        blocks: &[(Timestamp, Timestamp)],
    ) {
        let tz = self.settings.time_zone.clone();
        for &(start, end) in blocks {
            self.blocks.push((owner.to_owned(), start, end));
            insert(
                &mut self.occupied,
                (
                    sub(start, self.settings.buffer),
                    add(end, self.settings.buffer),
                ),
            );
            if let Some(context) = context {
                let date = tz.to_datetime(start).date();
                *self
                    .used
                    .entry((context, date))
                    .or_insert(SignedDuration::ZERO) += end.duration_since(start);
            }
        }
    }

    /// Whether `[start, end)` is free for a block of `task`: nothing
    /// occupied overlaps it, no time the task must avoid, and with a rhythm
    /// its break to the task's other blocks is kept.
    pub(crate) fn is_free(&self, task: &Task, start: Timestamp, end: Timestamp) -> bool {
        let overlaps = |&(s, e): &(Timestamp, Timestamp)| s < end && e > start;
        !self.occupied_for(task).iter().any(overlaps)
    }

    /// The local day of the working-hours window of `context` that holds
    /// `[start, end)` completely, if one does.
    pub(crate) fn window_date(
        &self,
        context: usize,
        start: Timestamp,
        end: Timestamp,
    ) -> Option<Date> {
        self.slots
            .get(context)?
            .iter()
            .find(|s| s.start <= start && end <= s.end)
            .map(|s| s.date)
    }

    pub(crate) fn budget_left(&self, context: usize, date: Date) -> Option<SignedDuration> {
        let budget = self.settings.contexts[context].week[weekday_index(date)].budget?;
        let used = self
            .used
            .get(&(context, date))
            .copied()
            .unwrap_or(SignedDuration::ZERO);
        Some(budget - used)
    }
}

/// Free parts of `[from, to)` between the sorted `occupied` intervals, in
/// order.
fn free(
    occupied: &[(Timestamp, Timestamp)],
    from: Timestamp,
    to: Timestamp,
) -> Vec<(Timestamp, Timestamp)> {
    let mut gaps = Vec::new();
    let mut cursor = from;
    for &(s, e) in occupied {
        if e <= cursor {
            continue;
        }
        if s >= to {
            break;
        }
        if s > cursor {
            gaps.push((cursor, s));
        }
        cursor = cursor.max(e);
        if cursor >= to {
            break;
        }
    }
    if cursor < to {
        gaps.push((cursor, to));
    }
    gaps
}

/// Adds an interval to a sorted list of disjoint intervals, merging overlaps.
fn insert(intervals: &mut Vec<(Timestamp, Timestamp)>, new: (Timestamp, Timestamp)) {
    let pos = intervals.partition_point(|&(s, _)| s < new.0);
    intervals.insert(pos, new);
    let mut merged: Vec<(Timestamp, Timestamp)> = Vec::with_capacity(intervals.len());
    for &(s, e) in intervals.iter() {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    *intervals = merged;
}

pub(crate) fn round_up(t: Timestamp) -> Timestamp {
    let grid = GRID.as_secs();
    let secs = t.as_second();
    let exact = t.subsec_nanosecond() == 0 && secs.rem_euclid(grid) == 0;
    if exact {
        return t;
    }
    let up = (secs.div_euclid(grid) + 1) * grid;
    Timestamp::from_second(up).unwrap_or(Timestamp::MAX)
}

fn add(t: Timestamp, d: SignedDuration) -> Timestamp {
    t.checked_add(d).unwrap_or(Timestamp::MAX)
}

fn sub(t: Timestamp, d: SignedDuration) -> Timestamp {
    t.checked_sub(d).unwrap_or(Timestamp::MIN)
}

pub(crate) fn add_days(date: Date, days: i32) -> Date {
    date.checked_add(jiff::Span::new().days(days))
        .unwrap_or(Date::MAX)
}

/// A local time on a date; times that do not exist or exist twice (clock
/// change) resolve like most calendars do: later for a gap, earlier for an
/// overlap.
fn local(tz: &TimeZone, date: Date, time: jiff::civil::Time) -> Timestamp {
    tz.to_timestamp(date.to_datetime(time))
        .unwrap_or(Timestamp::MAX)
}

pub(crate) fn midnight(tz: &TimeZone, date: Date) -> Timestamp {
    local(tz, date, jiff::civil::Time::midnight())
}
