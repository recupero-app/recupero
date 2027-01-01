//! The ledger: every block Recupero wrote, and how it is stored.

#[cfg(doc)]
use super::{diff_travel, reconcile_within, settle_travel};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_config::write_atomic;
use recupero_planner::{Avoid, Existing};
use serde::{Deserialize, Serialize};

use super::{LEDGER_FILE_NAME, LEDGER_SCHEMA_VERSION, UNREADABLE_INFIX};
use crate::redact::log;
use crate::units::{UnitKey, leg_of};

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
    pub(super) fn drop_blocks(&mut self, indexes: &BTreeSet<usize>) {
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

    /// The part of [`Ledger::spent`] on each day before the one of `now`,
    /// oldest first. A block counts for the day it ends on, one that ends at
    /// midnight for the day before.
    #[must_use]
    pub fn spent_on_earlier_days(
        &self,
        now: Timestamp,
        runs: &Runs<'_>,
        tz: &TimeZone,
    ) -> BTreeMap<UnitKey, Vec<SignedDuration>> {
        let today = tz.to_datetime(now).date();
        let mut days: BTreeMap<(UnitKey, Date), SignedDuration> = BTreeMap::new();
        for b in self
            .blocks
            .iter()
            .filter(|b| b.end <= now && !b.of_an_earlier_run(runs))
        {
            let last = b.end.checked_sub(SignedDuration::from_nanos(1));
            let day = tz.to_datetime(last.unwrap_or(b.end)).date();
            if day < today {
                *days.entry((b.key(), day)).or_default() += b.end.duration_since(b.start);
            }
        }
        let mut out: BTreeMap<UnitKey, Vec<SignedDuration>> = BTreeMap::new();
        for ((key, _), time) in days {
            out.entry(key).or_default().push(time);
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
