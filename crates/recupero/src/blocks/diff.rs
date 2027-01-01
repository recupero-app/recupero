//! The writes that bring the ledger in line with a new plan.

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use recupero_planner::Plan;

use super::{Content, Ledger, block_event, block_hash};
use crate::units::UnitKey;

/// One write to the target calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// A new block for a unit.
    Create {
        key: UnitKey,
        start: Timestamp,
        end: Timestamp,
    },
    /// Moves a block, or writes its unit's new title or description (same
    /// times).
    Update {
        index: usize,
        start: Timestamp,
        end: Timestamp,
    },
    Delete {
        index: usize,
    },
}

impl Op {
    /// Index of the block it changes or deletes, in [`Ledger::blocks`].
    #[must_use]
    pub fn index(&self) -> Option<usize> {
        match self {
            Op::Create { .. } => None,
            Op::Update { index, .. } | Op::Delete { index } => Some(*index),
        }
    }
}

/// The writes that turn the ledger's blocks into `plan`.
///
/// `existing` maps the planner's existing blocks to ledger indexes (see
/// [`Ledger::existing`]); `keys` maps the planner's `UID`s to units and
/// `content` holds the title and description of each open unit. Blocks the
/// plan drops are deleted, unless they have started; the blocks of the
/// units in `purge` are deleted even then. A dropped block and a new one of
/// the same unit become a move, so the event keeps its identity. Blocks
/// changed by hand are never moved or rewritten.
#[must_use]
pub fn diff(
    ledger: &Ledger,
    existing: &[usize],
    plan: &Plan,
    keys: &BTreeMap<String, UnitKey>,
    content: &BTreeMap<UnitKey, Content>,
    purge: &BTreeSet<UnitKey>,
    now: Timestamp,
) -> Vec<Op> {
    let kept: BTreeSet<usize> = plan
        .blocks
        .iter()
        .filter_map(|b| b.existing.map(|i| existing[i]))
        .collect();
    let mut dropped: Vec<usize> = existing
        .iter()
        .copied()
        .filter(|i| !kept.contains(i) && ledger.blocks[*i].start >= now)
        .collect();
    let purged = (0..ledger.blocks.len()).filter(|&i| {
        let b = &ledger.blocks[i];
        b.start < now && !kept.contains(&i) && purge.contains(&b.key())
    });

    let mut updates = Vec::new();
    let mut creates = Vec::new();
    for b in plan.blocks.iter().filter(|b| b.existing.is_none()) {
        let Some(key) = keys.get(&b.uid) else {
            continue;
        };
        if let Some(pos) = dropped.iter().position(|&i| {
            let old = &ledger.blocks[i];
            old.key() == *key && !old.fixed
        }) {
            updates.push(Op::Update {
                index: dropped.remove(pos),
                start: b.start,
                end: b.end,
            });
        } else {
            creates.push(Op::Create {
                key: key.clone(),
                start: b.start,
                end: b.end,
            });
        }
    }
    for &i in &kept {
        let block = &ledger.blocks[i];
        let key = block.key();
        if block.fixed || block.end <= now {
            continue;
        }
        let Some(content) = content.get(&key) else {
            continue;
        };
        let event = block_event(
            &block.uid,
            &key,
            (block.start, block.end),
            Some(content),
            0,
            now,
        );
        if block_hash(&event.hash_input()) != block.hash {
            updates.push(Op::Update {
                index: i,
                start: block.start,
                end: block.end,
            });
        }
    }
    let mut deletes: Vec<usize> = dropped.into_iter().chain(purged).collect();
    deletes.sort_unstable();
    deletes
        .into_iter()
        .map(|index| Op::Delete { index })
        .chain(updates)
        .chain(creates)
        .collect()
}

/// A travel block as it should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub key: UnitKey,
    pub start: Timestamp,
    pub end: Timestamp,
    /// Contexts whose daily budget it counts toward.
    pub budget_of: Vec<usize>,
}

/// How far a travel block changed by hand may lie from the trip it stands
/// for.
const FIXED_REACH: SignedDuration = SignedDuration::from_hours(24);

/// Takes out of `wanted` the trips the user already decided on: those in
/// a time where the user deleted or cancelled a travel block of the same
/// kind, and those a travel block changed by hand stands for (the nearest
/// one of the same kind within a day). A travel block to or from an event
/// does so even after it has ended: moved to an earlier time, it is still
/// the trip to that event. An errand planned again needs a new trip.
/// Returns those blocks' indexes in [`Ledger::blocks`] with the contexts
/// of their trip.
pub fn settle_travel(
    ledger: &Ledger,
    wanted: &mut Vec<Wanted>,
    now: Timestamp,
) -> Vec<(usize, Vec<usize>)> {
    wanted.retain(|w| {
        !ledger
            .avoid
            .iter()
            .any(|a| a.key() == w.key && a.start < w.end && a.end > w.start)
    });
    let mut out = Vec::new();
    for (i, b) in ledger.blocks.iter().enumerate() {
        if b.travel.is_none() || !b.fixed || (b.end <= now && b.source.is_some()) {
            continue;
        }
        let key = b.key();
        let nearest = wanted
            .iter()
            .enumerate()
            .filter(|(_, w)| w.key == key)
            .map(|(n, w)| (w.start.duration_since(b.start).abs(), n))
            .filter(|(distance, _)| *distance <= FIXED_REACH)
            .min();
        if let Some((_, n)) = nearest {
            out.push((i, wanted.remove(n).budget_of));
        }
    }
    out
}

/// The writes that turn the ledger's travel blocks into `wanted` (as left
/// by [`settle_travel`]). `keys` holds the kinds of all trips wanted,
/// before settling: a travel block changed by hand stays while its kind is
/// wanted, and goes, like every other travel block, when its event or
/// block is gone. Blocks that have started are never moved or deleted, nor
/// are those of the units in `held` (see [`Ledger::held`]).
/// A trip that has ended is left alone, whether it has a block or not.
#[must_use]
pub fn diff_travel(
    ledger: &Ledger,
    wanted: &[Wanted],
    keys: &BTreeSet<UnitKey>,
    held: &BTreeSet<UnitKey>,
    content: &BTreeMap<UnitKey, Content>,
    now: Timestamp,
) -> Vec<Op> {
    let mut free: Vec<usize> = Vec::new();
    let mut deletes = Vec::new();
    for (i, b) in ledger.blocks.iter().enumerate() {
        if b.travel.is_none() || b.end <= now || held.contains(&b.key()) {
            continue;
        }
        if b.fixed {
            if !keys.contains(&b.key()) && b.start >= now {
                deletes.push(i);
            }
        } else {
            free.push(i);
        }
    }

    let mut updates = Vec::new();
    let mut creates = Vec::new();
    let mut rest = Vec::new();
    // Where a block already is, it stays; its content may need writing.
    for w in wanted.iter().filter(|w| w.end > now) {
        let same = free.iter().position(|&i| {
            let b = &ledger.blocks[i];
            b.key() == w.key && (b.start, b.end) == (w.start, w.end)
        });
        let Some(pos) = same else {
            rest.push(w);
            continue;
        };
        let i = free.remove(pos);
        let b = &ledger.blocks[i];
        let event = block_event(
            &b.uid,
            &w.key,
            (b.start, b.end),
            content.get(&w.key),
            0,
            now,
        );
        if block_hash(&event.hash_input()) != b.hash {
            updates.push(Op::Update {
                index: i,
                start: b.start,
                end: b.end,
            });
        }
    }
    // Others move the nearest block of their kind that has not started.
    for w in rest {
        let nearest = free
            .iter()
            .enumerate()
            .filter(|&(_, &i)| {
                let b = &ledger.blocks[i];
                b.key() == w.key && b.start >= now
            })
            .min_by_key(|&(_, &i)| (ledger.blocks[i].start.duration_since(w.start).abs(), i))
            .map(|(pos, _)| pos);
        match nearest {
            Some(pos) => updates.push(Op::Update {
                index: free.remove(pos),
                start: w.start,
                end: w.end,
            }),
            None => creates.push(Op::Create {
                key: w.key.clone(),
                start: w.start,
                end: w.end,
            }),
        }
    }
    deletes.extend(free.into_iter().filter(|&i| ledger.blocks[i].start >= now));
    deletes.sort_unstable();
    deletes
        .into_iter()
        .map(|index| Op::Delete { index })
        .chain(updates)
        .chain(creates)
        .collect()
}
