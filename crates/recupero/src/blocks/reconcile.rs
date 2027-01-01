//! What the user did: the ledger compared with what the calendar holds.

use std::collections::{BTreeMap, BTreeSet};

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan as _};
use recupero_caldav::{DateValue, Event, EventStatus};

use super::{AvoidEntry, Ledger, LedgerBlock, UID_PREFIX, changed_by_hand};
use crate::units::{UnitKey, leg_name, leg_of};

/// What [`reconcile`] found the user did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Blocks deleted or cancelled by hand.
    pub deleted: usize,
    /// Blocks changed by hand, now fixed.
    pub changed: usize,
    /// Blocks whose marker the user removed: now ordinary events.
    pub released: usize,
    /// Blocks with the marker that were not in the ledger.
    pub adopted: usize,
    /// Of the changed blocks, those made an all-day event on days without
    /// working hours.
    pub without_hours: usize,
}

impl Reconciled {
    #[must_use]
    pub fn any(self) -> bool {
        self.deleted + self.changed + self.released + self.adopted > 0
    }
}

/// Brings the ledger in line with the target calendar's `events` (as read
/// for the planning range, which starts before `now`). `open` holds the
/// units still to be planned; the past blocks of the units in `purge` are
/// kept in the ledger, so that [`diff`] can delete them.
///
/// - A block that is gone, or was cancelled, was deleted by hand: it leaves
///   the ledger and, if it had not ended and its unit is open, its time is
///   kept from that unit.
/// - A block whose hash no longer matches was changed by hand: it becomes
///   fixed, at the time it now has. Another `ETag` alone (an alarm added, a
///   server that rewrote the event) is no change.
///   This also goes for a block that had ended and was moved to a time that
///   has not.
/// - A block without the marker belongs to the user now.
/// - Events with the marker that are not in the ledger are taken in.
/// - A block that is there but cannot be read ([`Reach::unreadable`]) stays
///   as it is.
/// - Other blocks that have ended are not checked; those of units neither open
///   nor to be purged, and avoided times that have passed or whose unit is
///   not open, are dropped.
#[cfg(test)]
pub fn reconcile(
    ledger: &mut Ledger,
    events: &[&Event],
    open: &BTreeSet<UnitKey>,
    purge: &BTreeSet<UnitKey>,
    now: Timestamp,
) -> Reconciled {
    reconcile_within(ledger, events, open, purge, now, &Reach::default())
}

/// Working hours from Monday to Sunday: when the first begins and the last
/// ends, none on a day without any.
pub type Week = [Option<(Time, Time)>; 7];

/// How [`reconcile_within`] reads the target calendar: how far it can tell
/// that a block is gone, and what a time without a time zone means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    /// The time zone of times that have none, as some calendar apps save
    /// them.
    pub tz: TimeZone,
    /// The working hours of each unit, for a block made an all-day event.
    pub hours: BTreeMap<UnitKey, Week>,
    /// Start of the range the target calendar was read for. The blocks
    /// that have ended are checked from here on; none: not at all.
    pub from: Option<Timestamp>,
    /// Hrefs of blocks deleted through the API: gone, however long ago
    /// they lay.
    pub gone: BTreeSet<String>,
    /// Hrefs of objects that are in the target calendar but could not be
    /// read: nobody knows what happened to them.
    pub unreadable: BTreeSet<String>,
}

impl Default for Reach {
    fn default() -> Self {
        Self {
            tz: TimeZone::UTC,
            hours: BTreeMap::new(),
            from: None,
            gone: BTreeSet::new(),
            unreadable: BTreeSet::new(),
        }
    }
}

impl Reach {
    /// When the block `event` of the unit `key` is. As an all-day event, it
    /// is in the working hours of the first of its days that has any.
    /// Without any, the flag is set and the block begins with the day and is
    /// as `long` as it was.
    fn span(
        &self,
        event: &Event,
        key: &UnitKey,
        long: Option<SignedDuration>,
    ) -> Option<(Timestamp, Timestamp, bool)> {
        let (start, end) = event.span(&self.tz)?;
        let DateValue::Date(first) = event.start else {
            return Some((start, end, false));
        };
        if let Some(week) = self.hours.get(key) {
            // A week has every weekday there is.
            for day in first.series(1.day()).take(7) {
                let at = |time: Time| self.tz.to_timestamp(day.to_datetime(time)).ok();
                if at(Time::midnight())? >= end {
                    break;
                }
                let weekday = usize::try_from(day.weekday().to_monday_zero_offset()).ok()?;
                if let Some((from, to)) = week[weekday] {
                    return Some((at(from)?, at(to)?, false));
                }
            }
        }
        let end = long.and_then(|l| start.checked_add(l).ok()).unwrap_or(end);
        Some((start, end, true))
    }
}

/// [`reconcile`], with the blocks that have ended checked within `reach`:
/// one deleted or cancelled by hand leaves the ledger, so its time no
/// longer counts as spent and its unit is planned anew. A block that has
/// ended needs no avoided time.
pub fn reconcile_within(
    ledger: &mut Ledger,
    events: &[&Event],
    open: &BTreeSet<UnitKey>,
    purge: &BTreeSet<UnitKey>,
    now: Timestamp,
    reach: &Reach,
) -> Reconciled {
    let mut by_href: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
    for e in events {
        by_href.entry(e.href.as_str()).or_default().push(e);
    }
    let mut found = Reconciled::default();
    let mut avoid = Vec::new();
    ledger.blocks.retain_mut(|b| {
        let gone = reach.gone.contains(&b.href);
        if !gone && reach.unreadable.contains(&b.href) {
            return true;
        }
        let events = if gone {
            None
        } else {
            by_href.get(b.href.as_str())
        };
        let key = b.key();
        let long = Some(b.end.duration_since(b.start));
        let moved_ahead = || {
            events
                .into_iter()
                .flatten()
                .find(|e| e.recupero_task.is_some())
                .is_some_and(|e| {
                    e.status != EventStatus::Cancelled
                        && changed_by_hand(e, &reach.tz)
                        && reach.span(e, &key, long).is_some_and(|s| s.1 > now)
                })
        };
        if b.end <= now && !moved_ahead() {
            if !open.contains(&key) && !purge.contains(&key) {
                return false;
            }
            let checked = gone || reach.from.is_some_and(|from| b.start >= from);
            if checked && ended_block_deleted(events) {
                found.deleted += 1;
                return false;
            }
            return true;
        }
        let Some(events) = events else {
            found.deleted += 1;
            avoid.push((b.key(), b.start, b.end));
            return false;
        };
        let Some(event) = events.iter().find(|e| e.recupero_task.is_some()) else {
            found.released += 1;
            return false;
        };
        if event.status == EventStatus::Cancelled {
            found.deleted += 1;
            avoid.push((b.key(), b.start, b.end));
            return false;
        }
        if event.etag.is_some() && event.etag == b.etag {
            return true;
        }
        let span = reach.span(event, &key, long);
        if changed_by_hand(event, &reach.tz) {
            let moved = span.is_some_and(|(start, end, _)| (start, end) != (b.start, b.end));
            if !b.fixed || moved {
                found.changed += 1;
            }
            b.fixed = true;
        } else if let Some(hash) = &event.recupero_hash {
            b.hash.clone_from(hash);
        }
        b.etag.clone_from(&event.etag);
        if let Some((start, end, no_hours)) = span {
            found.without_hours += usize::from(no_hours);
            b.start = start;
            b.end = end;
        }
        true
    });
    for (key, start, end) in avoid {
        if end > now && open.contains(&key) {
            ledger.avoid.push(AvoidEntry {
                travel: key.travel.map(|l| leg_name(l).to_owned()),
                task: key.task,
                item: key.item,
                start,
                end,
            });
        }
    }
    ledger
        .avoid
        .retain(|a| a.end > now && open.contains(&a.key()));

    found.adopted = adopt(ledger, &by_href, reach, now);
    found
}

/// Whether a block that has ended was deleted or cancelled, given the
/// events at its href. One whose marker the user removed still counts.
fn ended_block_deleted(events: Option<&Vec<&Event>>) -> bool {
    events.is_none_or(|events| {
        events
            .iter()
            .find(|e| e.recupero_task.is_some())
            .is_some_and(|e| e.status == EventStatus::Cancelled)
    })
}

/// Takes the events with the marker that are not in the ledger into it,
/// except those deleted through the API ([`Reach::gone`]) but perhaps still
/// in the last read. Returns how many.
fn adopt(
    ledger: &mut Ledger,
    by_href: &BTreeMap<&str, Vec<&Event>>,
    reach: &Reach,
    now: Timestamp,
) -> usize {
    let mut adopted = 0;
    let known: BTreeSet<String> = ledger.blocks.iter().map(|b| b.href.clone()).collect();
    for (href, events) in by_href {
        if known.contains(*href) || reach.gone.contains(*href) {
            continue;
        }
        let Some(event) = events.iter().find(|e| {
            e.recupero_task.is_some()
                && e.uid.starts_with(UID_PREFIX)
                && !e.recurring
                && e.status != EventStatus::Cancelled
        }) else {
            continue;
        };
        let Some(task) = &event.recupero_task else {
            continue;
        };
        // A travel block of a kind this build does not know is left alone.
        let travel = match event.recupero_travel.as_deref() {
            None => None,
            Some(name) => match leg_of(name) {
                Some(leg) => Some(leg_name(leg).to_owned()),
                None => continue,
            },
        };
        let key = UnitKey {
            task: task.clone(),
            item: event.recupero_item.clone(),
            travel: travel.as_deref().and_then(leg_of),
        };
        let Some((start, end, _)) = reach.span(event, &key, None) else {
            continue;
        };
        if end <= now {
            continue;
        }
        if let Some(n) = event
            .uid
            .rsplit('-')
            .next()
            .and_then(|n| n.parse::<u64>().ok())
        {
            ledger.next_number = ledger.next_number.max(n + 1);
        }
        adopted += 1;
        let fixed = changed_by_hand(event, &reach.tz);
        ledger.blocks.push(LedgerBlock {
            uid: event.uid.clone(),
            href: (*href).to_owned(),
            etag: event.etag.clone(),
            task: task.clone(),
            item: event.recupero_item.clone(),
            start,
            end,
            fixed,
            sequence: 0,
            hash: event.recupero_hash.clone().unwrap_or_default(),
            written: (!fixed).then(|| end.duration_since(start)),
            travel,
            source: None,
            run: None,
        });
    }
    adopted
}
