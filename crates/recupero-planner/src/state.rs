//! What is taken so far: busy and planned time, and each context's budget.

use std::borrow::Cow;
use std::collections::BTreeMap;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use crate::{Busy, GRID, Rhythm, Settings, Split, Task, Travel, cut, horizon_end, weekday_index};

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

/// A block at a place ([`Travel::place`]).
#[derive(Debug, Clone)]
struct Stop {
    place: u32,
    context: Option<usize>,
    start: Timestamp,
    end: Timestamp,
    before: SignedDuration,
    after: SignedDuration,
}

/// Blocks at one place in one context that lie back to back: travel before
/// the first of them and after the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Visit {
    place: Option<u32>,
    context: Option<usize>,
    start: Timestamp,
    end: Timestamp,
    before: SignedDuration,
    after: SignedDuration,
}

impl Visit {
    /// The visit with its travel.
    fn span(&self) -> (Timestamp, Timestamp) {
        (sub(self.start, self.before), add(self.end, self.after))
    }

    fn length(&self) -> SignedDuration {
        let (start, end) = self.span();
        end.duration_since(start)
    }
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
    /// Blocks at a place ([`Travel::place`]): their travel is shared with
    /// the blocks of the same visit, so it is not in `occupied`, `blocks`
    /// or `used` but comes from [`State::visits`].
    stops: Vec<Stop>,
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

        // Busy times count in full, also outside the working hours, each on
        // the local days it lies on.
        let mut used = BTreeMap::new();
        for c in 0..settings.contexts.len() {
            let mut counted = Vec::new();
            for b in busy
                .iter()
                .filter(|b| b.budget_of.contains(&c) && b.end > b.start)
            {
                insert(&mut counted, (b.start, b.end));
            }
            let mut date = today;
            while date < last {
                let next = add_days(date, 1);
                let day = (midnight(tz, date), midnight(tz, next));
                let taken = counted.iter().fold(SignedDuration::ZERO, |sum, &(s, e)| {
                    let (s, e) = (s.max(day.0), e.min(day.1));
                    if e > s {
                        sum + e.duration_since(s)
                    } else {
                        sum
                    }
                });
                if taken.is_positive() {
                    used.insert((c, date), taken);
                }
                date = next;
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
            stops: Vec::new(),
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
    ///
    /// A task at a place goes right before or after a visit to that place
    /// if it can, the earliest such time that keeps its due date, so that
    /// it shares the visit's travel; else it is placed like any other.
    pub(crate) fn place(&self, task: &Task, now: Timestamp) -> Vec<(Timestamp, Timestamp)> {
        if let Some(rhythm) = task.worked_in() {
            return self.place_units(task, rhythm, now);
        }
        let from = task.earliest_start.map_or(now, |s| s.max(now));
        if let Some(block) = self.join_visit(task, from, now) {
            return vec![block];
        }
        let mut remaining = task.duration;
        let mut blocks = Vec::new();
        let mut spent: BTreeMap<Date, SignedDuration> = BTreeMap::new();
        let occupied = self.occupied_for(task);
        let travel = task.travel;
        let split = task.split_with(self.settings.min_block);
        let max_part = task.part_limit();

        for slot in self.slots_for(task).iter() {
            if slot.end <= from {
                continue;
            }
            // Nothing fits into a day whose budget is used up.
            if self
                .budget_left(task.context, slot.date)
                .is_some_and(|left| left <= travel.total())
            {
                continue;
            }
            for (mut gap_start, gap_end) in free(&occupied, slot.start.max(from), slot.end) {
                // Windows may lie closer together than the buffer between
                // two parts of the task.
                if let Some(&(_, end)) = blocks.last() {
                    let reserved = add(end, travel.after + self.settings.buffer);
                    gap_start = gap_start.max(reserved);
                }
                // Travel takes the start and the end of the gap.
                let gap_end = sub(gap_end, travel.after);
                loop {
                    let start = round_up(add(gap_start, travel.before));
                    if gap_end <= start {
                        break;
                    }
                    let gap = gap_end.duration_since(start);
                    if gap < self.settings.min_block {
                        break;
                    }
                    let left = self.budget_left(task.context, slot.date).map(|b| {
                        b - travel.total()
                            - spent
                                .get(&slot.date)
                                .copied()
                                .unwrap_or(SignedDuration::ZERO)
                    });
                    let available = left.map_or(gap, |l| gap.min(l));
                    let Some(piece) = part_of(split, max_part, available, remaining) else {
                        break;
                    };
                    let end = add(start, piece);
                    blocks.push((start, end));
                    *spent.entry(slot.date).or_insert(SignedDuration::ZERO) +=
                        piece + travel.total();
                    remaining -= piece;
                    if !remaining.is_positive() {
                        return blocks;
                    }
                    // Only a part of a set length or cut short by the
                    // longest part leaves room in the gap; the next part
                    // follows after the buffer.
                    if max_part.is_none() && !matches!(split, Split::Always { .. }) {
                        break;
                    }
                    gap_start = add(end, self.settings.buffer);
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

        for slot in self.slots_for(task).iter() {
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
                    cursor = round_up(end);
                }
            }
        }
        blocks
    }

    /// What `task` must keep out of: everything occupied, its own blocks
    /// with the rhythm's break around them instead of the buffer, and the
    /// times it must avoid.
    fn occupied_for(&self, task: &Task) -> Cow<'_, [(Timestamp, Timestamp)]> {
        self.occupied_joining(task, &[])
    }

    /// [`State::occupied_for`], with the visits in `joined` as their blocks
    /// alone, without their travel and buffer: a block that joins them may
    /// touch them.
    fn occupied_joining(&self, task: &Task, joined: &[Visit]) -> Cow<'_, [(Timestamp, Timestamp)]> {
        let base = self.occupied_without_visits(task);
        if self.stops.is_empty() {
            return base;
        }
        let mut all = base.into_owned();
        for visit in self.visits() {
            if joined.contains(&visit) {
                insert(&mut all, (visit.start, visit.end));
            } else {
                let (start, end) = visit.span();
                insert(
                    &mut all,
                    (
                        sub(start, self.settings.buffer),
                        add(end, self.settings.buffer),
                    ),
                );
            }
        }
        Cow::Owned(all)
    }

    fn occupied_without_visits(&self, task: &Task) -> Cow<'_, [(Timestamp, Timestamp)]> {
        let own_break = task
            .worked_in()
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
        self.occupy(&task.uid, Some(task.context), task.travel, blocks);
    }

    /// Takes the blocks of the task `owner` (empty if unknown) with their
    /// `travel`: they become occupied and, with a context, use its budget
    /// on the day each block starts.
    pub(crate) fn occupy(
        &mut self,
        owner: &str,
        context: Option<usize>,
        travel: Travel,
        blocks: &[(Timestamp, Timestamp)],
    ) {
        let tz = self.settings.time_zone.clone();
        for &(block_start, block_end) in blocks {
            if let Some(place) = travel.place {
                self.stops.push(Stop {
                    place,
                    context,
                    start: block_start,
                    end: block_end,
                    before: travel.before.max(SignedDuration::ZERO),
                    after: travel.after.max(SignedDuration::ZERO),
                });
                continue;
            }
            let (start, end) = travel.around(block_start, block_end);
            self.blocks.push((owner.to_owned(), start, end));
            insert(
                &mut self.occupied,
                (
                    sub(start, self.settings.buffer),
                    add(end, self.settings.buffer),
                ),
            );
            if let Some(context) = context {
                let date = tz.to_datetime(block_start).date();
                *self
                    .used
                    .entry((context, date))
                    .or_insert(SignedDuration::ZERO) += end.duration_since(start);
            }
        }
    }

    /// The visits: the blocks at a place, those of one place and context
    /// that lie back to back (or overlap) taken together.
    fn visits(&self) -> Vec<Visit> {
        let mut stops: Vec<&Stop> = self.stops.iter().collect();
        stops.sort_by_key(|s| (s.place, s.context, s.start, s.end));
        let mut out: Vec<Visit> = Vec::new();
        for s in stops {
            match out.last_mut() {
                Some(v)
                    if v.place == Some(s.place) && v.context == s.context && s.start <= v.end =>
                {
                    if s.end > v.end {
                        v.end = s.end;
                        v.after = s.after;
                    } else if s.end == v.end {
                        v.after = v.after.max(s.after);
                    }
                }
                _ => out.push(Visit {
                    place: Some(s.place),
                    context: s.context,
                    start: s.start,
                    end: s.end,
                    before: s.before,
                    after: s.after,
                }),
            }
        }
        out
    }

    /// The visit a block of `task` at `[start, end)` would be part of, the
    /// visits it joins (those at its place that end where it starts or
    /// start where it ends), and the time it needs free: the block and the
    /// travel that is not already the joined visits'.
    fn visit_with(
        &self,
        task: &Task,
        start: Timestamp,
        end: Timestamp,
    ) -> (Visit, Vec<Visit>, (Timestamp, Timestamp)) {
        let travel = task.travel;
        let mut visit = Visit {
            place: travel.place,
            context: Some(task.context),
            start,
            end,
            before: travel.before.max(SignedDuration::ZERO),
            after: travel.after.max(SignedDuration::ZERO),
        };
        let joined: Vec<Visit> = match travel.place {
            Some(_) => self
                .visits()
                .into_iter()
                .filter(|v| {
                    v.place == travel.place
                        && v.context == Some(task.context)
                        && (v.end == start || v.start == end)
                })
                .collect(),
            None => Vec::new(),
        };
        let mut needed = visit.span();
        for v in &joined {
            if v.end == start {
                visit.start = v.start;
                visit.before = v.before;
                needed.0 = start;
            } else {
                visit.end = v.end;
                visit.after = v.after;
                needed.1 = end;
            }
        }
        (visit, joined, needed)
    }

    /// Whether a block of `task` at `[start, end)` fits: nothing occupied
    /// overlaps it or the travel it needs (none between it and a visit it
    /// joins), no time the task must avoid, with a rhythm its break to the
    /// task's other blocks is kept; and with its visit's travel it lies in
    /// one window of the working hours of its context (cut to the task's
    /// window and latest end) and fits that day's budget.
    pub(crate) fn fits(&self, task: &Task, start: Timestamp, end: Timestamp) -> bool {
        let (visit, joined, (from, to)) = self.visit_with(task, start, end);
        let overlaps = |&(s, e): &(Timestamp, Timestamp)| s < to && e > from;
        if self.occupied_joining(task, &joined).iter().any(overlaps) {
            return false;
        }
        let (span_start, span_end) = visit.span();
        let extra = visit.length()
            - joined
                .iter()
                .fold(SignedDuration::ZERO, |sum, v| sum + v.length());
        self.window_date(task, span_start, span_end)
            .is_some_and(|date| {
                self.budget_left(task.context, date)
                    .is_none_or(|left| left >= extra)
            })
    }

    /// The earliest block for all of `task` that joins a visit to its
    /// place: right after one or right before one, not before `from`
    /// (travel included), within its due date unless that has passed.
    fn join_visit(
        &self,
        task: &Task,
        from: Timestamp,
        now: Timestamp,
    ) -> Option<(Timestamp, Timestamp)> {
        let place = task.travel.place?;
        let length = task.duration;
        if !length.is_positive() {
            return None;
        }
        let mut candidates: Vec<(Timestamp, Timestamp)> = self
            .visits()
            .iter()
            .filter(|v| v.place == Some(place) && v.context == Some(task.context))
            .flat_map(|v| [(v.end, add(v.end, length)), (sub(v.start, length), v.start)])
            .collect();
        candidates.sort_unstable();
        candidates.into_iter().find(|&(start, end)| {
            let (_, _, (needed, _)) = self.visit_with(task, start, end);
            start == round_up(start)
                && needed >= from
                && task.due.is_none_or(|due| due <= now || end <= due)
                && self.fits(task, start, end)
        })
    }

    /// The local day of the window of `task` (see [`State::slots_for`])
    /// that holds `[start, end)` completely, if one does.
    fn window_date(&self, task: &Task, start: Timestamp, end: Timestamp) -> Option<Date> {
        if task.context >= self.slots.len() {
            return None;
        }
        self.slots_for(task)
            .iter()
            .find(|s| s.start <= start && end <= s.end)
            .map(|s| s.date)
    }

    /// The windows `task` may be planned in: those of its context, each
    /// cut to the task's own [window](Task::window) on its day and to its
    /// [latest end](Task::latest_end).
    fn slots_for(&self, task: &Task) -> Cow<'_, [Slot]> {
        let all = &self.slots[task.context];
        if task.window.is_none() && task.latest_end.is_none() {
            return Cow::Borrowed(all);
        }
        let tz = &self.settings.time_zone;
        Cow::Owned(
            all.iter()
                .filter_map(|slot| {
                    let mut cut = *slot;
                    if let Some(window) = task.window {
                        cut.start = cut.start.max(local(tz, slot.date, window.start));
                        cut.end = cut.end.min(local(tz, slot.date, window.end));
                    }
                    if let Some(latest) = task.latest_end {
                        cut.end = cut.end.min(latest);
                    }
                    (cut.end > cut.start).then_some(cut)
                })
                .collect(),
        )
    }

    pub(crate) fn budget_left(&self, context: usize, date: Date) -> Option<SignedDuration> {
        let budget = self.settings.contexts[context].week[weekday_index(date)].budget?;
        let used = self
            .used
            .get(&(context, date))
            .copied()
            .unwrap_or(SignedDuration::ZERO);
        // Visits count with their travel, on the day they start.
        let tz = &self.settings.time_zone;
        let visits = self
            .visits()
            .iter()
            .filter(|v| v.context == Some(context) && tz.to_datetime(v.start).date() == date)
            .fold(SignedDuration::ZERO, |sum, v| sum + v.length());
        Some(budget - used - visits)
    }
}

/// How much of a task that still needs `remaining` goes into `available`
/// time, split as `split` says and no longer than `max_part`. `None`: no
/// part fits.
fn part_of(
    split: Split,
    max_part: Option<SignedDuration>,
    available: SignedDuration,
    remaining: SignedDuration,
) -> Option<SignedDuration> {
    if !available.is_positive() {
        return None;
    }
    match split {
        Split::No => (available >= remaining).then_some(remaining),
        Split::Always { part } => {
            let piece = match cut(part, max_part, remaining) {
                (0, last) => last?,
                _ => part,
            };
            (available >= piece).then_some(piece)
        }
        Split::Yes { min_part } => {
            let mut piece = available.min(remaining);
            if let Some(max) = max_part {
                piece = piece.min(max);
            }
            let rest = remaining - piece;
            if rest.is_positive() && rest < min_part {
                // Leave a remainder that can still be a part.
                piece = remaining - min_part;
            }
            (piece >= min_part.min(remaining) && piece.is_positive()).then_some(piece)
        }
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
