//! The ledger and the target calendar around a plan: reading the ledger,
//! comparing it with the calendar, writing the blocks and reporting it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use recupero_caldav::Task;
use recupero_config::{Calendar, Instance, WriteStatus, write_atomic};
use recupero_planner::{self as planner};

use crate::blocks::{self, Content, LEDGER_FILE_NAME, Ledger};
use crate::redact::{log, object_label};
use crate::travel;
use crate::units::{UnitKey, is_done, units};

use super::report::rfc3339;
use super::{Scheduler, client};

impl Scheduler {
    /// The ledger's blocks that are in the target calendar but could not be
    /// read, by href.
    pub(super) fn unreadable_blocks(&self, target: Option<&Calendar>) -> BTreeSet<String> {
        let mut hrefs = target.map_or_default(|t| self.calendars.unreadable(t.id.as_str()));
        hrefs.retain(|h| {
            self.ledger
                .iter()
                .flat_map(|l| &l.blocks)
                .any(|b| &b.href == h)
        });
        hrefs
    }

    /// Logs the blocks `unreadable` that could be read at the last plan, and
    /// returns what to report about all of them.
    pub(super) fn note_unreadable(
        &mut self,
        target: Option<&Calendar>,
        unreadable: &BTreeSet<String>,
    ) -> Option<String> {
        let target = target?;
        for href in unreadable.difference(&self.unreadable) {
            if self.persist {
                log!(
                    "warning: calendar \"{}\": the block {} cannot be read; it stays as it is until it can",
                    target.id,
                    object_label(href)
                );
            }
        }
        self.unreadable.clone_from(unreadable);
        let first = self.unreadable.first()?;
        let more = match self.unreadable.len() - 1 {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        Some(format!(
            "calendar \"{}\": the block {}{more} cannot be read; it stays as it is until it can",
            target.id,
            object_label(first)
        ))
    }

    /// The units still to be planned, those whose past blocks are to be
    /// deleted (`writing.delete_past_blocks`: the units of the ledger's
    /// blocks that are done, travel included), the keys of the trips the
    /// open errands may have, and the working hours of each unit.
    pub(super) fn unit_sets(
        &self,
        instance: &Instance,
        settings: &planner::Settings,
        tasks: &[(&str, &Task)],
    ) -> UnitSets {
        // Which units there are does not depend on the time spent.
        let all = units(
            instance,
            &settings.time_zone,
            tasks,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let errands = travel::errand_keys(&all).collect();
        let hours = all
            .iter()
            .map(|u| (u.key.clone(), week(&settings.contexts[u.task.context])))
            .collect();
        let open = all.into_iter().map(|u| u.key).collect();
        let mut sets = UnitSets {
            open,
            purge: BTreeSet::new(),
            errands,
            hours,
        };
        if !instance.writing.delete_past_blocks {
            return sets;
        }
        let by_uid: BTreeMap<&str, &Task> =
            tasks.iter().map(|(_, t)| (t.uid.as_str(), *t)).collect();
        sets.purge = self
            .ledger
            .iter()
            .flat_map(|l| &l.blocks)
            .map(blocks::LedgerBlock::key)
            .filter(|k| is_done(&by_uid, k))
            .collect();
        sets
    }

    /// Sends `ops` to the target calendar, or only counts them (dry run,
    /// or the calendar could not be read).
    pub(super) fn write_blocks(
        &mut self,
        instance: &Instance,
        target: &Calendar,
        readable: bool,
        ops: &[blocks::Op],
        content: &BTreeMap<UnitKey, Content>,
        now: Timestamp,
    ) -> blocks::Applied {
        if let Some(error) = &self.ledger_error {
            return blocks::Applied {
                error: Some(error.clone()),
                ..blocks::Applied::default()
            };
        }
        if !readable {
            return blocks::Applied {
                error: Some(
                    "the target calendar could not be read; nothing was written".to_owned(),
                ),
                ..blocks::Applied::default()
            };
        }
        if !self.persist || instance.writing.dry_run || ops.is_empty() {
            return blocks::count(ops);
        }
        match client(&self.agent, &self.secrets_dir, instance, target) {
            Ok(client) => {
                let ledger = self.ledger.as_mut().expect("loaded with a target");
                let path = &self.ledger_path;
                let save = |ledger: &Ledger| save_ledger(ledger, path);
                blocks::apply(&client, ledger, ops, content, now, &self.heartbeat, save)
            }
            Err(error) => blocks::Applied {
                error: Some(error),
                ..blocks::Applied::default()
            },
        }
    }

    /// Writes `plan.json`, unless this is a preview.
    pub(super) fn save_plan(&self, plan: &serde_json::Value) {
        if !self.persist {
            return;
        }
        let mut json = serde_json::to_vec_pretty(plan).expect("the plan serialises to JSON");
        json.push(b'\n');
        if let Err(error) = write_atomic(&self.plan_path, &json) {
            log!(
                "warning: cannot write {}: {error}",
                self.plan_path.display()
            );
        }
    }

    /// Takes in what the user did to the blocks since the last run.
    /// Returns whether the target calendar could be read.
    pub(super) fn reconcile(
        &mut self,
        target: Option<&Calendar>,
        open: &BTreeSet<UnitKey>,
        purge: &BTreeSet<UnitKey>,
        reach: &blocks::Reach,
        now: Timestamp,
    ) -> bool {
        let events = target.and_then(|t| self.calendars.current_events(t.id.as_str()));
        if let (Some(ledger), Some(events)) = (self.ledger.as_mut(), &events) {
            let found = blocks::reconcile_within(ledger, events, open, purge, now, reach);
            self.gone.clear();
            // A preview changes only its own copy of the ledger.
            if found.any() && self.persist {
                log!(
                    "target calendar: {} block(s) deleted, {} changed, {} released by hand, {} found again",
                    found.deleted,
                    found.changed,
                    found.released,
                    found.adopted
                );
            }
            if found.without_hours > 0 && self.persist {
                log!(
                    "warning: target calendar: {} block(s) made an all-day event on a day without working hours; each counts with the length it had, from the start of the day",
                    found.without_hours
                );
            }
        }
        events.is_some()
    }

    /// Logs what was written and reports it.
    pub(super) fn write_status(
        &mut self,
        target: &Calendar,
        applied: blocks::Applied,
        dry_run: bool,
        now: Timestamp,
    ) -> WriteStatus {
        // A preview writes nothing; it only counts what it would write.
        if applied.wrote() && !dry_run && self.persist {
            self.last_write_at = Some(rfc3339(now));
            log!(
                "target calendar: {} block(s) created, {} moved or changed, {} deleted",
                applied.created,
                applied.updated,
                applied.deleted
            );
        }
        self.unsent |= applied.unreachable || applied.postponed > 0;
        if applied.postponed > 0 {
            let reason = applied.error.as_deref().unwrap_or("the worker stops");
            log!(
                "warning: target calendar: {} write(s) postponed: {reason}",
                applied.postponed
            );
        }
        if !applied.conflicts.is_empty() {
            log!(
                "target calendar: {} block(s) changed on the server meanwhile; reading again",
                applied.conflicts.len()
            );
        }
        let count = |f: &dyn Fn(&blocks::LedgerBlock) -> bool| {
            self.ledger.as_ref().map_or(0, |l| {
                u32::try_from(l.blocks.iter().filter(|b| f(b)).count()).unwrap_or(u32::MAX)
            })
        };
        WriteStatus {
            calendar: target.id.as_str().to_owned(),
            dry_run,
            created: applied.created,
            updated: applied.updated,
            deleted: applied.deleted,
            conflicts: u32::try_from(applied.conflicts.len()).unwrap_or(u32::MAX),
            block_count: count(&|_| true),
            fixed_count: count(&|b| b.fixed),
            last_write_at: self.last_write_at.clone(),
            error: applied.error.map(|error| match applied.postponed {
                0 => error,
                n => format!("{error}; {n} more write(s) postponed"),
            }),
        }
    }

    /// Loads the ledger of the target calendar, or drops it without one.
    pub(super) fn load_ledger(&mut self, instance: &Instance) {
        let Some(target) = instance.target() else {
            self.ledger = None;
            self.ledger_error = None;
            return;
        };
        let account = target.account.as_str();
        let collection = target.collection.as_str();
        if self
            .ledger
            .as_ref()
            .is_none_or(|l| l.account != account || l.collection != collection)
        {
            match Ledger::load(&self.ledger_path, account, collection, self.persist) {
                Ok(ledger) => {
                    if self.ledger_error.take().is_some() {
                        log!("{LEDGER_FILE_NAME} can be used again");
                    }
                    self.ledger = Some(ledger);
                }
                Err(error) => {
                    if self.ledger_error.as_ref() != Some(&error) && self.persist {
                        log!("error: {error}");
                    }
                    self.ledger = None;
                    self.ledger_error = Some(error);
                }
            }
        }
    }
}

pub(super) fn save_ledger(ledger: &Ledger, path: &Path) {
    if let Err(error) = ledger.save(path) {
        log!("warning: cannot write {}: {error}", path.display());
    }
}

/// See [`Scheduler::unit_sets`].
pub(super) struct UnitSets {
    pub(super) open: BTreeSet<UnitKey>,
    pub(super) purge: BTreeSet<UnitKey>,
    pub(super) errands: BTreeSet<UnitKey>,
    pub(super) hours: BTreeMap<UnitKey, blocks::Week>,
}

/// When the working hours of `context` begin and end on each weekday.
pub(super) fn week(context: &planner::Context) -> blocks::Week {
    std::array::from_fn(|i| {
        let windows = &context.week[i].windows;
        let start = windows.iter().map(|w| w.start).min()?;
        Some((start, windows.iter().map(|w| w.end).max()?))
    })
}
