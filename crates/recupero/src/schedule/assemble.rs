//! The pieces a plan is put together from: conflicts, titles, the sources
//! of the to-dos and the busy time of blocks that stay.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use recupero_caldav::Task;
use recupero_config::api::{KeptBlocks, KeptReason};
use recupero_config::{Calendar, Conflict, ConflictReason, Instance};
use recupero_planner::{self as planner, Outcome, Plan};

use crate::blocks::{self, Content, Ledger};
use crate::travel;
use crate::units::{Unit, UnitKey};

/// The tasks the plan cannot serve: late or without time, and those with a
/// block moved by hand onto a busy time.
pub(super) fn plan_conflicts(
    plan: &Plan,
    keys: &BTreeMap<String, UnitKey>,
    ledger: &Ledger,
    busy: &[planner::Busy],
    now: Timestamp,
) -> Vec<Conflict> {
    let mut conflicts: Vec<Conflict> = plan
        .conflicts()
        .map(|t| Conflict {
            uid: keys
                .get(&t.uid)
                .map_or_else(|| t.uid.clone(), |k| k.task.clone()),
            reason: if t.outcome == Outcome::Late {
                ConflictReason::Late
            } else {
                ConflictReason::NoTime
            },
        })
        .collect();
    for b in ledger.blocks.iter().filter(|b| b.fixed && b.end > now) {
        if busy
            .iter()
            .any(|x| !x.travel && x.start < b.end && x.end > b.start)
        {
            conflicts.push(Conflict {
                uid: b.task.clone(),
                reason: ConflictReason::PinnedOverlap,
            });
        }
    }
    conflicts
}

/// The title, description and color of each unit, as its blocks carry
/// them.
pub(super) fn content(units: &[Unit]) -> BTreeMap<UnitKey, Content> {
    units
        .iter()
        .map(|u| {
            (
                u.key.clone(),
                Content {
                    title: u.title.clone(),
                    description: u.description.clone(),
                    color: u.color.clone(),
                },
            )
        })
        .collect()
}

/// The planner's `UID` of a unit. A unit that is not planned gets a `UID`
/// no planned one has.
pub(super) fn planner_uid(uids: &BTreeMap<&UnitKey, &str>, key: &UnitKey) -> String {
    uids.get(key).map_or_else(
        || {
            format!(
                "\n{}\n{}",
                key.task,
                key.item.as_deref().unwrap_or_default()
            )
        },
        |u| (*u).to_owned(),
    )
}

/// Adds the trips around the planned blocks of errands to `trips` (sorted
/// by time) and their titles to `content`, less those the user decided on.
pub(super) fn add_errand_trips(
    plan: &Plan,
    units: &[Unit],
    ledger: &Ledger,
    trips: &mut Vec<blocks::Wanted>,
    content: &mut BTreeMap<UnitKey, Content>,
    now: Timestamp,
) {
    let by_uid: BTreeMap<&str, &Unit> = units.iter().map(|u| (u.task.uid.as_str(), u)).collect();
    let (mut errands, errand_content) = travel::errand_trips(plan, &by_uid);
    blocks::settle_travel(ledger, &mut errands, now);
    trips.extend(errands);
    trips.sort_by(|a, b| (a.start, a.end, &a.key).cmp(&(b.start, b.end, &b.key)));
    content.extend(errand_content);
}

/// The task source of each to-do, and which sources have been read.
pub(super) fn sources<'a>(
    instance: &'a Instance,
    tasks: &[(&'a str, &'a Task)],
    unread: &BTreeSet<&'a str>,
) -> blocks::Sources<'a> {
    blocks::Sources {
        of: tasks
            .iter()
            .map(|&(source, t)| (t.uid.as_str(), source))
            .collect(),
        read: instance
            .task_sources
            .iter()
            .map(|s| s.id.as_str())
            .filter(|id| !unread.contains(id))
            .collect(),
        unread: unread.clone(),
    }
}

/// The blocks that stay in the calendar although nothing can be done about
/// them: those `held` for their task list that have not ended, which the
/// plan leaves where they are, and those that cannot be read.
pub(super) fn kept_blocks(
    ledger: &Ledger,
    held: &BTreeSet<UnitKey>,
    unreadable: &BTreeSet<String>,
    target: Option<&Calendar>,
    now: Timestamp,
) -> Vec<KeptBlocks> {
    let mut counts: BTreeMap<(KeptReason, Option<String>), u32> = BTreeMap::new();
    for b in &ledger.blocks {
        let (reason, id) = if unreadable.contains(&b.href) {
            let calendar = target.map(|t| t.id.to_string());
            (KeptReason::Unreadable, calendar)
        } else if b.end > now && held.contains(&b.key()) {
            // A travel block without a source has that of its block.
            let source = b.source.clone().or_else(|| {
                let own = UnitKey {
                    travel: None,
                    ..b.key()
                };
                ledger
                    .blocks
                    .iter()
                    .find(|o| o.key() == own)
                    .and_then(|o| o.source.clone())
            });
            (KeptReason::UnreadTaskList, source)
        } else {
            continue;
        };
        *counts.entry((reason, id)).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|((reason, id), count)| KeptBlocks { reason, id, count })
        .collect()
}

/// The blocks of the units in `held` as busy time: they stay where they
/// are, and the planner knows nothing else about them.
pub(super) fn held_busy<'a>(
    ledger: &'a Ledger,
    held: &'a BTreeSet<UnitKey>,
    now: Timestamp,
) -> impl Iterator<Item = planner::Busy> + 'a {
    ledger
        .blocks
        .iter()
        .filter(move |b| b.end > now && held.contains(&b.key()))
        .map(|b| planner::Busy {
            start: b.start,
            end: b.end,
            budget_of: Vec::new(),
            travel: b.travel.is_some(),
        })
}

/// The busy time of travel: the trips to and from events, less those the
/// user decided on (see [`blocks::settle_travel`]), and the travel blocks
/// changed by hand whose kind is still wanted.
pub(super) fn travel_busy_time(
    ledger: &Ledger,
    trips: &mut Vec<blocks::Wanted>,
    travel_keys: &BTreeSet<UnitKey>,
    now: Timestamp,
) -> Vec<planner::Busy> {
    let fixed: BTreeMap<usize, Vec<usize>> = blocks::settle_travel(ledger, trips, now)
        .into_iter()
        .collect();
    let mut busy: Vec<planner::Busy> = trips
        .iter()
        .map(|w| travel_busy(w.start, w.end, &w.budget_of))
        .collect();
    for (i, b) in ledger.blocks.iter().enumerate() {
        if b.travel.is_some() && b.fixed && b.end > now && travel_keys.contains(&b.key()) {
            let budget_of = fixed.get(&i).map_or(&[][..], Vec::as_slice);
            busy.push(travel_busy(b.start, b.end, budget_of));
        }
    }
    busy
}

/// Travel time as busy time.
pub(super) fn travel_busy(start: Timestamp, end: Timestamp, budget_of: &[usize]) -> planner::Busy {
    planner::Busy {
        start,
        end,
        budget_of: budget_of.to_vec(),
        travel: true,
    }
}
