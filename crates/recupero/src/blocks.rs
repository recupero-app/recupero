//! Recupero's blocks in the target calendar.
//!
//! The ledger (`blocks.json` in the data directory) remembers every block
//! Recupero wrote: where, for which task (and checklist item), at which
//! time and with which `ETag` and hash. Comparing it with what the server
//! holds tells what the user did ([`reconcile`]); comparing it with a new
//! plan gives the writes that bring the calendar in line ([`diff`]), which
//! [`apply`] sends, each one conditional, so that nothing the user changed
//! is ever overwritten.
//!
//! Every block carries `X-RECUPERO-HASH`, a hash over what Recupero wrote
//! (see [`recupero_caldav::hash_input`]). If the block's hash no longer
//! matches it, the user changed the block, and it is fixed for good: only
//! deleting it lets Recupero plan that time anew.
//!
//! Only blocks in the ledger are changed or deleted. Blocks found in the
//! calendar with Recupero's marker but not in the ledger (after the data
//! directory was lost, say) are taken back into it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan as _};
use recupero_caldav::{BlockEvent, Client, Condition, DateValue, Event, EventStatus, block_ics};
use recupero_config::{content_hash, write_atomic};
use recupero_planner::{Avoid, Existing, Plan};
use serde::{Deserialize, Serialize};

use crate::health::Heartbeat;
use crate::redact::log;
use crate::text::UNTITLED;
use crate::units::{UnitKey, leg_name, leg_of};

/// File name of the ledger inside the data directory.
pub const LEDGER_FILE_NAME: &str = "blocks.json";
/// Version of the `blocks.json` format.
pub const LEDGER_SCHEMA_VERSION: u32 = 1;
/// A ledger that could not be read is renamed to this and the time, such as
/// `blocks.json.unreadable-20270104T070000Z`.
const UNREADABLE_INFIX: &str = ".unreadable-";
/// Every block's `UID` starts with this.
pub const UID_PREFIX: &str = "recupero-";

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
    /// Key of the checklist item, for a block of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    pub start: Timestamp,
    pub end: Timestamp,
    /// Changed by hand: never moved or changed again, only deleted with
    /// its task.
    pub fixed: bool,
    pub sequence: u32,
    /// `X-RECUPERO-HASH` as last written or seen. Empty for blocks written
    /// before Recupero wrote the hash; they get it with their next write.
    #[serde(default)]
    pub hash: String,
    /// Length of the block as Recupero last wrote it. A block lengthened by
    /// hand adds the difference to its task's estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<SignedDuration>,
    /// For a travel block, which way it goes (`to` or `back`); then `task`
    /// may be the `UID` of an event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel: Option<String>,
    /// Id of the task source the to-do was last seen in. None for travel to
    /// or from an event, for blocks found again by their marker and for
    /// those written before Recupero kept it, until a plan finds their to-do
    /// (see [`Ledger::record_sources`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// For a block of a repeating to-do, the run it was planned for
    /// ([`Task::run`](recupero_caldav::Task::run)); it counts for no other.
    /// None for blocks found again by their marker and for those written
    /// before Recupero kept it, which count for the run a plan first sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// The current run of each repeating to-do, by `UID`.
pub type Runs<'a> = BTreeMap<&'a str, &'a str>;

impl LedgerBlock {
    /// Whether it was planned for an earlier run of its to-do than the
    /// current one.
    fn of_an_earlier_run(&self, runs: &Runs<'_>) -> bool {
        matches!(
            (&self.run, runs.get(self.task.as_str())),
            (Some(then), Some(now)) if then != now
        )
    }

    #[must_use]
    pub fn key(&self) -> UnitKey {
        UnitKey {
            task: self.task.clone(),
            item: self.item.clone(),
            travel: self.travel.as_deref().and_then(leg_of),
        }
    }

    /// Time this block was lengthened by hand.
    #[must_use]
    pub fn extra(&self) -> SignedDuration {
        match self.written {
            Some(written) if self.fixed => {
                (self.end.duration_since(self.start) - written).max(SignedDuration::ZERO)
            }
            _ => SignedDuration::ZERO,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvoidEntry {
    /// `UID` of the task.
    pub task: String,
    /// Key of the checklist item, for a block of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// For travel, which way it goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel: Option<String>,
    pub start: Timestamp,
    pub end: Timestamp,
}

impl AvoidEntry {
    #[must_use]
    pub fn key(&self) -> UnitKey {
        UnitKey {
            task: self.task.clone(),
            item: self.item.clone(),
            travel: self.travel.as_deref().and_then(leg_of),
        }
    }
}

/// Where the known to-dos come from, and which task sources have been read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources<'a> {
    /// The task source of each known to-do, by `UID`.
    pub of: BTreeMap<&'a str, &'a str>,
    /// The configured sources that have been read.
    pub read: BTreeSet<&'a str>,
    /// The configured sources that have not been read successfully yet:
    /// nothing is known about their to-dos.
    pub unread: BTreeSet<&'a str>,
}

impl Sources<'_> {
    /// Whether the to-do `task`, last seen in `source`, may be in a source
    /// that has not been read. While there is one, that also goes for a
    /// to-do whose source is not known or no longer configured (its id may
    /// have changed).
    #[must_use]
    pub fn undecided(&self, task: &str, source: Option<&str>) -> bool {
        !self.unread.is_empty()
            && !self.of.contains_key(task)
            && source.is_none_or(|s| !self.read.contains(s))
    }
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

    /// The ledger for a target calendar from `path`. A missing or foreign
    /// ledger (another calendar) gives an empty one; the blocks already in
    /// the calendar are then found again by their marker.
    ///
    /// # Errors
    ///
    /// If there is a ledger that cannot be read, or that a newer version
    /// wrote. With `set_aside` it is renamed, so that nothing overwrites it;
    /// as long as the renamed file lies there without a new ledger next to
    /// it, this fails: what to do is for the user to decide. The error says
    /// so and names the file.
    pub fn load(
        path: &Path,
        account: &str,
        collection: &str,
        set_aside: bool,
    ) -> Result<Self, String> {
        let (file, reason) = match read_ledger(path) {
            Ok(Some(ledger)) if ledger.account == account && ledger.collection == collection => {
                return Ok(ledger);
            }
            Ok(Some(_)) => {
                log!("{LEDGER_FILE_NAME} belongs to another target calendar; starting a new one");
                return Ok(Self::new(account, collection));
            }
            Ok(None) => match last_set_aside(path) {
                Some(file) => {
                    let reason = match read_ledger(&file) {
                        Err(reason) => reason,
                        Ok(_) => "it was set aside as unreadable, but can be read now".to_owned(),
                    };
                    (file, reason)
                }
                None => return Ok(Self::new(account, collection)),
            },
            Err(reason) => {
                let aside = path.with_file_name(format!(
                    "{LEDGER_FILE_NAME}{UNREADABLE_INFIX}{}",
                    Timestamp::now().strftime("%Y%m%dT%H%M%SZ")
                ));
                if set_aside && std::fs::rename(path, &aside).is_ok() {
                    (aside, reason)
                } else {
                    (path.to_owned(), reason)
                }
            }
        };
        let name = file
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let repair = if file == path {
            String::new()
        } else {
            format!(" and rename it to {LEDGER_FILE_NAME}")
        };
        Err(format!(
            "the record of the blocks, {name} in the data directory, cannot be used: {reason}. Nothing is written to the target calendar until you repair it{repair}, or delete it to start a new one, which loses the time spent on blocks that have ended"
        ))
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut json = serde_json::to_vec_pretty(self).expect("the ledger serialises to JSON");
        json.push(b'\n');
        write_atomic(path, &json)
    }

    /// Takes out the blocks with these indexes.
    fn drop_blocks(&mut self, indexes: &BTreeSet<usize>) {
        let mut index = 0;
        self.blocks.retain(|_| {
            index += 1;
            !indexes.contains(&(index - 1))
        });
    }

    /// The units whose blocks are held: their to-do may be in a task source
    /// that has not been read yet (see [`Sources::undecided`]), so nobody
    /// can say whether it is still open. A travel block without a source
    /// follows the block it belongs to; without one, it is an event's.
    #[must_use]
    pub fn held(&self, sources: &Sources<'_>) -> BTreeSet<UnitKey> {
        let undecided = |b: &&LedgerBlock| sources.undecided(&b.task, b.source.as_deref());
        let mut held: BTreeSet<UnitKey> = self
            .blocks
            .iter()
            .filter(|b| b.travel.is_none() || b.source.is_some())
            .filter(undecided)
            .map(LedgerBlock::key)
            .collect();
        let trips: Vec<UnitKey> = self
            .blocks
            .iter()
            .filter(|b| b.travel.is_some() && b.source.is_none())
            .map(LedgerBlock::key)
            .filter(|k| {
                held.contains(&UnitKey {
                    travel: None,
                    ..k.clone()
                })
            })
            .collect();
        held.extend(trips);
        held
    }

    /// The units of the avoided times whose to-do may be in a task source
    /// that has not been read yet.
    pub fn held_avoid<'a>(
        &'a self,
        sources: &'a Sources<'_>,
    ) -> impl Iterator<Item = UnitKey> + 'a {
        self.avoid
            .iter()
            .filter(|a| sources.undecided(&a.task, None))
            .map(AvoidEntry::key)
    }

    /// Notes with each block the task source its to-do is in now.
    pub fn record_sources(&mut self, sources: &Sources<'_>) {
        for b in &mut self.blocks {
            if let Some(source) = sources.of.get(b.task.as_str()) {
                b.source = Some((*source).to_owned());
            }
        }
    }

    /// Notes with each block of a repeating to-do the run it is for. A block
    /// that has not begun at `now` is for the current one; the others keep
    /// theirs.
    pub fn record_runs(&mut self, runs: &Runs<'_>, now: Timestamp) {
        for b in &mut self.blocks {
            if (b.run.is_none() || b.start > now)
                && let Some(run) = runs.get(b.task.as_str())
            {
                b.run = Some((*run).to_owned());
            }
        }
    }

    /// Where to start reading the target calendar at `now`, so that
    /// [`reconcile_within`] sees which of the blocks that count as
    /// [spent](Ledger::spent) were deleted: the start of the earliest block
    /// that has begun, at most `lookback` back.
    #[must_use]
    pub fn read_from(&self, now: Timestamp, lookback: SignedDuration) -> Timestamp {
        let limit = now.checked_sub(lookback).unwrap_or(now);
        self.blocks
            .iter()
            .filter(|b| b.start < now)
            .map(|b| b.start.max(limit))
            .fold(now, Timestamp::min)
    }

    /// The blocks of the to-do `task` (its checklist items and trips
    /// included) that have begun at `now`.
    pub fn begun(&self, task: &str, now: Timestamp) -> impl Iterator<Item = &LedgerBlock> {
        self.blocks
            .iter()
            .filter(move |b| b.task == task && b.start < now)
    }

    /// Time spent per unit: the blocks that have ended, of a repeating to-do
    /// those of its current run.
    #[must_use]
    pub fn spent(&self, now: Timestamp, runs: &Runs<'_>) -> BTreeMap<UnitKey, SignedDuration> {
        let mut out: BTreeMap<UnitKey, SignedDuration> = BTreeMap::new();
        for b in self
            .blocks
            .iter()
            .filter(|b| b.end <= now && !b.of_an_earlier_run(runs))
        {
            *out.entry(b.key()).or_default() += b.end.duration_since(b.start);
        }
        out
    }

    /// Time per unit by which its blocks were lengthened by hand.
    #[must_use]
    pub fn extra(&self, runs: &Runs<'_>) -> BTreeMap<UnitKey, SignedDuration> {
        let mut out: BTreeMap<UnitKey, SignedDuration> = BTreeMap::new();
        for b in self.blocks.iter().filter(|b| !b.of_an_earlier_run(runs)) {
            let extra = b.extra();
            if extra.is_positive() {
                *out.entry(b.key()).or_default() += extra;
            }
        }
        out
    }

    /// The blocks that have not ended, for the planner, with their index in
    /// [`Ledger::blocks`]. `uid` gives the planner's `UID` of a unit.
    /// Travel blocks are left out: they follow their event or block (see
    /// [`settle_travel`] and [`diff_travel`]).
    #[must_use]
    pub fn existing(
        &self,
        now: Timestamp,
        uid: impl Fn(&UnitKey) -> String,
    ) -> (Vec<Existing>, Vec<usize>) {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.end > now && b.travel.is_none())
            .map(|(i, b)| {
                (
                    Existing {
                        uid: uid(&b.key()),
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
    pub fn avoid(&self, uid: impl Fn(&UnitKey) -> String) -> Vec<Avoid> {
        self.avoid
            .iter()
            .filter(|a| a.travel.is_none())
            .map(|a| Avoid {
                uid: uid(&a.key()),
                start: a.start,
                end: a.end,
            })
            .collect()
    }
}

/// The ledger at `path`, or `None` if there is no such file. The error is
/// the reason it cannot be used.
fn read_ledger(path: &Path) -> Result<Option<Ledger>, String> {
    #[derive(Deserialize)]
    struct Version {
        schema_version: u32,
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    // The version first: a newer format need not fit this one.
    let version = serde_json::from_slice::<Version>(&bytes)
        .map_err(|e| e.to_string())?
        .schema_version;
    if version != LEDGER_SCHEMA_VERSION {
        return Err(format!(
            "it has the format version {version}, this version of Recupero knows {LEDGER_SCHEMA_VERSION}"
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// The ledger that was last set aside next to `path`, if there is one.
fn last_set_aside(path: &Path) -> Option<PathBuf> {
    let prefix = format!("{LEDGER_FILE_NAME}{UNREADABLE_INFIX}");
    std::fs::read_dir(path.parent()?)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(&prefix))
        })
        .max()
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

/// `X-RECUPERO-HASH` for a [`hash_input`](recupero_caldav::hash_input):
/// the first 32 hex digits of its SHA-256.
#[must_use]
pub fn block_hash(input: &str) -> String {
    let hash = content_hash(input.as_bytes());
    hash.strip_prefix("sha256:").unwrap_or(&hash)[..32].to_owned()
}

/// Whether the user changed a block: its hash no longer matches the one
/// written into it, or it has the marker but no hash.
fn changed_by_hand(event: &Event, tz: &TimeZone) -> bool {
    event.recupero_hash.as_ref().is_none_or(|hash| {
        event
            .hash_input(tz)
            .is_none_or(|input| block_hash(&input) != *hash)
    })
}

/// What a block's title, description and color should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    pub title: String,
    pub description: Option<String>,
    /// A CSS3 color name.
    pub color: Option<String>,
}

/// The block as Recupero writes it.
fn block_event<'a>(
    uid: &'a str,
    key: &'a UnitKey,
    (start, end): (Timestamp, Timestamp),
    content: Option<&'a Content>,
    sequence: u32,
    stamp: Timestamp,
) -> BlockEvent<'a> {
    BlockEvent {
        uid,
        task_uid: &key.task,
        item: key.item.as_deref(),
        travel: key.travel.map(leg_name),
        summary: content.map_or(UNTITLED, |c| c.title.as_str()),
        description: content.and_then(|c| c.description.as_deref()),
        color: content.and_then(|c| c.color.as_deref()),
        start,
        end,
        sequence,
        stamp,
        hash: "",
    }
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
    /// Writes not sent, as the server cannot be reached or the worker is to
    /// stop; the next plan makes up for them.
    pub postponed: usize,
    /// Whether a write did not arrive, as the server could not be reached.
    pub unreachable: bool,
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
/// ledger; the next read sees the change and the block becomes fixed. A
/// block that has started and cannot be deleted is given up: Recupero no
/// longer reads it, so it would never learn its new version.
/// `content` holds each open unit's title and description.
///
/// After every write `save` gets the ledger as it then is, so that it tells
/// what is on the server even if the worker is killed. If the server cannot
/// be reached (not: if it refuses one block), or the worker is to stop, the
/// other writes are left out.
pub fn apply(
    client: &Client<'_>,
    ledger: &mut Ledger,
    ops: &[Op],
    content: &BTreeMap<UnitKey, Content>,
    now: Timestamp,
    heartbeat: &Heartbeat,
    save: impl Fn(&Ledger),
) -> Applied {
    let mut out = Applied::default();
    let mut removed = BTreeSet::new();
    for (sent, op) in ops.iter().enumerate() {
        if heartbeat.stopping() {
            out.postponed = ops.len() - sent;
            break;
        }
        heartbeat.beat();
        let (task, result) = match op {
            Op::Create { key, start, end } => (
                key.task.clone(),
                create(client, ledger, key, (*start, *end), content.get(key), now),
            ),
            Op::Update { index, start, end } => {
                let key = ledger.blocks[*index].key();
                let result = update(
                    client,
                    ledger,
                    *index,
                    (*start, *end),
                    content.get(&key),
                    now,
                );
                (key.task, result)
            }
            Op::Delete { index } => {
                let block = &ledger.blocks[*index];
                let result = match &block.etag {
                    Some(etag) => client.delete(&block.href, etag),
                    None => Err(refused("DELETE", &block.href)),
                };
                if result.is_ok() {
                    removed.insert(*index);
                } else if block.start < now
                    && result
                        .as_ref()
                        .is_err_and(recupero_caldav::Error::is_precondition_failed)
                {
                    removed.insert(*index);
                    continue;
                }
                (block.task.clone(), result)
            }
        };
        match result {
            Ok(()) => {
                match op {
                    Op::Create { .. } => out.created += 1,
                    Op::Update { .. } => out.updated += 1,
                    Op::Delete { .. } => out.deleted += 1,
                }
                // The indexes in `ops` hold until all is sent.
                let mut current = ledger.clone();
                current.drop_blocks(&removed);
                save(&current);
            }
            Err(error) if error.is_precondition_failed() => out.conflicts.push(task),
            Err(error) => {
                out.unreachable = error.is_transport();
                out.error.get_or_insert_with(|| error.to_string());
                if out.unreachable {
                    out.postponed = ops.len() - sent - 1;
                    break;
                }
            }
        }
    }
    ledger.drop_blocks(&removed);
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
    key: &UnitKey,
    span: (Timestamp, Timestamp),
    content: Option<&Content>,
    now: Timestamp,
) -> Result<(), recupero_caldav::Error> {
    let number = ledger.next_number;
    ledger.next_number += 1;
    let uid = block_uid(&key.task, number);
    let collection = ledger.collection.trim_end_matches('/');
    let href = format!("{collection}/{uid}.ics");
    let mut event = block_event(&uid, key, span, content, 0, now);
    let hash = block_hash(&event.hash_input());
    event.hash = &hash;
    let etag = write(client, &href, &block_ics(&event), Condition::Absent)?;
    ledger.blocks.push(LedgerBlock {
        href,
        etag,
        task: key.task.clone(),
        item: key.item.clone(),
        start: span.0,
        end: span.1,
        fixed: false,
        sequence: 0,
        hash,
        written: Some(span.1.duration_since(span.0)),
        travel: key.travel.map(|l| leg_name(l).to_owned()),
        source: None,
        run: None,
        uid,
    });
    Ok(())
}

/// Moves a block or writes its new content, only if it is still the
/// version last seen.
fn update(
    client: &Client<'_>,
    ledger: &mut Ledger,
    index: usize,
    span: (Timestamp, Timestamp),
    content: Option<&Content>,
    now: Timestamp,
) -> Result<(), recupero_caldav::Error> {
    let block = &ledger.blocks[index];
    let Some(etag) = &block.etag else {
        return Err(refused("PUT", &block.href));
    };
    let key = block.key();
    let sequence = block.sequence + 1;
    let mut event = block_event(&block.uid, &key, span, content, sequence, now);
    let hash = block_hash(&event.hash_input());
    event.hash = &hash;
    let etag = write(
        client,
        &block.href,
        &block_ics(&event),
        Condition::Matches(etag),
    )?;
    let block = &mut ledger.blocks[index];
    block.etag = etag;
    block.start = span.0;
    block.end = span.1;
    block.sequence = sequence;
    block.hash = hash;
    block.written = Some(span.1.duration_since(span.0));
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

    fn content(title: &str) -> Content {
        Content {
            title: title.into(),
            description: Some("Notes; with\nlines".into()),
            color: Some("teal".into()),
        }
    }

    fn hash_of(uid: &str, key: &UnitKey, span: (Timestamp, Timestamp), c: &Content) -> String {
        block_hash(&block_event(uid, key, span, Some(c), 0, ts(0, 0)).hash_input())
    }

    fn block(task: &str, n: u64, start: Timestamp, end: Timestamp) -> LedgerBlock {
        let uid = block_uid(task, n);
        let key = UnitKey::task(task);
        LedgerBlock {
            href: format!("/cal/{uid}.ics"),
            hash: hash_of(&uid, &key, (start, end), &content("Title")),
            uid,
            etag: Some(format!("\"{n}\"")),
            task: task.into(),
            item: None,
            start,
            end,
            fixed: false,
            sequence: 0,
            written: Some(end.duration_since(start)),
            travel: None,
            source: None,
            run: None,
        }
    }

    /// The block as the server holds it, unchanged.
    fn event_of(b: &LedgerBlock) -> Event {
        let c = content("Title");
        Event {
            uid: b.uid.clone(),
            href: b.href.clone(),
            start: DateValue::Instant(b.start),
            end: Some(DateValue::Instant(b.end)),
            duration: None,
            transparent: false,
            status: EventStatus::Confirmed,
            categories: vec![],
            color: c.color,
            recupero_task: Some(b.task.clone()),
            recupero_hash: Some(b.hash.clone()),
            recupero_item: b.item.clone(),
            recupero_travel: None,
            summary: Some(c.title),
            description: c.description,
            location: None,
            geo: None,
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

    fn keys(tasks: &[&str]) -> BTreeSet<UnitKey> {
        tasks.iter().map(|t| UnitKey::task(t)).collect()
    }

    fn none() -> BTreeSet<UnitKey> {
        BTreeSet::new()
    }

    #[test]
    fn a_block_href_needs_no_encoding_whatever_the_to_dos_uid() {
        let uid = block_uid("a/b c%20#?\u{e4}@example.test", 7);
        assert!(uid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn uids_hide_the_task() {
        let uid = block_uid("task@example.test", 3);
        assert!(uid.starts_with(UID_PREFIX));
        assert!(uid.ends_with("-3"));
        assert!(!uid.contains("example"));
        assert_eq!(uid.len(), UID_PREFIX.len() + 16 + 2);
    }

    #[test]
    fn unchanged_blocks_stay_managed() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let mut e = event_of(&b);
        let mut l = ledger(vec![b.clone()]);
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert!(!found.any());
        assert_eq!(l.blocks.as_slice(), std::slice::from_ref(&b));
        // Another ETag with the same content (an alarm added, the server
        // rewrote the event) is no change by hand.
        e.etag = Some("\"alarm\"".into());
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert!(!found.any());
        assert!(!l.blocks[0].fixed);
        assert_eq!(l.blocks[0].etag.as_deref(), Some("\"alarm\""));
        // Nor is a color name in other case.
        e.color = Some("Teal".into());
        e.etag = Some("\"case\"".into());
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert!(!found.any());
        assert!(!l.blocks[0].fixed);
    }

    #[test]
    fn a_new_color_of_the_task_rewrites_its_blocks() {
        let l = ledger(vec![block("a", 1, ts(9, 0), ts(10, 0))]);
        let (_, existing) = l.existing(ts(8, 0), |k| k.task.clone());
        let plan = plan_of(vec![planned("a", ts(9, 0), ts(10, 0), Some(0))]);
        let diff_with = |color: Option<&str>| {
            let content = BTreeMap::from([(
                UnitKey::task("a"),
                Content {
                    color: color.map(str::to_owned),
                    ..content("Title")
                },
            )]);
            diff(
                &l,
                &existing,
                &plan,
                &key_map(&["a"]),
                &content,
                &none(),
                ts(8, 0),
            )
        };
        assert_eq!(diff_with(Some("teal")), []);
        let update = [Op::Update {
            index: 0,
            start: ts(9, 0),
            end: ts(10, 0),
        }];
        assert_eq!(diff_with(Some("navy")), update);
        assert_eq!(diff_with(None), update);
    }

    #[test]
    fn a_block_changed_by_hand_becomes_fixed_at_its_new_time() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let mut e = event_of(&b);
        e.start = DateValue::Instant(ts(14, 0));
        e.end = Some(DateValue::Instant(ts(15, 30)));
        e.etag = Some("\"user\"".into());
        let mut l = ledger(vec![b]);
        let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
        assert_eq!(found.changed, 1);
        let b = &l.blocks[0];
        assert!(b.fixed);
        assert_eq!((b.start, b.end), (ts(14, 0), ts(15, 30)));
        assert_eq!(b.etag.as_deref(), Some("\"user\""));
        // Lengthened by half an hour: that is extra time for the task.
        assert_eq!(
            l.extra(&Runs::new())[&UnitKey::task("a")],
            SignedDuration::from_mins(30)
        );
    }

    /// Monday 2027-01-04 at `h` in Berlin, one hour ahead of UTC.
    fn berlin(day: i8, h: i8, m: i8) -> Timestamp {
        jiff::civil::date(2027, 1, day)
            .at(h, m, 0, 0)
            .in_tz("Europe/Berlin")
            .unwrap()
            .timestamp()
    }

    /// Berlin, with working hours for "a" from Monday to Friday, 9 to 12
    /// and 13 to 17.
    fn in_berlin() -> Reach {
        let day = Some((Time::constant(9, 0, 0, 0), Time::constant(17, 0, 0, 0)));
        Reach {
            tz: TimeZone::get("Europe/Berlin").unwrap(),
            hours: [(UnitKey::task("a"), [day, day, day, day, day, None, None])].into(),
            from: Some(berlin(4, 0, 0)),
            ..Reach::default()
        }
    }

    #[test]
    fn a_block_that_has_ended_and_is_moved_ahead_is_fixed_there() {
        let b = block("a", 1, ts(9, 0), ts(10, 0));
        let mut e = event_of(&b);
        e.start = DateValue::Instant(berlin(5, 10, 0));
        e.end = Some(DateValue::Instant(berlin(5, 11, 30)));
        e.etag = Some("\"by hand\"".to_owned());
        let open = keys(&["a"]);
        let reach = in_berlin();

        let mut l = ledger(vec![b.clone()]);
        assert_eq!(l.spent(ts(12, 0), &Runs::new()).len(), 1);
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(12, 0), &reach);
        assert_eq!((found.changed, found.deleted, found.adopted), (1, 0, 0));
        assert_eq!(
            (l.blocks[0].start, l.blocks[0].end),
            (berlin(5, 10, 0), berlin(5, 11, 30))
        );
        assert!(l.blocks[0].fixed);
        assert!(
            l.spent(ts(12, 0), &Runs::new()).is_empty(),
            "it is still to be done"
        );
        assert_eq!(
            l.extra(&Runs::new())[&UnitKey::task("a")],
            SignedDuration::from_mins(30)
        );
        let again = reconcile_within(&mut l, &[&e], &open, &none(), ts(12, 0), &reach);
        assert!(!again.any());

        // Moved, but to a time that has passed too: it stays the record it is.
        e.start = DateValue::Instant(ts(7, 0));
        e.end = Some(DateValue::Instant(ts(8, 0)));
        let mut l = ledger(vec![b.clone()]);
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(12, 0), &reach);
        assert!(!found.any());
        assert_eq!(l.blocks, [b]);
    }

    #[test]
    fn a_floating_time_is_read_in_the_configured_time_zone() {
        let span = (berlin(4, 9, 0), berlin(4, 10, 0));
        let mut b = block("a", 1, span.0, span.1);
        let mut e = event_of(&b);
        let floating = |h: i8| DateValue::Floating(jiff::civil::date(2027, 1, 4).at(h, 0, 0, 0));
        let open = keys(&["a"]);
        let reach = in_berlin();

        // Only written in another way: no change.
        e.start = floating(9);
        e.end = Some(floating(10));
        e.etag = Some("\"2\"".to_owned());
        let mut l = ledger(vec![b.clone()]);
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(6, 0), &reach);
        assert!(!found.any());
        b.etag.clone_from(&e.etag);
        assert_eq!(l.blocks, [b.clone()]);

        // Moved to 14:00.
        e.start = floating(14);
        e.end = Some(floating(15));
        e.etag = Some("\"3\"".to_owned());
        let found = reconcile_within(&mut l, &[&e], &open, &none(), ts(6, 0), &reach);
        assert_eq!(found.changed, 1);
        assert!(l.blocks[0].fixed);
        assert_eq!(
            (l.blocks[0].start, l.blocks[0].end),
            (berlin(4, 14, 0), berlin(4, 15, 0))
        );

        // Found again without a ledger, at the same time.
        let mut l = ledger(Vec::new());
        reconcile_within(&mut l, &[&e], &open, &none(), ts(6, 0), &reach);
        assert_eq!(l.blocks[0].start, berlin(4, 14, 0));
    }

    #[test]
    fn an_all_day_block_covers_the_working_hours_of_its_day() {
        let day = |d: i8| DateValue::Date(jiff::civil::date(2027, 1, d));
        let b = block("a", 1, berlin(4, 9, 0), berlin(4, 10, 0));
        // First and last day; when it then is, and whether without hours.
        for (first, last, span, no_hours) in [
            (5, 5, (berlin(5, 9, 0), berlin(5, 17, 0)), 0),
            // From Saturday to Monday: the first day with working hours.
            (9, 11, (berlin(11, 9, 0), berlin(11, 17, 0)), 0),
            // Saturday and Sunday: as long as it was.
            (9, 10, (berlin(9, 0, 0), berlin(9, 1, 0)), 1),
        ] {
            let mut e = event_of(&b);
            e.start = day(first);
            e.end = Some(day(last + 1));
            e.etag = Some("\"by hand\"".to_owned());
            // Before and after the block has ended.
            for now in [berlin(4, 8, 0), berlin(4, 12, 0)] {
                let mut l = ledger(vec![b.clone()]);
                let found =
                    reconcile_within(&mut l, &[&e], &keys(&["a"]), &none(), now, &in_berlin());
                assert_eq!((found.changed, found.without_hours), (1, no_hours));
                assert_eq!(
                    (l.blocks[0].start, l.blocks[0].end),
                    span,
                    "{first} to {last}"
                );
                assert!(l.blocks[0].fixed);
            }
        }
    }

    #[test]
    fn a_note_location_or_status_makes_a_block_fixed() {
        let edits: [fn(&mut Event); 7] = [
            |e| e.summary = Some("Title, mine".into()),
            |e| e.description = Some("My note".into()),
            |e| e.location = Some("Office".into()),
            |e| e.status = EventStatus::Tentative,
            // Colored by hand: the color stays, and so does the block.
            |e| e.color = Some("red".into()),
            |e| e.color = None,
            // A client that dropped the hash but kept the marker.
            |e| e.recupero_hash = None,
        ];
        for (n, edit) in edits.into_iter().enumerate() {
            let b = block("a", 1, ts(9, 0), ts(10, 0));
            let mut e = event_of(&b);
            edit(&mut e);
            e.etag = Some("\"user\"".into());
            let mut l = ledger(vec![b]);
            let found = reconcile(&mut l, &[&e], &keys(&["a"]), &none(), ts(8, 0));
            assert_eq!(found.changed, 1, "edit {n}");
            assert!(l.blocks[0].fixed, "edit {n}");
            // Not lengthened: no extra time.
            assert_eq!(l.extra(&Runs::new()), BTreeMap::new(), "edit {n}");
        }
    }

    #[test]
    fn a_deleted_or_cancelled_block_is_avoided() {
        let deleted = block("a", 1, ts(9, 0), ts(10, 0));
        let mut cancelled = block("b", 2, ts(11, 0), ts(12, 0));
        cancelled.item = Some("item".into());
        let mut e = event_of(&cancelled);
        e.status = EventStatus::Cancelled;
        let done = block("c", 3, ts(13, 0), ts(14, 0));
        let mut l = ledger(vec![deleted, cancelled, done]);
        let open = BTreeSet::from([UnitKey::task("a"), UnitKey::item("b", "item")]);
        let found = reconcile(&mut l, &[&e], &open, &none(), ts(8, 0));
        assert_eq!(found.deleted, 3);
        assert_eq!(l.blocks, []);
        // c's task is closed: nothing to avoid.
        let avoided: Vec<(&str, Option<&str>, Timestamp)> = l
            .avoid
            .iter()
            .map(|a| (a.task.as_str(), a.item.as_deref(), a.start))
            .collect();
        assert_eq!(
            avoided,
            [("a", None, ts(9, 0)), ("b", Some("item"), ts(11, 0))]
        );
        // The cancelled event is not taken back in.
        let found = reconcile(&mut l, &[&e], &open, &none(), ts(8, 0));
        assert_eq!(found.adopted, 0);
        // Avoided times pass.
        reconcile(&mut l, &[&e], &open, &none(), ts(11, 30));
        assert_eq!(l.avoid.len(), 1);
    }

    #[test]
    fn past_blocks_are_kept_for_open_tasks_and_count_as_spent() {
        let past = block("a", 1, ts(7, 0), ts(8, 0));
        let closed = block("b", 2, ts(7, 0), ts(7, 30));
        let purged = block("c", 3, ts(7, 0), ts(7, 30));
        let mut l = ledger(vec![past, closed, purged]);
        // Past blocks are not in the read range: no deletion.
        let found = reconcile(&mut l, &[], &keys(&["a"]), &keys(&["c"]), ts(9, 0));
        assert!(!found.any());
        let left: Vec<&str> = l.blocks.iter().map(|b| b.task.as_str()).collect();
        assert_eq!(left, ["a", "c"]);
        assert_eq!(
            l.spent(ts(9, 0), &Runs::new())[&UnitKey::task("a")],
            SignedDuration::from_hours(1)
        );
    }

    fn reach(from: Timestamp) -> Reach {
        Reach {
            from: Some(from),
            gone: BTreeSet::new(),
            ..Reach::default()
        }
    }

    #[test]
    fn past_blocks_deleted_within_the_read_range_no_longer_count() {
        let deleted = block("a", 1, ts(9, 0), ts(10, 0));
        let cancelled = block("b", 2, ts(10, 0), ts(11, 0));
        let mut cancelled_event = event_of(&cancelled);
        cancelled_event.status = EventStatus::Cancelled;
        let kept = block("c", 3, ts(11, 0), ts(12, 0));
        let kept_event = event_of(&kept);
        let released = block("d", 4, ts(12, 0), ts(13, 0));
        let mut released_event = event_of(&released);
        released_event.recupero_task = None;
        let mut l = ledger(vec![deleted, cancelled, kept, released]);
        let open = keys(&["a", "b", "c", "d"]);

        let found = reconcile_within(
            &mut l,
            &[&cancelled_event, &kept_event, &released_event],
            &open,
            &none(),
            ts(18, 0),
            &reach(ts(8, 0)),
        );

        assert_eq!(found.deleted, 2);
        let left: Vec<&str> = l.blocks.iter().map(|b| b.task.as_str()).collect();
        // A block whose marker was removed still counts as done.
        assert_eq!(left, ["c", "d"]);
        // Past time needs no avoiding.
        assert_eq!(l.avoid, []);
        let spent = l.spent(ts(18, 0), &Runs::new());
        assert!(!spent.contains_key(&UnitKey::task("a")));
        assert!(!spent.contains_key(&UnitKey::task("b")));
        assert_eq!(spent[&UnitKey::task("c")], SignedDuration::from_hours(1));
    }

    #[test]
    fn past_blocks_before_the_read_range_go_only_when_deleted_through_the_api() {
        let early = block("a", 1, ts(7, 0), ts(8, 0));
        let api = block("b", 2, ts(7, 0), ts(8, 0));
        let mut l = ledger(vec![early, api.clone()]);
        let open = keys(&["a", "b"]);
        let mut reach = reach(ts(9, 0));
        reach.gone.insert(api.href.clone());

        let found = reconcile_within(&mut l, &[], &open, &none(), ts(18, 0), &reach);

        assert_eq!(found.deleted, 1);
        let left: Vec<&str> = l.blocks.iter().map(|b| b.task.as_str()).collect();
        assert_eq!(left, ["a"]);
    }

    #[test]
    fn a_future_block_deleted_through_the_api_is_avoided_even_if_still_read() {
        let b = block("a", 1, ts(14, 0), ts(15, 0));
        let e = event_of(&b);
        let mut l = ledger(vec![b.clone()]);
        let reach = Reach {
            from: Some(ts(8, 0)),
            gone: BTreeSet::from([b.href.clone()]),
            ..Reach::default()
        };

        let found = reconcile_within(&mut l, &[&e], &keys(&["a"]), &none(), ts(9, 0), &reach);

        assert_eq!(found.deleted, 1);
        assert_eq!(l.blocks, []);
        assert_eq!(l.avoid.len(), 1);
        // The event, still in the last read, is not taken back in.
        assert_eq!(found.adopted, 0);
    }

    #[test]
    fn calendars_are_read_from_the_earliest_block_that_has_begun() {
        let l = ledger(vec![
            block("a", 1, ts(9, 0), ts(10, 0)),
            block("b", 2, ts(17, 0), ts(18, 0)),
            block("c", 3, ts(22, 0), ts(23, 0)),
        ]);
        let day = SignedDuration::from_hours(24);

        assert_eq!(l.read_from(ts(17, 30), day), ts(9, 0));
        assert_eq!(
            l.read_from(ts(17, 30), SignedDuration::from_hours(2)),
            ts(15, 30)
        );
        assert_eq!(l.read_from(ts(8, 0), day), ts(8, 0));
        assert_eq!(ledger(vec![]).read_from(ts(8, 0), day), ts(8, 0));
    }

    #[test]
    fn the_blocks_of_a_task_that_have_begun() {
        let mut item = block("a", 2, ts(10, 0), ts(11, 0));
        item.item = Some("k".into());
        let l = ledger(vec![
            block("a", 1, ts(8, 0), ts(9, 0)),
            item,
            block("a", 3, ts(12, 0), ts(13, 0)),
            block("b", 4, ts(8, 0), ts(9, 0)),
        ]);

        let begun: Vec<u64> = l
            .begun("a", ts(10, 30))
            .map(|b| b.uid.rsplit('-').next().unwrap().parse().unwrap())
            .collect();

        assert_eq!(begun, [1, 2]);
    }

    #[test]
    fn marked_events_are_adopted_and_unmarked_ones_released() {
        let mut lost = block("a", 41, ts(9, 0), ts(10, 0));
        lost.item = Some("k".into());
        let lost_event = event_of(&lost);
        let mut moved = event_of(&block("a", 42, ts(10, 0), ts(11, 0)));
        moved.start = DateValue::Instant(ts(10, 30));
        moved.end = Some(DateValue::Instant(ts(11, 30)));
        let taken = block("b", 5, ts(12, 0), ts(13, 0));
        let mut unmarked = event_of(&taken);
        unmarked.recupero_task = None;
        let mut l = ledger(vec![taken]);
        let found = reconcile(
            &mut l,
            &[&lost_event, &moved, &unmarked],
            &keys(&["a", "b"]),
            &none(),
            ts(8, 0),
        );
        assert_eq!((found.adopted, found.released), (2, 1));
        assert_eq!(l.next_number, 43);
        let got: Vec<(u64, Option<&str>, bool)> = l
            .blocks
            .iter()
            .map(|b| {
                (
                    b.uid.rsplit('-').next().unwrap().parse().unwrap(),
                    b.item.as_deref(),
                    b.fixed,
                )
            })
            .collect();
        assert_eq!(got, [(41, Some("k"), false), (42, None, true)]);
        assert_eq!(l.blocks[0].hash, lost.hash);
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

    fn key_map(tasks: &[&str]) -> BTreeMap<String, UnitKey> {
        tasks
            .iter()
            .map(|t| ((*t).to_owned(), UnitKey::task(t)))
            .collect()
    }

    #[test]
    fn diff_moves_creates_deletes_and_rewrites() {
        let mut fixed = block("c", 3, ts(13, 0), ts(14, 0));
        fixed.fixed = true;
        let mut old = block("f", 5, ts(17, 0), ts(18, 0));
        old.hash = String::new();
        let l = ledger(vec![
            block("a", 1, ts(9, 0), ts(10, 0)),
            block("b", 2, ts(10, 0), ts(11, 0)),
            fixed,
            block("d", 4, ts(15, 0), ts(16, 0)),
            old,
        ]);
        let (_, existing) = l.existing(ts(8, 0), |k| k.task.clone());
        let plan = plan_of(vec![
            // a stays; b moves; c (fixed) is dropped; d stays but its task
            // was renamed; e is new; f stays but was written before the
            // hash.
            planned("a", ts(9, 0), ts(10, 0), Some(0)),
            planned("b", ts(11, 0), ts(12, 0), None),
            planned("d", ts(15, 0), ts(16, 0), Some(3)),
            planned("e", ts(16, 0), ts(17, 0), None),
            planned("f", ts(17, 0), ts(18, 0), Some(4)),
        ]);
        let content: BTreeMap<UnitKey, Content> = [
            ("a", "Title"),
            ("b", "Title"),
            ("d", "Renamed"),
            ("e", "New"),
            ("f", "Title"),
        ]
        .into_iter()
        .map(|(t, s)| (UnitKey::task(t), content(s)))
        .collect();
        let ops = diff(
            &l,
            &existing,
            &plan,
            &key_map(&["a", "b", "d", "e", "f"]),
            &content,
            &none(),
            ts(8, 0),
        );
        let update = |index, start, end| Op::Update { index, start, end };
        assert_eq!(
            ops,
            [
                Op::Delete { index: 2 },
                update(1, ts(11, 0), ts(12, 0)),
                update(3, ts(15, 0), ts(16, 0)),
                update(4, ts(17, 0), ts(18, 0)),
                Op::Create {
                    key: UnitKey::task("e"),
                    start: ts(16, 0),
                    end: ts(17, 0)
                },
            ]
        );
    }

    #[test]
    fn running_blocks_are_never_deleted_unless_purged() {
        let l = ledger(vec![
            block("a", 1, ts(7, 0), ts(8, 0)),
            block("a", 2, ts(9, 0), ts(10, 0)),
            block("a", 3, ts(11, 0), ts(12, 0)),
        ]);
        let now = ts(9, 30);
        let (_, existing) = l.existing(now, |k| k.task.clone());
        let plan = plan_of(vec![]);
        let none_map = BTreeMap::new();
        let ops = diff(&l, &existing, &plan, &none_map, &none_map_c(), &none(), now);
        assert_eq!(ops, [Op::Delete { index: 2 }]);
        // Done, with `writing.delete_past_blocks`: the past and the
        // running block go too.
        let ops = diff(
            &l,
            &existing,
            &plan,
            &none_map,
            &none_map_c(),
            &keys(&["a"]),
            now,
        );
        assert_eq!(
            ops,
            [
                Op::Delete { index: 0 },
                Op::Delete { index: 1 },
                Op::Delete { index: 2 }
            ]
        );
    }

    fn none_map_c() -> BTreeMap<UnitKey, Content> {
        BTreeMap::new()
    }

    #[test]
    fn written_blocks_hash_like_what_is_read_back() {
        let key = UnitKey::item("task-1", "0123456789abcdef");
        let c = content("Tax return: Receipts");
        let span = (ts(9, 0), ts(9, 15));
        let mut event = block_event("recupero-x-1", &key, span, Some(&c), 3, ts(8, 0));
        let hash = block_hash(&event.hash_input());
        event.hash = &hash;
        let read = recupero_caldav::parse_events("/cal/x.ics", &block_ics(&event)).unwrap();
        assert!(!changed_by_hand(&read[0], &TimeZone::UTC));
        assert_eq!(read[0].recupero_item.as_deref(), key.item.as_deref());
    }

    fn trip_key(event: &str, leg: recupero_planner::Leg) -> UnitKey {
        UnitKey::task(event).trip(leg)
    }

    fn travel_block(event: &str, n: u64, start: Timestamp, end: Timestamp) -> LedgerBlock {
        let key = trip_key(event, recupero_planner::Leg::To);
        let uid = block_uid(event, n);
        LedgerBlock {
            hash: block_hash(
                &block_event(
                    &uid,
                    &key,
                    (start, end),
                    Some(&content("Travel")),
                    0,
                    ts(0, 0),
                )
                .hash_input(),
            ),
            travel: Some("to".into()),
            ..block(event, n, start, end)
        }
    }

    fn wanted(event: &str, start: Timestamp, end: Timestamp) -> Wanted {
        Wanted {
            key: trip_key(event, recupero_planner::Leg::To),
            start,
            end,
            budget_of: vec![0],
        }
    }

    #[test]
    fn travel_blocks_follow_their_event() {
        let l = ledger(vec![
            block("task", 1, ts(9, 0), ts(10, 0)),
            // Stays.
            travel_block("a", 2, ts(9, 40), ts(10, 0)),
            // Its event moved.
            travel_block("b", 3, ts(11, 40), ts(12, 0)),
            // Its event is gone.
            travel_block("c", 4, ts(13, 40), ts(14, 0)),
            // Running: never moved or deleted.
            travel_block("d", 5, ts(7, 50), ts(8, 10)),
        ]);
        let want = [
            wanted("a", ts(9, 40), ts(10, 0)),
            wanted("b", ts(12, 40), ts(13, 0)),
            wanted("e", ts(15, 40), ts(16, 0)),
        ];
        let keys: BTreeSet<UnitKey> = want.iter().map(|w| w.key.clone()).collect();
        let c: BTreeMap<UnitKey, Content> = keys
            .iter()
            .map(|k| (k.clone(), content("Travel")))
            .collect();
        let ops = diff_travel(&l, &want, &keys, &none(), &c, ts(8, 0));
        assert_eq!(
            ops,
            [
                Op::Delete { index: 3 },
                Op::Update {
                    index: 2,
                    start: ts(12, 40),
                    end: ts(13, 0)
                },
                Op::Create {
                    key: trip_key("e", recupero_planner::Leg::To),
                    start: ts(15, 40),
                    end: ts(16, 0)
                },
            ]
        );
        // Unit blocks are not the planner's business here, and travel
        // blocks are not the planner's.
        let (existing, _) = l.existing(ts(8, 0), |k| k.task.clone());
        assert_eq!(existing.len(), 1);
    }

    #[test]
    fn travel_changed_by_hand_or_deleted_stays_so() {
        let mut fixed = travel_block("a", 2, ts(9, 30), ts(10, 0));
        fixed.fixed = true;
        let mut l = ledger(vec![fixed]);
        l.avoid.push(AvoidEntry {
            task: "b".into(),
            item: None,
            travel: Some("to".into()),
            start: ts(11, 40),
            end: ts(12, 0),
        });
        let mut want = vec![
            wanted("a", ts(9, 40), ts(10, 0)),
            wanted("b", ts(11, 40), ts(12, 0)),
            wanted("c", ts(13, 40), ts(14, 0)),
        ];
        let keys: BTreeSet<UnitKey> = want.iter().map(|w| w.key.clone()).collect();
        let settled = settle_travel(&l, &mut want, ts(8, 0));
        assert_eq!(settled, [(0, vec![0])]);
        let left: Vec<&str> = want.iter().map(|w| w.key.task.as_str()).collect();
        assert_eq!(left, ["c"]);
        let ops = diff_travel(&l, &want, &keys, &none(), &BTreeMap::new(), ts(8, 0));
        assert!(matches!(ops.as_slice(), [Op::Create { .. }]), "{ops:?}");
        // Its event gone: the block changed by hand goes too.
        let ops = diff_travel(&l, &[], &none(), &none(), &BTreeMap::new(), ts(8, 0));
        assert_eq!(ops, [Op::Delete { index: 0 }]);
    }

    #[test]
    fn travel_blocks_are_adopted_and_avoided_by_kind() {
        let b = travel_block("a", 7, ts(9, 40), ts(10, 0));
        let mut e = event_of(&b);
        e.recupero_travel = Some("to".into());
        e.summary = Some("Travel".into());
        let open = BTreeSet::from([trip_key("a", recupero_planner::Leg::To)]);
        let mut l = ledger(vec![]);
        let found = reconcile(&mut l, &[&e], &open, &none(), ts(8, 0));
        assert_eq!(found.adopted, 1);
        assert_eq!(l.blocks[0].key(), trip_key("a", recupero_planner::Leg::To));
        assert!(!l.blocks[0].fixed);
        // Deleted by hand: that trip is not written again.
        let found = reconcile(&mut l, &[], &open, &none(), ts(8, 0));
        assert_eq!(found.deleted, 1);
        assert_eq!(l.avoid[0].key(), trip_key("a", recupero_planner::Leg::To));
        assert_eq!(l.avoid(|k| k.task.clone()), []);
        // A kind this build does not know is left alone.
        let mut odd = e.clone();
        odd.recupero_travel = Some("sideways".into());
        let mut l = ledger(vec![]);
        assert_eq!(
            reconcile(&mut l, &[&odd], &open, &none(), ts(8, 0)).adopted,
            0
        );
    }

    #[test]
    fn blocks_are_held_while_their_to_do_may_be_in_an_unread_source() {
        let from = |source: &str, b: LedgerBlock| LedgerBlock {
            source: Some(source.into()),
            ..b
        };
        let (start, end) = (ts(9, 0), ts(10, 0));
        let mut l = ledger(vec![
            from("down", block("down", 1, start, end)),
            from("up", block("gone", 2, start, end)),
            // Its to-do is now known from a source that was read.
            from("down", block("moved", 3, start, end)),
            from("renamed", block("renamed", 4, start, end)),
            block("old", 5, start, end),
            travel_block("old", 6, ts(8, 40), ts(9, 0)),
            // To an event: no block of its own.
            travel_block("event", 7, start, end),
        ]);
        let mut sources = Sources {
            of: BTreeMap::from([("moved", "up")]),
            read: BTreeSet::from(["up"]),
            unread: BTreeSet::from(["down"]),
        };
        let mut want = keys(&["down", "renamed", "old"]);
        want.insert(trip_key("old", recupero_planner::Leg::To));
        assert_eq!(l.held(&sources), want);
        let ops = diff_travel(&l, &[], &none(), &want, &BTreeMap::new(), ts(8, 0));
        assert_eq!(ops, [Op::Delete { index: 6 }]);

        l.record_sources(&sources);
        assert_eq!(l.blocks[2].source.as_deref(), Some("up"));
        assert_eq!(l.blocks[4].source, None);

        // Every source read: nothing is held.
        sources.unread.clear();
        assert_eq!(l.held(&sources), none());
    }

    #[test]
    fn a_trip_that_has_ended_is_not_written_again() {
        // The block of the first trip has ended; that of the same event's
        // next occurrence is still to come and stays where it is.
        let l = ledger(vec![
            travel_block("a", 1, ts(9, 40), ts(10, 0)),
            travel_block("a", 2, ts(14, 40), ts(15, 0)),
        ]);
        let want = [
            wanted("a", ts(9, 40), ts(10, 0)),
            wanted("a", ts(14, 40), ts(15, 0)),
        ];
        let keys = BTreeSet::from([want[0].key.clone()]);
        let c = BTreeMap::from([(want[0].key.clone(), content("Travel"))]);
        assert_eq!(diff_travel(&l, &want, &keys, &none(), &c, ts(10, 0)), []);
    }

    #[test]
    fn a_trip_moved_earlier_by_hand_still_counts_once_it_has_ended() {
        let mut moved = travel_block("a", 1, ts(8, 0), ts(8, 20));
        moved.fixed = true;
        let mut want = vec![wanted("a", ts(9, 40), ts(10, 0))];
        settle_travel(&ledger(vec![moved.clone()]), &mut want, ts(9, 0));
        assert_eq!(want, []);
        // To an errand, which may have been planned again since.
        moved.source = Some("todos".into());
        let mut want = vec![wanted("a", ts(9, 40), ts(10, 0))];
        settle_travel(&ledger(vec![moved]), &mut want, ts(9, 0));
        assert_eq!(want.len(), 1);
    }
}
