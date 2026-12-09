//! Recupero's blocks in the target calendar.
//!
//! The ledger (`blocks.json` in the data directory) remembers every block
//! Recupero wrote: where, for which task, at which time and with which
//! `ETag`. Comparing it with what the server holds tells what the user did
//! ([`reconcile`]); comparing it with a new plan gives the writes that bring
//! the calendar in line ([`diff`]), which [`apply`] sends, each one
//! conditional, so that nothing the user changed is ever overwritten.
//!
//! Only blocks in the ledger are changed or deleted. Blocks found in the
//! calendar with Recupero's marker but not in the ledger (after the data
//! directory was lost, say) are taken back into it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_caldav::{BlockEvent, Client, Condition, Event, EventStatus, block_ics};
use recupero_config::{content_hash, write_atomic};
use recupero_planner::{Avoid, Existing, Plan};
use serde::{Deserialize, Serialize};

/// File name of the ledger inside the data directory.
pub const LEDGER_FILE_NAME: &str = "blocks.json";
/// Version of the `blocks.json` format.
pub const LEDGER_SCHEMA_VERSION: u32 = 1;
/// Every block's `UID` starts with this.
pub const UID_PREFIX: &str = "recupero-";
/// Title of a block whose task has none.
pub const UNTITLED: &str = "Untitled task";

/// Everything Recupero wrote to one target calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub schema_version: u32,
    /// Id of the account and path of the target calendar.
    pub account: String,
    pub collection: String,
    /// Number of the next block, part of its `UID`.
    pub next_number: u64,
    /// The blocks, past ones of open tasks included: they count as time
    /// spent on the task.
    pub blocks: Vec<LedgerBlock>,
    /// Times a task must not be planned into again: its blocks the user
    /// deleted or cancelled.
    pub avoid: Vec<AvoidEntry>,
}

/// One block as Recupero knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerBlock {
    pub uid: String,
    pub href: String,
    /// `ETag` of the version last written or seen.
    pub etag: Option<String>,
    /// `UID` of the task.
    pub task: String,
    pub start: Timestamp,
    pub end: Timestamp,
    /// Changed by hand: never moved or changed again, only deleted with
    /// its task.
    pub fixed: bool,
    pub sequence: u32,
    /// Hash of the title written, to notice a renamed task.
    pub title_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvoidEntry {
    /// `UID` of the task.
    pub task: String,
    pub start: Timestamp,
    pub end: Timestamp,
}

impl Ledger {
    #[must_use]
    pub fn new(account: &str, collection: &str) -> Self {
        Self {
            schema_version: LEDGER_SCHEMA_VERSION,
            account: account.to_owned(),
            collection: collection.to_owned(),
            next_number: 1,
            blocks: Vec::new(),
            avoid: Vec::new(),
        }
    }

    /// The ledger for a target calendar from `path`. A missing, unreadable
    /// or foreign ledger (another calendar) gives an empty one; the blocks
    /// already in the calendar are then found again by their marker.
    #[must_use]
    pub fn load(path: &Path, account: &str, collection: &str) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Ledger>(&bytes) {
                Ok(ledger)
                    if ledger.schema_version == LEDGER_SCHEMA_VERSION
                        && ledger.account == account
                        && ledger.collection == collection =>
                {
                    ledger
                }
                Ok(_) => {
                    eprintln!(
                        "{LEDGER_FILE_NAME} belongs to another target calendar; starting a new one"
                    );
                    Self::new(account, collection)
                }
                Err(error) => {
                    eprintln!(
                        "warning: cannot read {LEDGER_FILE_NAME} ({error}); starting a new one"
                    );
                    Self::new(account, collection)
                }
            },
            Err(_) => Self::new(account, collection),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut json = serde_json::to_vec_pretty(self).expect("the ledger serialises to JSON");
        json.push(b'\n');
        write_atomic(path, &json)
    }

    /// Time spent per task: the blocks that have ended.
    #[must_use]
    pub fn spent(&self, now: Timestamp) -> BTreeMap<String, SignedDuration> {
        let mut out: BTreeMap<String, SignedDuration> = BTreeMap::new();
        for b in self.blocks.iter().filter(|b| b.end <= now) {
            *out.entry(b.task.clone()).or_default() += b.end.duration_since(b.start);
        }
        out
    }

    /// The blocks that have not ended, for the planner, with their index in
    /// [`Ledger::blocks`].
    #[must_use]
    pub fn existing(&self, now: Timestamp) -> (Vec<Existing>, Vec<usize>) {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.end > now)
            .map(|(i, b)| {
                (
                    Existing {
                        uid: b.task.clone(),
                        start: b.start,
                        end: b.end,
                        fixed: b.fixed,
                    },
                    i,
                )
            })
            .unzip()
    }

    #[must_use]
    pub fn avoid(&self) -> Vec<Avoid> {
        self.avoid
            .iter()
            .map(|a| Avoid {
                uid: a.task.clone(),
                start: a.start,
                end: a.end,
            })
            .collect()
    }
}

/// The `UID` of a new block: the prefix, 16 hex digits of the task's
/// `UID` hashed (so the href holds no characters from the task) and a
/// running number.
#[must_use]
pub fn block_uid(task: &str, number: u64) -> String {
    format!("{UID_PREFIX}{}-{number}", short_hash(task))
}

/// The first 16 hex digits of the SHA-256 of `text`.
#[must_use]
pub fn short_hash(text: &str) -> String {
    let hash = content_hash(text.as_bytes());
    hash.strip_prefix("sha256:").unwrap_or(&hash)[..16].to_owned()
}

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
}

impl Reconciled {
    #[must_use]
    pub fn any(self) -> bool {
        self.deleted + self.changed + self.released + self.adopted > 0
    }
}

/// Brings the ledger in line with the target calendar's `events` (as read
/// for the planning range, which starts before `now`). `open` holds the
/// `UID`s of the open tasks.
///
/// - A block that is gone, or was cancelled, was deleted by hand: it leaves
///   the ledger and, if it had not ended and its task is open, its time is
///   kept from that task.
/// - A block with another `ETag` than the one written was changed by hand:
///   it becomes fixed, at the time it now has.
/// - A block without the marker belongs to the user now.
/// - Events with the marker that are not in the ledger are taken in.
/// - Blocks that have ended are not checked; those of closed tasks, and
///   avoided times that have passed or whose task is closed, are dropped.
pub fn reconcile(
    ledger: &mut Ledger,
    events: &[&Event],
    open: &BTreeSet<&str>,
    now: Timestamp,
) -> Reconciled {
    let tz = TimeZone::UTC;
    let mut by_href: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
    for e in events {
        by_href.entry(e.href.as_str()).or_default().push(e);
    }
    let mut found = Reconciled::default();
    let mut avoid = Vec::new();
    ledger.blocks.retain_mut(|b| {
        if b.end <= now {
            return open.contains(b.task.as_str());
        }
        let Some(events) = by_href.get(b.href.as_str()) else {
            found.deleted += 1;
            avoid.push((b.task.clone(), b.start, b.end));
            return false;
        };
        let Some(event) = events.iter().find(|e| e.recupero_task.is_some()) else {
            found.released += 1;
            return false;
        };
        if event.status == EventStatus::Cancelled {
            found.deleted += 1;
            avoid.push((b.task.clone(), b.start, b.end));
            return false;
        }
        if event.etag != b.etag || event.etag.is_none() {
            let span = event.span(&tz);
            let moved = span.is_some_and(|s| s != (b.start, b.end));
            if event.etag != b.etag || moved {
                found.changed += 1;
                b.fixed = true;
                b.etag.clone_from(&event.etag);
                if let Some((start, end)) = span {
                    b.start = start;
                    b.end = end;
                }
            }
        }
        true
    });
    for (task, start, end) in avoid {
        if end > now && open.contains(task.as_str()) {
            ledger.avoid.push(AvoidEntry { task, start, end });
        }
    }
    ledger
        .avoid
        .retain(|a| a.end > now && open.contains(a.task.as_str()));

    let known: BTreeSet<String> = ledger.blocks.iter().map(|b| b.href.clone()).collect();
    for (href, events) in &by_href {
        if known.contains(*href) {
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
        let (Some(task), Some((start, end))) = (&event.recupero_task, event.span(&tz)) else {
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
        found.adopted += 1;
        ledger.blocks.push(LedgerBlock {
            uid: event.uid.clone(),
            href: (*href).to_owned(),
            etag: event.etag.clone(),
            task: task.clone(),
            start,
            end,
            fixed: event.recupero_slot != Some((start, end)),
            sequence: 0,
            title_hash: String::new(),
        });
    }
    found
}

/// One write to the target calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// A new block for a task.
    Create {
        task: String,
        start: Timestamp,
        end: Timestamp,
    },
    /// Moves a block, or writes its task's new title (same times).
    Update {
        index: usize,
        start: Timestamp,
        end: Timestamp,
    },
    Delete {
        index: usize,
    },
}

/// The writes that turn the ledger's blocks into `plan`.
///
/// `existing` maps the planner's existing blocks to ledger indexes (see
/// [`Ledger::existing`]); `titles` holds the title hash of each open task.
/// Blocks the plan drops are deleted, unless they have started. A dropped
/// block and a new one of the same task become a move, so the event keeps
/// its identity. Blocks changed by hand are never moved or retitled.
#[must_use]
pub fn diff(
    ledger: &Ledger,
    existing: &[usize],
    plan: &Plan,
    titles: &BTreeMap<String, String>,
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

    let mut updates = Vec::new();
    let mut creates = Vec::new();
    for b in plan.blocks.iter().filter(|b| b.existing.is_none()) {
        if let Some(pos) = dropped.iter().position(|&i| {
            let old = &ledger.blocks[i];
            old.task == b.uid && !old.fixed
        }) {
            updates.push(Op::Update {
                index: dropped.remove(pos),
                start: b.start,
                end: b.end,
            });
        } else {
            creates.push(Op::Create {
                task: b.uid.clone(),
                start: b.start,
                end: b.end,
            });
        }
    }
    for &i in &kept {
        let block = &ledger.blocks[i];
        if !block.fixed
            && block.end > now
            && titles
                .get(&block.task)
                .is_some_and(|t| *t != block.title_hash)
        {
            updates.push(Op::Update {
                index: i,
                start: block.start,
                end: block.end,
            });
        }
    }
    dropped
        .into_iter()
        .map(|index| Op::Delete { index })
        .chain(updates)
        .chain(creates)
        .collect()
}

/// What [`apply`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub created: u32,
    pub updated: u32,
    pub deleted: u32,
    /// Tasks whose block was changed on the server meanwhile (HTTP 412).
    pub conflicts: Vec<String>,
    /// The first other error.
    pub error: Option<String>,
}

impl Applied {
    #[must_use]
    pub fn wrote(&self) -> bool {
        self.created + self.updated + self.deleted > 0
    }
}

/// Counts `ops` without writing (dry run).
#[must_use]
pub fn count(ops: &[Op]) -> Applied {
    let mut out = Applied::default();
    for op in ops {
        match op {
            Op::Create { .. } => out.created += 1,
            Op::Update { .. } => out.updated += 1,
            Op::Delete { .. } => out.deleted += 1,
        }
    }
    out
}

/// Sends `ops` and records the results in the ledger. Every write is
/// conditional: a new block only where nothing is (`If-None-Match: *`),
/// a change or deletion only of the version last seen (`If-Match`). A
/// refused write (412) leaves the block as it is on the server and in the
/// ledger; the next read sees the change and the block becomes fixed.
/// `titles` holds each open task's title.
pub fn apply(
    client: &Client<'_>,
    ledger: &mut Ledger,
    ops: &[Op],
    titles: &BTreeMap<String, String>,
    now: Timestamp,
) -> Applied {
    let mut out = Applied::default();
    let mut removed = BTreeSet::new();
    let title = |task: &str| titles.get(task).map_or(UNTITLED, String::as_str);
    for op in ops {
        let (task, result) = match op {
            Op::Create { task, start, end } => (
                task.clone(),
                create(client, ledger, task, (*start, *end), title(task), now),
            ),
            Op::Update { index, start, end } => {
                let task = ledger.blocks[*index].task.clone();
                let result = update(client, ledger, *index, (*start, *end), title(&task), now);
                (task, result)
            }
            Op::Delete { index } => {
                let block = &ledger.blocks[*index];
                let result = match &block.etag {
                    Some(etag) => client.delete(&block.href, etag),
                    None => Err(refused("DELETE", &block.href)),
                };
                if result.is_ok() {
                    removed.insert(*index);
                }
                (block.task.clone(), result)
            }
        };
        match result {
            Ok(()) => match op {
                Op::Create { .. } => out.created += 1,
                Op::Update { .. } => out.updated += 1,
                Op::Delete { .. } => out.deleted += 1,
            },
            Err(error) if error.is_precondition_failed() => out.conflicts.push(task),
            Err(error) => {
                out.error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    let mut index = 0;
    ledger.blocks.retain(|_| {
        index += 1;
        !removed.contains(&(index - 1))
    });
    out.conflicts.sort();
    out.conflicts.dedup();
    out
}

/// A write refused before it was sent: the block's `ETag` is unknown, so
/// it cannot be changed safely.
fn refused(method: &str, href: &str) -> recupero_caldav::Error {
    recupero_caldav::Error::Status {
        method: method.to_owned(),
        path: href.to_owned(),
        status: 412,
    }
}

/// Writes a new block and records it.
fn create(
    client: &Client<'_>,
    ledger: &mut Ledger,
    task: &str,
    (start, end): (Timestamp, Timestamp),
    summary: &str,
    now: Timestamp,
) -> Result<(), recupero_caldav::Error> {
    let number = ledger.next_number;
    ledger.next_number += 1;
    let uid = block_uid(task, number);
    let collection = ledger.collection.trim_end_matches('/');
    let href = format!("{collection}/{uid}.ics");
    let ics = block_ics(&BlockEvent {
        uid: &uid,
        task_uid: task,
        summary,
        start,
        end,
        sequence: 0,
        stamp: now,
    });
    let etag = write(client, &href, &ics, Condition::Absent)?;
    ledger.blocks.push(LedgerBlock {
        uid,
        href,
        etag,
        task: task.to_owned(),
        start,
        end,
        fixed: false,
        sequence: 0,
        title_hash: short_hash(summary),
    });
    Ok(())
}

/// Moves or retitles a block, only if it is still the version last seen.
fn update(
    client: &Client<'_>,
    ledger: &mut Ledger,
    index: usize,
    (start, end): (Timestamp, Timestamp),
    summary: &str,
    now: Timestamp,
) -> Result<(), recupero_caldav::Error> {
    let block = &ledger.blocks[index];
    let Some(etag) = &block.etag else {
        return Err(refused("PUT", &block.href));
    };
    let sequence = block.sequence + 1;
    let ics = block_ics(&BlockEvent {
        uid: &block.uid,
        task_uid: &block.task,
        summary,
        start,
        end,
        sequence,
        stamp: now,
    });
    let etag = write(client, &block.href, &ics, Condition::Matches(etag))?;
    let block = &mut ledger.blocks[index];
    block.etag = etag;
    block.start = start;
    block.end = end;
    block.sequence = sequence;
    block.title_hash = short_hash(summary);
    Ok(())
}

/// Writes one object and returns its `ETag`, asking for it if the server
/// did not send one with the answer.
fn write(
    client: &Client<'_>,
    href: &str,
    ics: &str,
    condition: Condition<'_>,
) -> Result<Option<String>, recupero_caldav::Error> {
    match client.put(href, ics, condition)? {
        Some(etag) => Ok(Some(etag)),
        None => client.etag(href),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use recupero_caldav::DateValue;
    use recupero_planner::Block;

    fn ts(h: i8, m: i8) -> Timestamp {
        TimeZone::UTC
            .to_timestamp(jiff::civil::date(2027, 1, 4).at(h, m, 0, 0))
            .unwrap()
    }

    fn block(task: &str, n: u64, start: Timestamp, end: Timestamp) -> LedgerBlock {
        let uid = block_uid(task, n);
        LedgerBlock {
            href: format!("/cal/{uid}.ics"),
            uid,
            etag: Some(format!("\"{n}\"")),
            task: task.into(),
            start,
            end,
            fixed: false,
            sequence: 0,
            title_hash: short_hash("Title"),
        }
    }

    fn event_of(b: &LedgerBlock) -> Event {
        Event {
            uid: b.uid.clone(),
            href: b.href.clone(),
            start: DateValue::Instant(b.start),
            end: Some(DateValue::Instant(b.end)),
            duration: None,
            transparent: false,
            status: EventStatus::Confirmed,
            categories: vec![],
            recupero_task: Some(b.task.clone()),
            recupero_slot: Some((b.start, b.end)),
            recurring: false,
            etag: b.etag.clone(),
        }
    }

    fn ledger(blocks: Vec<LedgerBlock>) -> Ledger {
        let mut l = Ledger::new("home", "/cal/");
        l.next_number = 10;
        l.blocks = blocks;
        l
    }

    #[test]
    fn uids_hide_the_task() {
        let uid = block_uid("task@example.org", 3);
        assert!(uid.starts_with(UID_PREFIX));
        assert!(uid.ends_with("-3"));
        assert!(!uid.contains("example"));
        assert_eq!(uid.len(), UID_PREFIX.len() + 16 + 2);
    }

    #[test]
    fn unchanged_blocks_stay_managed() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let e = event_of(&b);
        let mut l = ledger(vec![b.clone()]);
        let open = BTreeSet::from(["a"]);
        let found = reconcile(&mut l, &[&e], &open, ts(8, 0));
        assert!(!found.any());
        assert_eq!(l.blocks, [b]);
    }

    #[test]
    fn a_block_changed_by_hand_becomes_fixed_at_its_new_time() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let mut e = event_of(&b);
        e.start = DateValue::Instant(ts(14, 0));
        e.end = Some(DateValue::Instant(ts(15, 0)));
        e.etag = Some("\"user\"".into());
        let mut l = ledger(vec![b]);
        let found = reconcile(&mut l, &[&e], &BTreeSet::from(["a"]), ts(8, 0));
        assert_eq!(found.changed, 1);
        let b = &l.blocks[0];
        assert!(b.fixed);
        assert_eq!((b.start, b.end), (ts(14, 0), ts(15, 0)));
        assert_eq!(b.etag.as_deref(), Some("\"user\""));
    }

    #[test]
    fn a_deleted_or_cancelled_block_is_avoided() {
        let deleted = block("a", 1, ts(9, 0), ts(10, 0));
        let cancelled = block("b", 2, ts(11, 0), ts(12, 0));
        let mut e = event_of(&cancelled);
        e.status = EventStatus::Cancelled;
        let done = block("c", 3, ts(13, 0), ts(14, 0));
        let mut l = ledger(vec![deleted, cancelled, done]);
        let open = BTreeSet::from(["a", "b"]);
        let found = reconcile(&mut l, &[&e], &open, ts(8, 0));
        assert_eq!(found.deleted, 3);
        assert_eq!(l.blocks, []);
        // c's task is closed: nothing to avoid.
        let avoided: Vec<(&str, Timestamp)> =
            l.avoid.iter().map(|a| (a.task.as_str(), a.start)).collect();
        assert_eq!(avoided, [("a", ts(9, 0)), ("b", ts(11, 0))]);
        // The cancelled event is not taken back in.
        let found = reconcile(&mut l, &[&e], &open, ts(8, 0));
        assert_eq!(found.adopted, 0);
        // Avoided times pass.
        reconcile(&mut l, &[&e], &open, ts(11, 30));
        assert_eq!(l.avoid.len(), 1);
    }

    #[test]
    fn past_blocks_are_kept_for_open_tasks_and_count_as_spent() {
        let past = block("a", 1, ts(7, 0), ts(8, 0));
        let closed = block("b", 2, ts(7, 0), ts(7, 30));
        let mut l = ledger(vec![past, closed]);
        // Past blocks are not in the read range: no deletion.
        let found = reconcile(&mut l, &[], &BTreeSet::from(["a"]), ts(9, 0));
        assert!(!found.any());
        assert_eq!(l.blocks.len(), 1);
        assert_eq!(l.spent(ts(9, 0))["a"], SignedDuration::from_hours(1));
    }

    #[test]
    fn marked_events_are_adopted_and_unmarked_ones_released() {
        let lost = block("a", 41, ts(9, 0), ts(10, 0));
        let mut moved = event_of(&block("a", 42, ts(10, 0), ts(11, 0)));
        moved.start = DateValue::Instant(ts(10, 30));
        moved.end = Some(DateValue::Instant(ts(11, 30)));
        let taken = block("b", 5, ts(12, 0), ts(13, 0));
        let mut unmarked = event_of(&taken);
        unmarked.recupero_task = None;
        let mut l = ledger(vec![taken]);
        let found = reconcile(
            &mut l,
            &[&event_of(&lost), &moved, &unmarked],
            &BTreeSet::from(["a", "b"]),
            ts(8, 0),
        );
        assert_eq!((found.adopted, found.released), (2, 1));
        assert_eq!(l.next_number, 43);
        let fixed: Vec<(u64, bool)> = l
            .blocks
            .iter()
            .map(|b| (b.uid.rsplit('-').next().unwrap().parse().unwrap(), b.fixed))
            .collect();
        assert_eq!(fixed, [(41, false), (42, true)]);
    }

    fn plan_of(blocks: Vec<Block>) -> Plan {
        Plan {
            start: ts(8, 0),
            end: ts(23, 0),
            blocks,
            tasks: vec![],
        }
    }

    fn planned(task: &str, start: Timestamp, end: Timestamp, existing: Option<usize>) -> Block {
        Block {
            uid: task.into(),
            context: 0,
            start,
            end,
            existing,
        }
    }

    #[test]
    fn diff_moves_creates_deletes_and_retitles() {
        let mut fixed = block("c", 3, ts(13, 0), ts(14, 0));
        fixed.fixed = true;
        let l = ledger(vec![
            block("a", 1, ts(9, 0), ts(10, 0)),
            block("b", 2, ts(10, 0), ts(11, 0)),
            fixed,
            block("d", 4, ts(15, 0), ts(16, 0)),
        ]);
        let (_, existing) = l.existing(ts(8, 0));
        let plan = plan_of(vec![
            // a stays; b moves; c (fixed) is dropped; d stays but its task
            // was renamed; e is new.
            planned("a", ts(9, 0), ts(10, 0), Some(0)),
            planned("b", ts(11, 0), ts(12, 0), None),
            planned("d", ts(15, 0), ts(16, 0), Some(3)),
            planned("e", ts(16, 0), ts(17, 0), None),
        ]);
        let titles: BTreeMap<String, String> = [
            ("a", "Title"),
            ("b", "Title"),
            ("d", "Renamed"),
            ("e", "New"),
        ]
        .into_iter()
        .map(|(t, s)| (t.to_owned(), short_hash(s)))
        .collect();
        let ops = diff(&l, &existing, &plan, &titles, ts(8, 0));
        assert_eq!(
            ops,
            [
                Op::Delete { index: 2 },
                Op::Update {
                    index: 1,
                    start: ts(11, 0),
                    end: ts(12, 0)
                },
                Op::Update {
                    index: 3,
                    start: ts(15, 0),
                    end: ts(16, 0)
                },
                Op::Create {
                    task: "e".into(),
                    start: ts(16, 0),
                    end: ts(17, 0)
                },
            ]
        );
    }

    #[test]
    fn running_blocks_are_never_deleted() {
        let l = ledger(vec![block("a", 1, ts(9, 0), ts(10, 0))]);
        let (_, existing) = l.existing(ts(9, 30));
        let ops = diff(&l, &existing, &plan_of(vec![]), &BTreeMap::new(), ts(9, 30));
        assert_eq!(ops, []);
    }
}
