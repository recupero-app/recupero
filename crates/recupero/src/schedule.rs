//! Turns tasks and calendar events into a plan, and the plan into blocks in
//! the target calendar.
//!
//! The mapping from `CalDAV` data and configuration to the planner's input is
//! pure and tested here and in [`crate::units`]; [`Scheduler`] adds the
//! reading of calendars, the writing of `plan.json` and the writing of the
//! blocks (see [`crate::blocks`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::civil::time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_caldav::{Agent, Client, Event, EventStatus, Task, agent};
use recupero_config::api::{BlockView, BusyView, KeptBlocks, KeptReason, PlanView, TaskView};
use recupero_config::{
    Account, BusyMode, Calendar, Conflict, ConflictReason, DayHours, Instance, NextBlock,
    PlanStatus, Planning, WriteStatus, write_atomic,
};
use recupero_planner::{self as planner, Outcome, Plan};
use serde_json::json;

use crate::blocks::{self, Content, LEDGER_FILE_NAME, Ledger};
use crate::calendars::Calendars;
use crate::health::Heartbeat;
use crate::redact::{log, object_label};
use crate::travel;
use crate::units::{Unit, UnitKey, is_done, leg_name, matches, minutes, units};
use crate::worker::now;

/// File name of the plan inside the data directory.
pub const PLAN_FILE_NAME: &str = "plan.json";
/// Version of the `plan.json` format.
pub const PLAN_SCHEMA_VERSION: u32 = 1;
/// How far back the target calendar is read at most, to see which past
/// blocks the user deleted: those no longer count as time spent.
pub const LOOKBACK: SignedDuration = SignedDuration::from_hours(7 * 24);

pub struct Scheduler {
    calendars: Calendars,
    agent: Agent,
    secrets_dir: PathBuf,
    plan_path: PathBuf,
    ledger_path: PathBuf,
    /// The ledger of the current target calendar, once loaded.
    ledger: Option<Ledger>,
    /// Why there is no ledger although there is a target calendar: nothing
    /// is written then.
    ledger_error: Option<String>,
    /// Hrefs of the blocks that could not be read at the last plan.
    unreadable: BTreeSet<String>,
    /// [`Calendars::fingerprint`] after the last read.
    fingerprint: Option<u64>,
    last_write_at: Option<String>,
    /// Whether the last plan could not be written completely, so that it is
    /// made again as soon as the target calendar can be read.
    unsent: bool,
    /// Shows that planning and writing go on, and tells them that the worker
    /// is to stop.
    heartbeat: Heartbeat,
    /// Whether the scheduler writes: blocks to the target calendar, the
    /// ledger and `plan.json`. A preview reads only.
    persist: bool,
    /// The last plan as the UI shows it, with titles. Kept in memory only.
    view: Option<PlanView>,
    /// Hrefs of blocks deleted through the API, until the ledger has
    /// taken that in.
    gone: BTreeSet<String>,
}

impl Scheduler {
    /// A scheduler that plans with an unsaved configuration: it reads the
    /// ledger in `data_dir` but writes nothing, neither to the target
    /// calendar nor to disk.
    pub fn preview(secrets_dir: &Path, data_dir: &Path) -> Self {
        Self {
            persist: false,
            ..Self::new(secrets_dir, data_dir)
        }
    }

    /// Why the busy times may be incomplete, as of the last read of the
    /// calendars.
    pub fn calendar_error(&self) -> Option<String> {
        self.calendars.error()
    }

    /// The last plan with titles, for the internal API.
    pub fn view(&self) -> Option<&PlanView> {
        self.view.as_ref()
    }

    pub fn new(secrets_dir: &Path, data_dir: &Path) -> Self {
        Self {
            persist: true,
            view: None,
            gone: BTreeSet::new(),
            calendars: Calendars::new(secrets_dir),
            agent: agent(),
            secrets_dir: secrets_dir.to_owned(),
            plan_path: data_dir.join(PLAN_FILE_NAME),
            ledger_path: data_dir.join(LEDGER_FILE_NAME),
            ledger: None,
            ledger_error: None,
            unreadable: BTreeSet::new(),
            fingerprint: None,
            last_write_at: None,
            unsent: false,
            heartbeat: Heartbeat::new(std::time::Duration::MAX),
        }
    }

    /// Planning and writing show in `heartbeat` that they go on, and stop if
    /// it says so.
    pub fn attend(&mut self, heartbeat: &Heartbeat) {
        self.heartbeat = heartbeat.clone();
    }

    /// The `CATEGORIES` of the events as last read, one list per event;
    /// Recupero's blocks are left out.
    pub fn event_categories(&self) -> Vec<&[String]> {
        self.calendars
            .events()
            .into_iter()
            .filter(|(_, e)| e.recupero_task.is_none())
            .map(|(_, e)| e.categories.as_slice())
            .collect()
    }

    /// Reads the calendars and tells whether something changed since the
    /// last read that Recupero did not do itself: an event, or one of its
    /// blocks changed, moved, deleted or cancelled by hand. Recupero's own
    /// writes come back with the `ETag`s it recorded, so they do not count.
    pub fn poll(&mut self, instance: &Instance, now: Timestamp, heartbeat: &Heartbeat) -> bool {
        let settings = settings(instance);
        let end = planner::horizon_end(&settings, now);
        let end = end.checked_add(settings.buffer).unwrap_or(end);
        let unusable = self.ledger_error.is_some();
        self.load_ledger(instance);
        let from = self
            .ledger
            .as_ref()
            .map_or(now, |l| l.read_from(now, LOOKBACK));
        self.calendars.run(instance, from, end, heartbeat);

        let fingerprint = self.calendars.fingerprint();
        let mut changed = self.fingerprint.replace(fingerprint) != Some(fingerprint);
        changed |= unusable != self.ledger_error.is_some();
        changed |= self.unreadable_blocks(instance.target()) != self.unreadable;
        if let (Some(target), Some(ledger)) = (instance.target(), &self.ledger)
            && let Some(events) = self.calendars.current_events(target.id.as_str())
        {
            changed |= std::mem::take(&mut self.unsent);
            let mut copy = ledger.clone();
            let units: BTreeSet<UnitKey> =
                ledger.blocks.iter().map(blocks::LedgerBlock::key).collect();
            let reach = self.reach(instance, target);
            changed |=
                blocks::reconcile_within(&mut copy, &events, &units, &BTreeSet::new(), now, &reach)
                    .any();
        }
        changed
    }

    /// Takes in blocks deleted through the API, so that the next run drops
    /// them from the ledger even if they lie before the read range.
    pub fn forget(&mut self, hrefs: BTreeSet<String>) {
        self.gone.extend(hrefs);
    }

    /// The ledger of the target calendar, once loaded.
    pub fn ledger(&self) -> Option<&Ledger> {
        self.ledger.as_ref()
    }

    /// How the last read of `target` is to be taken.
    fn reach(&self, instance: &Instance, target: &Calendar) -> blocks::Reach {
        blocks::Reach {
            tz: settings(instance).time_zone,
            hours: BTreeMap::new(),
            from: self.calendars.known_from(target.id.as_str()),
            gone: self.gone.clone(),
            unreadable: self.calendars.unreadable(target.id.as_str()),
        }
    }

    /// Plans `tasks` (with the id of their task source) around the blocks
    /// already in the target calendar, writes the changes there and
    /// `plan.json`, and reports the result. The blocks of to-dos that may be
    /// in one of the `unread` task sources stay as they are and count as busy
    /// time. Uses the calendars as last read by [`Scheduler::poll`].
    #[expect(
        clippy::too_many_lines,
        reason = "one pass from tasks to blocks, best read in order"
    )]
    pub fn plan(
        &mut self,
        instance: &Instance,
        tasks: &[(&str, &Task)],
        unread: &BTreeSet<&str>,
        now: Timestamp,
    ) -> (PlanStatus, Plan) {
        self.heartbeat.beat();
        let settings = settings(instance);
        let tz = settings.time_zone.clone();
        self.load_ledger(instance);
        let target = instance.target();
        let sources = sources(instance, tasks, unread);
        let UnitSets {
            mut open,
            purge,
            errands,
            hours,
        } = self.unit_sets(instance, &settings, tasks);

        // Busy time, and the trips to and from events, which depend on the
        // events alone.
        let (mut busy, mut trips, mut trip_content, busy_view) = {
            let events = self.calendars.events();
            let blocking = blocking(instance, &tz, &events);
            let (trips, content) = travel::event_trips(instance, &tz, &blocking);
            let busy_view = busy_view(&events, &blocking);
            let busy: Vec<planner::Busy> = blocking.into_iter().map(|(_, b)| b).collect();
            (busy, trips, content, busy_view)
        };
        // Every kind of trip wanted, before the user's decisions count.
        let travel_keys: BTreeSet<UnitKey> =
            trips.iter().map(|w| w.key.clone()).chain(errands).collect();
        open.extend(travel_keys.iter().cloned());
        if let Some(ledger) = &self.ledger {
            open.extend(ledger.held(&sources));
            open.extend(ledger.held_avoid(&sources));
        }

        let before = self.ledger.clone();
        let mut reach = target.map_or_default(|t| self.reach(instance, t));
        reach.hours = hours;
        let readable = self.reconcile(target, &open, &purge, &reach, now);
        let unreadable = self.unreadable_blocks(target);
        let unreadable_error = self.note_unreadable(target, &unreadable);

        let empty = Ledger::new("", "");
        let ledger = self.ledger.as_ref().unwrap_or(&empty);
        // Again: blocks may have been found again by their marker.
        let held = ledger.held(&sources);
        let runs: blocks::Runs<'_> = tasks
            .iter()
            .filter_map(|(_, t)| Some((t.uid.as_str(), t.run.as_deref()?)))
            .collect();
        let spent = ledger.spent(now, &runs);
        let units = units(instance, &tz, tasks, &spent, &ledger.extra(&runs));
        let keys: BTreeMap<String, UnitKey> = units
            .iter()
            .map(|u| (u.task.uid.clone(), u.key.clone()))
            .collect();
        let uids: BTreeMap<&UnitKey, &str> = units
            .iter()
            .map(|u| (&u.key, u.task.uid.as_str()))
            .collect();
        let uid = |key: &UnitKey| planner_uid(&uids, key);
        busy.extend(travel_busy_time(ledger, &mut trips, &travel_keys, now));
        // What blocks changed by hand may not overlap: not held blocks, which
        // are blocks like themselves.
        let taken = busy.clone();
        busy.extend(held_busy(ledger, &held, now));
        let kept = kept_blocks(ledger, &held, &unreadable, target, now);
        let (existing, indexes) = ledger.existing(now, uid);
        // A block that cannot be read stays where it is, like a fixed one.
        let (existing, indexes): (Vec<_>, Vec<_>) = existing
            .into_iter()
            .zip(indexes)
            .filter(|(_, i)| !held.contains(&ledger.blocks[*i].key()))
            .map(|(mut b, i)| {
                b.fixed |= unreadable.contains(&ledger.blocks[i].href);
                (b, i)
            })
            .unzip();
        let planned: Vec<planner::Task> = units.iter().map(|u| u.task.clone()).collect();
        let mut plan = planner::replan(
            &planned,
            &busy,
            &existing,
            &ledger.avoid(uid),
            &settings,
            now,
            minutes(instance.planning.freeze_minutes),
        );

        self.heartbeat.beat();
        add_errand_trips(&plan, &units, ledger, &mut trips, &mut trip_content, now);
        let mut content = content(&units);
        content.extend(trip_content);

        let mut conflicts = plan_conflicts(&plan, &keys, ledger, &taken, now);
        conflicts.extend(travel::overlaps(&plan, &keys, &trips));

        let mut writes = None;
        if let Some(target) = target {
            let mut ops = blocks::diff(ledger, &indexes, &plan, &keys, &content, &purge, now);
            ops.extend(blocks::diff_travel(
                ledger,
                &trips,
                &travel_keys,
                &held,
                &content,
                now,
            ));
            ops.retain(|op| {
                op.index()
                    .is_none_or(|i| !unreadable.contains(&ledger.blocks[i].href))
            });
            let applied = self.write_blocks(instance, target, readable, &ops, &content, now);
            writes = Some((target, applied));
        }

        if let Some(ledger) = &mut self.ledger {
            ledger.record_sources(&sources);
            ledger.record_runs(&runs, now);
        }
        if let Some(ledger) = &self.ledger
            && self.persist
            && self.ledger.as_ref() != before.as_ref()
        {
            save_ledger(ledger, &self.ledger_path);
        }

        let write_status = writes.map(|(target, applied)| {
            for task in &applied.conflicts {
                conflicts.push(Conflict {
                    uid: task.clone(),
                    reason: ConflictReason::WriteConflict,
                });
            }
            self.write_status(target, applied, instance.writing.dry_run, now)
        });
        conflicts.sort_by(|a, b| (a.reason, &a.uid).cmp(&(b.reason, &b.uid)));
        conflicts.dedup();

        self.save_plan(&plan_json(&plan, &keys, &trips, &settings));
        let view = plan_view(
            instance, &plan, &keys, &trips, &content, &settings, busy_view,
        );
        // From here on the plan speaks of to-dos.
        let task_of = |uid: &mut String| {
            if let Some(key) = keys.get(uid.as_str()) {
                uid.clone_from(&key.task);
            }
        };
        plan.blocks.iter_mut().for_each(|b| task_of(&mut b.uid));
        plan.tasks.iter_mut().for_each(|t| task_of(&mut t.uid));
        let mut status = plan_status(&plan);
        let errors: Vec<String> = self
            .calendars
            .error()
            .into_iter()
            .chain(unreadable_error)
            .collect();
        status.error = (!errors.is_empty()).then(|| errors.join("; "));
        status.calendars = self.calendars.status();
        status.conflicts = conflicts;
        status.writes = write_status;
        self.view = Some(PlanView {
            conflicts: status.conflicts.clone(),
            writes: status.writes.clone(),
            errors: status.error.iter().cloned().collect(),
            kept,
            ..view
        });
        (status, plan)
    }

    /// The ledger's blocks that are in the target calendar but could not be
    /// read, by href.
    fn unreadable_blocks(&self, target: Option<&Calendar>) -> BTreeSet<String> {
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
    fn note_unreadable(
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
    fn unit_sets(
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
    fn write_blocks(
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
    fn save_plan(&self, plan: &serde_json::Value) {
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
    fn reconcile(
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
    fn write_status(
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
    fn load_ledger(&mut self, instance: &Instance) {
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

fn save_ledger(ledger: &Ledger, path: &Path) {
    if let Err(error) = ledger.save(path) {
        log!("warning: cannot write {}: {error}", path.display());
    }
}

/// See [`Scheduler::unit_sets`].
struct UnitSets {
    open: BTreeSet<UnitKey>,
    purge: BTreeSet<UnitKey>,
    errands: BTreeSet<UnitKey>,
    hours: BTreeMap<UnitKey, blocks::Week>,
}

/// When the working hours of `context` begin and end on each weekday.
fn week(context: &planner::Context) -> blocks::Week {
    std::array::from_fn(|i| {
        let windows = &context.week[i].windows;
        let start = windows.iter().map(|w| w.start).min()?;
        Some((start, windows.iter().map(|w| w.end).max()?))
    })
}

/// A client for the account of `calendar`.
fn client<'a>(
    agent: &'a Agent,
    secrets_dir: &Path,
    instance: &Instance,
    calendar: &Calendar,
) -> Result<Client<'a>, String> {
    let Some(Account::Caldav {
        url,
        username,
        password,
        ..
    }) = instance
        .accounts
        .iter()
        .find(|a| a.id() == &calendar.account)
    else {
        return Err(format!("no account \"{}\"", calendar.account));
    };
    let password = password
        .resolve(secrets_dir)
        .map_err(|e| format!("cannot read secret file \"{}\": {e}", password.secret_file))?;
    Client::new(agent, url, username, &password).map_err(|e| e.to_string())
}

/// The tasks the plan cannot serve: late or without time, and those with a
/// block moved by hand onto a busy time.
fn plan_conflicts(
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
fn content(units: &[Unit]) -> BTreeMap<UnitKey, Content> {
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
fn planner_uid(uids: &BTreeMap<&UnitKey, &str>, key: &UnitKey) -> String {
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
fn add_errand_trips(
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
fn sources<'a>(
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
fn kept_blocks(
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
fn held_busy<'a>(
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
fn travel_busy_time(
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
fn travel_busy(start: Timestamp, end: Timestamp, budget_of: &[usize]) -> planner::Busy {
    planner::Busy {
        start,
        end,
        budget_of: budget_of.to_vec(),
        travel: true,
    }
}

/// Whether `now` lies in the working hours of any context.
pub fn in_working_hours(settings: &planner::Settings, now: Timestamp) -> bool {
    let local = settings.time_zone.to_datetime(now);
    let day = usize::try_from(local.date().weekday().to_monday_zero_offset()).unwrap_or(0);
    settings.contexts.iter().any(|c| {
        c.week[day]
            .windows
            .iter()
            .any(|w| w.start <= local.time() && local.time() < w.end)
    })
}

/// The planner's settings from the configuration.
pub fn settings(instance: &Instance) -> planner::Settings {
    let planning = &instance.planning;
    planner::Settings {
        // Validation guarantees a known time zone.
        time_zone: TimeZone::get(&instance.timezone).unwrap_or(TimeZone::UTC),
        horizon_days: planning.horizon_days,
        min_block: minutes(planning.min_block_minutes),
        buffer: minutes(planning.buffer_minutes),
        contexts: contexts(planning),
    }
}

/// Without configured contexts, one: Monday to Friday, 09:00 to 17:00.
fn contexts(planning: &Planning) -> Vec<planner::Context> {
    if planning.contexts.is_empty() {
        let day = planner::Day {
            windows: vec![planner::Window {
                start: time(9, 0, 0, 0),
                end: time(17, 0, 0, 0),
            }],
            budget: None,
        };
        let mut week: [planner::Day; 7] = Default::default();
        for d in &mut week[..5] {
            *d = day.clone();
        }
        return vec![planner::Context {
            id: "default".to_owned(),
            week,
        }];
    }
    planning
        .contexts
        .iter()
        .map(|c| planner::Context {
            id: c.id.as_str().to_owned(),
            week: std::array::from_fn(|i| c.hours.day(i).map_or_default(day)),
        })
        .collect()
}

fn day(hours: &DayHours) -> planner::Day {
    planner::Day {
        windows: hours
            .windows
            .iter()
            .map(|w| planner::Window {
                start: w.start.to_civil(),
                end: w.end.to_civil(),
            })
            .collect(),
        budget: hours.max_minutes.map(minutes),
    }
}

/// The events that block time, with the contexts whose budget they count
/// toward.
#[cfg(test)]
pub fn busy(instance: &Instance, tz: &TimeZone, events: &[(&str, &Event)]) -> Vec<planner::Busy> {
    blocking(instance, tz, events)
        .into_iter()
        .map(|(_, busy)| busy)
        .collect()
}

/// The busy times of `events`, each with the event it is.
pub fn blocking<'e>(
    instance: &Instance,
    tz: &TimeZone,
    events: &[(&str, &'e Event)],
) -> Vec<(&'e Event, planner::Busy)> {
    let planning = &instance.planning;
    events
        .iter()
        .filter_map(|&(calendar, event)| {
            let config = instance
                .calendars
                .iter()
                .find(|c| c.id.as_str() == calendar);
            let blocks = match config.map_or(BusyMode::Auto, |c| c.busy) {
                BusyMode::Never => false,
                BusyMode::Always => true,
                BusyMode::Auto => !event.transparent,
            };
            // Cancelled events never block, nor do the blocks in this
            // instance's target collection, under whatever calendar id:
            // its ledger keeps them. Blocks another instance wrote into its
            // own target count like any event.
            let own_block = event.recupero_task.is_some()
                && config.is_some_and(|c| instance.is_target_collection(c));
            if !blocks || event.status == EventStatus::Cancelled || own_block {
                return None;
            }
            let (start, end) = event.span(tz)?;
            let budget_of = planning
                .contexts
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    c.calendars.iter().any(|id| id.as_str() == calendar)
                        || matches(&event.categories, &c.event_categories)
                })
                .map(|(i, _)| i)
                .collect();
            Some((
                event,
                planner::Busy {
                    start,
                    end,
                    budget_of,
                    travel: false,
                },
            ))
        })
        .collect()
}

fn rfc3339(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Scheduled => "scheduled",
        Outcome::Late => "late",
        Outcome::NoTime => "no_time",
        Outcome::Deferred => "deferred",
    }
}

/// The content of `plan.json`.
pub fn plan_json(
    plan: &Plan,
    keys: &BTreeMap<String, UnitKey>,
    trips: &[blocks::Wanted],
    settings: &planner::Settings,
) -> serde_json::Value {
    let context = |i: usize| settings.contexts.get(i).map_or("", |c| c.id.as_str());
    let task = |uid: &str| {
        keys.get(uid)
            .map_or_else(|| uid.to_owned(), |k| k.task.clone())
    };
    let item = |uid: &str| keys.get(uid).and_then(|k| k.item.as_deref());
    json!({
        "schema_version": PLAN_SCHEMA_VERSION,
        "planned_at": rfc3339(plan.start),
        "horizon_end": rfc3339(plan.end),
        "blocks": plan.blocks.iter().map(|b| json!({
            "uid": task(&b.uid),
            "item": item(&b.uid),
            "context": context(b.context),
            "start": rfc3339(b.start),
            "end": rfc3339(b.end),
        })).collect::<Vec<_>>(),
        "tasks": plan.tasks.iter().map(|t| json!({
            "uid": task(&t.uid),
            "item": item(&t.uid),
            "outcome": outcome_name(t.outcome),
            "conflict": t.outcome.is_conflict(),
            "overdue": t.overdue,
            "planned_minutes": t.planned.as_secs() / 60,
            "finish": t.finish.map(rfc3339),
        })).collect::<Vec<_>>(),
        "travel": trips.iter().map(|w| json!({
            "uid": w.key.task,
            "item": w.key.item,
            "leg": w.key.travel.map(leg_name),
            "start": rfc3339(w.start),
            "end": rfc3339(w.end),
        })).collect::<Vec<_>>(),
    })
}

/// The events that block time, with their calendar and title, for the UI.
fn busy_view(events: &[(&str, &Event)], blocking: &[(&Event, planner::Busy)]) -> Vec<BusyView> {
    blocking
        .iter()
        .map(|(event, busy)| BusyView {
            calendar: events
                .iter()
                .find(|(_, e)| std::ptr::eq(*e, *event))
                .map_or_else(String::new, |(c, _)| (*c).to_owned()),
            title: event.summary.clone(),
            start: rfc3339(busy.start),
            end: rfc3339(busy.end),
        })
        .collect()
}

/// The plan as the UI shows it, with the titles of the blocks. Conflicts,
/// writes and errors are added by the caller.
fn plan_view(
    instance: &Instance,
    plan: &Plan,
    keys: &BTreeMap<String, UnitKey>,
    trips: &[blocks::Wanted],
    content: &BTreeMap<UnitKey, Content>,
    settings: &planner::Settings,
    busy: Vec<BusyView>,
) -> PlanView {
    let context_id = |i: usize| {
        settings
            .contexts
            .get(i)
            .map_or_else(String::new, |c| c.id.as_str().to_owned())
    };
    let key = |uid: &str| keys.get(uid).cloned().unwrap_or_else(|| UnitKey::task(uid));
    let title = |key: &UnitKey| {
        content
            .get(key)
            .map_or_else(String::new, |c| c.title.clone())
    };
    let mut blocks: Vec<BlockView> = plan
        .blocks
        .iter()
        .map(|b| {
            let k = key(&b.uid);
            BlockView {
                title: title(&k),
                task: k.task,
                item: k.item,
                travel: None,
                context: context_id(b.context),
                start: rfc3339(b.start),
                end: rfc3339(b.end),
            }
        })
        .chain(trips.iter().map(|w| BlockView {
            title: title(&w.key),
            task: w.key.task.clone(),
            item: w.key.item.clone(),
            travel: w.key.travel.map(|l| leg_name(l).to_owned()),
            context: String::new(),
            start: rfc3339(w.start),
            end: rfc3339(w.end),
        }))
        .collect();
    blocks.sort_by(|a, b| a.start.cmp(&b.start));
    PlanView {
        kept: Vec::new(),
        planned_at: now(),
        horizon_end: rfc3339(plan.end),
        timezone: instance.timezone.clone(),
        blocks,
        busy,
        tasks: plan
            .tasks
            .iter()
            .map(|t| {
                let k = key(&t.uid);
                TaskView {
                    title: title(&k),
                    task: k.task,
                    item: k.item,
                    outcome: outcome_name(t.outcome).to_owned(),
                    overdue: t.overdue,
                    planned_minutes: u64::try_from(t.planned.as_secs() / 60).unwrap_or(0),
                    finish: t.finish.map(rfc3339),
                }
            })
            .collect(),
        ..PlanView::default()
    }
}

/// The summary for `status.json`, without the calendar details. The
/// counters count to-dos, each once: the entries of a to-do planned in
/// several units (its checklist items) all carry its `UID` here.
pub fn plan_status(plan: &Plan) -> PlanStatus {
    let mut to_dos: BTreeMap<&str, Vec<&planner::TaskPlan>> = BTreeMap::new();
    for t in &plan.tasks {
        to_dos.entry(&t.uid).or_default().push(t);
    }
    let count = |f: &dyn Fn(&[&planner::TaskPlan]) -> bool| {
        u32::try_from(to_dos.values().filter(|units| f(units)).count()).unwrap_or(u32::MAX)
    };
    let planned = |t: &&planner::TaskPlan| matches!(t.outcome, Outcome::Scheduled | Outcome::Late);
    PlanStatus {
        planned_at: now(),
        horizon_end: rfc3339(plan.end),
        scheduled_task_count: count(&|units| units.iter().all(planned)),
        conflict_count: count(&|units| units.iter().any(|t| t.outcome.is_conflict())),
        deferred_task_count: count(&|units| units.iter().any(|t| t.outcome == Outcome::Deferred)),
        overdue_task_count: count(&|units| units.iter().any(|t| t.overdue)),
        next_block: plan.blocks.first().map(|b| NextBlock {
            uid: b.uid.clone(),
            start: rfc3339(b.start),
            end: rfc3339(b.end),
        }),
        error: None,
        calendars: Vec::new(),
        conflicts: Vec::new(),
        writes: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::SignedDuration;
    use jiff::civil::{Date, date};
    use recupero_caldav::{Controls, DateValue, Estimate, EstimateSource, TaskStatus};
    use recupero_config::parse;
    use recupero_planner::Split;

    use crate::caldav_stub::Stub;
    use crate::sync::Syncer;
    use crate::units::remaining;
    use recupero_caldav::test_server::{Reply, Seen};

    /// The open tasks as the planner sees them.
    fn planner_tasks(
        instance: &Instance,
        tz: &TimeZone,
        tasks: &[(&str, &Task)],
        spent: &BTreeMap<UnitKey, SignedDuration>,
    ) -> Vec<planner::Task> {
        units(instance, tz, tasks, spent, &BTreeMap::new())
            .into_iter()
            .map(|u| u.task)
            .collect()
    }

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").unwrap()
    }

    fn local(d: Date, h: i8, m: i8) -> Timestamp {
        berlin()
            .to_timestamp(d.to_datetime(time(h, m, 0, 0)))
            .unwrap()
    }

    const CONFIG: &str = r#"{
        "schema_version": 1, "timezone": "Europe/Berlin",
        "accounts": [{"id": "home", "type": "caldav", "url": "https://dav.example.test/",
                      "username": "alex", "password": {"secret_file": "pw"}}],
        "task_sources": [{"id": "todos", "account": "home"}, {"id": "home-list", "account": "home"}],
        "calendars": [
            {"id": "main", "account": "home", "collection": "/c/main/", "role": "target"},
            {"id": "work", "account": "home", "collection": "/c/work/", "role": "busy"},
            {"id": "birthdays", "account": "home", "collection": "/c/b/", "role": "busy", "busy": "never"},
            {"id": "holidays", "account": "home", "collection": "/c/h/", "role": "busy", "busy": "always"}
        ],
        "planning": {
            "default_duration_minutes": 25,
            "split": {"enabled": true, "min_part_minutes": 30},
            "contexts": [
                {"id": "private", "hours": {"sat": {"windows": [{"start": "10:00", "end": "16:00"}]}},
                 "task_sources": ["home-list"], "task_categories": ["Private"]},
                {"id": "work", "default": true,
                 "hours": {"mon": {"windows": [{"start": "08:00", "end": "18:00"}], "max_minutes": 510}},
                 "calendars": ["work"], "event_categories": ["Work"]}
            ],
            "categories": [
                {"name": "Call", "duration_minutes": 15, "split": false},
                {"name": "Focus", "duration_minutes": 120, "priority": 3}
            ]
        }
    }"#;

    fn task(uid: &str) -> Task {
        Task {
            uid: uid.into(),
            href: format!("/t/{uid}.ics"),
            etag: None,
            summary: None,
            due: None,
            start: None,
            priority: None,
            status: TaskStatus::NeedsAction,
            completed: None,
            description: None,
            location: None,
            geo: None,
            parent: None,
            percent_complete: None,
            estimate: None,
            categories: Vec::new(),
            color: None,
            run: None,
            list_color: None,
            controls: Controls::default(),
        }
    }

    fn event(start: DateValue, end: DateValue) -> Event {
        Event {
            uid: "e".into(),
            href: "/c/e.ics".into(),
            start,
            end: Some(end),
            duration: None,
            transparent: false,
            status: EventStatus::Confirmed,
            categories: Vec::new(),
            color: None,
            recupero_task: None,
            recupero_hash: None,
            recupero_item: None,
            recupero_travel: None,
            summary: None,
            description: None,
            location: None,
            geo: None,
            recurring: false,
            etag: None,
        }
    }

    #[test]
    fn defaults_and_category_rules() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let tz = berlin();
        let plain = task("plain");
        let mut call = task("call");
        call.categories = vec!["call".into()];
        let mut focus = task("focus");
        focus.categories = vec!["Other".into(), "FOCUS".into()];
        focus.priority = Some(1);
        let mut estimated = task("estimated");
        estimated.categories = vec!["Call".into()];
        estimated.estimate = Some(Estimate {
            duration: SignedDuration::from_mins(50),
            source: EstimateSource::EstimatedDuration,
        });
        let mut half = task("half");
        half.estimate = Some(Estimate {
            duration: SignedDuration::from_mins(45),
            source: EstimateSource::EstimatedDuration,
        });
        half.percent_complete = Some(50);
        let mut done = task("done");
        done.status = TaskStatus::Completed;

        let tasks = [plain, call, focus, estimated, half, done];
        let refs: Vec<(&str, &Task)> = tasks.iter().map(|t| ("todos", t)).collect();
        let got = planner_tasks(&instance, &tz, &refs, &BTreeMap::new());
        let summary: Vec<(&str, i64, Option<u8>, bool)> = got
            .iter()
            .map(|t| {
                (
                    t.uid.as_str(),
                    t.duration.as_secs() / 60,
                    t.priority,
                    t.split != Split::No,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("plain", 25, None, true),
                ("call", 15, None, false),
                // The task's own priority wins over the rule's.
                ("focus", 120, Some(1), true),
                // The task's own estimate wins over the rule's duration.
                ("estimated", 50, None, false),
                // 50 % of 45 min done: 22.5 min left, rounded up.
                ("half", 23, None, true),
            ]
        );
    }

    /// Monday: three tasks had their blocks in the afternoon. At 23:00
    /// the user enters an event over that time, as they were busy then;
    /// that alone changes nothing, the blocks count as done. Deleting the
    /// blocks gives the tasks new slots.
    #[test]
    fn deleted_past_blocks_give_their_tasks_new_slots() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let tz = berlin();
        let monday = date(2027, 1, 4);
        let now = local(monday, 23, 0);
        let names = ["a", "b", "c"];
        let tasks: Vec<Task> = names
            .iter()
            .map(|n| {
                let mut t = task(n);
                t.estimate = Some(Estimate {
                    duration: SignedDuration::from_hours(1),
                    source: EstimateSource::EstimatedDuration,
                });
                t
            })
            .collect();
        let refs: Vec<(&str, &Task)> = tasks.iter().map(|t| ("todos", t)).collect();
        let mut ledger = Ledger::new("home", "/c/main/");
        for (n, name) in (0_i8..).zip(names) {
            let uid = blocks::block_uid(name, u64::from(n.unsigned_abs()));
            ledger.blocks.push(blocks::LedgerBlock {
                href: format!("/c/main/{uid}.ics"),
                uid,
                etag: Some("\"1\"".into()),
                task: name.into(),
                item: None,
                start: local(monday, 14 + n, 0),
                end: local(monday, 15 + n, 0),
                fixed: false,
                sequence: 0,
                hash: String::new(),
                written: None,
                travel: None,
                source: None,
                run: None,
            });
        }
        let mut meeting = event(
            DateValue::Instant(local(monday, 14, 0)),
            DateValue::Instant(local(monday, 17, 0)),
        );
        meeting.href = "/c/main/meeting.ics".into();
        let settings = settings(&instance);
        let planned = |ledger: &Ledger| {
            let tasks = planner_tasks(
                &instance,
                &tz,
                &refs,
                &ledger.spent(now, &blocks::Runs::new()),
            );
            let plan = planner::plan(&tasks, &[], &settings, now);
            names.map(|name| {
                plan.blocks
                    .iter()
                    .filter(|b| b.uid == name)
                    .map(|b| {
                        assert!(b.start >= now);
                        b.end.duration_since(b.start)
                    })
                    .sum::<SignedDuration>()
            })
        };
        let open: BTreeSet<UnitKey> = names.iter().map(|n| UnitKey::task(n)).collect();
        let reach = blocks::Reach {
            from: Some(local(monday, 7, 0)),
            gone: BTreeSet::new(),
            ..blocks::Reach::default()
        };

        // The event entered afterwards: the blocks still count as done.
        let blocks_and_meeting: Vec<Event> = ledger
            .blocks
            .iter()
            .map(|b| {
                let mut e = event(DateValue::Instant(b.start), DateValue::Instant(b.end));
                e.href.clone_from(&b.href);
                e.uid.clone_from(&b.uid);
                e.recupero_task = Some(b.task.clone());
                e
            })
            .chain([meeting.clone()])
            .collect();
        let read: Vec<&Event> = blocks_and_meeting.iter().collect();
        let found =
            blocks::reconcile_within(&mut ledger, &read, &open, &BTreeSet::new(), now, &reach);
        assert_eq!(found.deleted, 0);
        assert_eq!(planned(&ledger), [SignedDuration::ZERO; 3]);

        // The user deletes the three blocks.
        let found = blocks::reconcile_within(
            &mut ledger,
            &[&meeting],
            &open,
            &BTreeSet::new(),
            now,
            &reach,
        );
        assert_eq!(found.deleted, 3);
        assert_eq!(planned(&ledger), [SignedDuration::from_hours(1); 3]);
    }

    #[test]
    fn time_spent_in_past_blocks_counts_unless_the_percentage_says_more() {
        let hour = SignedDuration::from_hours(1);
        let none = SignedDuration::ZERO;
        assert_eq!(remaining(4 * hour, None, none), 4 * hour);
        assert_eq!(remaining(4 * hour, None, hour), 3 * hour);
        assert_eq!(remaining(4 * hour, Some(50), hour), 2 * hour);
        assert_eq!(remaining(4 * hour, Some(25), 3 * hour), hour);
        assert_eq!(remaining(hour, None, 2 * hour), none);
    }

    #[test]
    fn contexts_by_category_then_source_then_default() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let mut by_category = task("by-category");
        by_category.categories = vec!["private".into()];
        let by_source = task("by-source");
        let other = task("other");
        let tasks = [
            ("todos", &by_category),
            ("home-list", &by_source),
            ("todos", &other),
        ];
        let got = planner_tasks(&instance, &berlin(), &tasks, &BTreeMap::new());
        let contexts: Vec<usize> = got.iter().map(|t| t.context).collect();
        // 0 = private, 1 = work (the default).
        assert_eq!(contexts, [0, 0, 1]);
    }

    #[test]
    fn all_day_and_floating_dates() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let tz = berlin();
        let mut t = task("t");
        t.due = Some(DateValue::Date(date(2027, 3, 27)));
        t.start = Some(DateValue::Date(date(2027, 3, 26)));
        let mut f = task("f");
        f.due = Some(DateValue::Floating(date(2027, 3, 29).at(18, 0, 0, 0)));
        let got = planner_tasks(
            &instance,
            &tz,
            &[("todos", &t), ("todos", &f)],
            &BTreeMap::new(),
        );
        // Due on an all-day date: the end of that day (here the start of
        // the day the clocks change).
        assert_eq!(got[0].due, Some(local(date(2027, 3, 28), 0, 0)));
        assert_eq!(got[0].earliest_start, Some(local(date(2027, 3, 26), 0, 0)));
        // Floating: local time in the configured zone (CEST by then).
        assert_eq!(got[1].due.unwrap().to_string(), "2027-03-29T16:00:00Z");
    }

    #[test]
    fn which_events_block_and_count() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let tz = berlin();
        let day = date(2027, 3, 29);
        let timed = event(
            DateValue::Instant(local(day, 9, 0)),
            DateValue::Instant(local(day, 10, 0)),
        );
        let mut transparent = timed.clone();
        transparent.transparent = true;
        let mut cancelled = timed.clone();
        cancelled.status = EventStatus::Cancelled;
        let mut own = timed.clone();
        own.recupero_task = Some("task-1".into());
        let mut tagged = timed.clone();
        tagged.categories = vec!["work".into()];
        let all_day = event(DateValue::Date(day), DateValue::Date(date(2027, 3, 30)));
        let mut transparent_day = all_day.clone();
        transparent_day.transparent = true;

        let events = [
            ("main", &timed),               // blocks
            ("main", &transparent),         // auto + transparent: free
            ("main", &cancelled),           // cancelled: free
            ("main", &own),                 // own block: free
            ("main", &tagged),              // blocks, counts for work by category
            ("work", &timed),               // blocks, counts for work by calendar
            ("birthdays", &timed),          // never
            ("holidays", &transparent_day), // always, even if transparent
            ("unknown", &all_day),          // not configured: auto
        ];
        let got = busy(&instance, &tz, &events);
        let summary: Vec<(i64, Vec<usize>)> = got
            .iter()
            .map(|b| (b.end.duration_since(b.start).as_mins(), b.budget_of.clone()))
            .collect();
        assert_eq!(
            summary,
            [
                (60, vec![]),
                (60, vec![1]),
                (60, vec![1]),
                (24 * 60, vec![]),
                (24 * 60, vec![]),
            ]
        );
    }

    #[test]
    fn another_instances_blocks_block_time_outside_the_target() {
        // Arrange
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let tz = berlin();
        let day = date(2027, 3, 29);
        let mut block = event(
            DateValue::Instant(local(day, 9, 0)),
            DateValue::Instant(local(day, 10, 0)),
        );
        block.recupero_task = Some("task-1".into());
        let events = [
            ("main", &block),      // target: this instance's own block
            ("work", &block),      // busy: another instance's block
            ("holidays", &block),  // busy, always
            ("birthdays", &block), // busy, never
        ];

        // Act
        let got = busy(&instance, &tz, &events);

        // Assert
        let summary: Vec<(i64, Vec<usize>)> = got
            .iter()
            .map(|b| (b.end.duration_since(b.start).as_mins(), b.budget_of.clone()))
            .collect();
        assert_eq!(summary, [(60, vec![1]), (60, vec![])]);
    }

    /// The target collection listed a second time, as busy, under another
    /// id and account: its blocks are still this instance's own. Counting
    /// them made each plan defer every task and delete its blocks, and the
    /// next plan write them again.
    #[test]
    fn own_blocks_never_block_under_another_id_for_the_target_collection() {
        // Arrange
        let instance = parse(
            br#"{
            "schema_version": 1, "timezone": "Europe/Berlin",
            "accounts": [
                {"id": "home", "type": "caldav", "url": "https://dav.example.test/dav.php/",
                 "username": "alex", "password": {"secret_file": "pw"}},
                {"id": "again", "type": "caldav", "url": "https://DAV.example.test",
                 "username": "alex", "password": {"secret_file": "pw"}}
            ],
            "calendars": [
                {"id": "main", "account": "home", "collection": "/c/main/", "role": "target"},
                {"id": "main-busy", "account": "again", "collection": "/c/main", "role": "busy", "busy": "always"},
                {"id": "other", "account": "home", "collection": "/c/other/", "role": "busy"}
            ]
        }"#,
        )
        .unwrap();
        let day = date(2027, 3, 29);
        let mut block = event(
            DateValue::Instant(local(day, 9, 0)),
            DateValue::Instant(local(day, 10, 0)),
        );
        block.recupero_task = Some("task-1".into());
        let events = [("main", &block), ("main-busy", &block), ("other", &block)];

        // Act
        let got = busy(&instance, &berlin(), &events);

        // Assert
        assert_eq!(got.len(), 1, "only the block in \"other\" blocks: {got:?}");
    }

    #[test]
    fn implicit_context_without_configuration() {
        let instance = parse(br#"{"schema_version": 1, "timezone": "UTC"}"#).unwrap();
        let s = settings(&instance);
        assert_eq!(s.contexts.len(), 1);
        assert_eq!(s.contexts[0].week[0].windows.len(), 1);
        assert_eq!(s.contexts[0].week[5].windows, []);
        assert_eq!(s.horizon_days, 14);
    }

    #[test]
    fn plan_output() {
        let instance = parse(CONFIG.as_bytes()).unwrap();
        let s = settings(&instance);
        let mut late = task("late");
        late.due = Some(DateValue::Instant(local(date(2027, 3, 29), 8, 30)));
        late.estimate = Some(Estimate {
            duration: SignedDuration::from_mins(60),
            source: EstimateSource::EstimatedDuration,
        });
        let tasks = planner_tasks(
            &instance,
            &s.time_zone,
            &[("todos", &late)],
            &BTreeMap::new(),
        );
        let plan = planner::plan(&tasks, &[], &s, local(date(2027, 3, 29), 7, 0));
        let status = plan_status(&plan);
        assert_eq!((status.scheduled_task_count, status.conflict_count), (1, 1));
        let next = status.next_block.unwrap();
        assert_eq!(next.uid, "late");
        assert_eq!(next.start, "2027-03-29T06:00:00Z");

        let json = plan_json(&plan, &BTreeMap::new(), &[], &s);
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["blocks"][0]["context"], "work");
        assert_eq!(json["tasks"][0]["outcome"], "late");
        assert_eq!(json["tasks"][0]["conflict"], true);
        assert_eq!(json["tasks"][0]["planned_minutes"], 60);
    }

    /// Two task sources, `first` and `second`, and a target calendar on a
    /// server in memory, with what a worker keeps between its runs.
    struct World {
        stub: Stub,
        dir: tempfile::TempDir,
        instance: Instance,
        syncer: Syncer,
        scheduler: Scheduler,
    }

    impl World {
        /// Each source has two to-dos of an hour, ranked `first-1`,
        /// `second-1`, `first-2`, `second-2`.
        fn new() -> Self {
            let stub = Stub::start(&[
                ("/first/", "VTODO"),
                ("/second/", "VTODO"),
                ("/cal/", "VEVENT"),
            ]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("pw"), "x\n").unwrap();
            let instance = parse(
                json!({
                    "schema_version": 1, "timezone": "UTC",
                    "accounts": [{"id": "home", "type": "caldav", "url": stub.url(),
                                  "username": "alex", "password": {"secret_file": "pw"}}],
                    "task_sources": [
                        {"id": "first", "account": "home", "collection": "/first/"},
                        {"id": "second", "account": "home", "collection": "/second/"}
                    ],
                    "calendars": [{"id": "main", "account": "home",
                                   "collection": "/cal/", "role": "target"}]
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap();
            let world = Self {
                syncer: Syncer::new(dir.path()),
                scheduler: Scheduler::new(dir.path(), dir.path()),
                stub,
                dir,
                instance,
            };
            world.add_task("/first/", "first-1", 1);
            world.add_task("/second/", "second-1", 2);
            world.add_task("/first/", "first-2", 3);
            world.add_task("/second/", "second-2", 4);
            world
        }

        fn add_task(&self, path: &str, uid: &str, priority: u8) {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
                 UID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:{uid}\r\n\
                 PRIORITY:{priority}\r\nESTIMATED-DURATION:PT1H\r\n\
                 END:VTODO\r\nEND:VCALENDAR\r\n"
            );
            self.stub.put(path, &format!("{uid}.ics"), &ics);
        }

        /// The worker starts again: it knows what is on disk only.
        fn kept(&self) -> Vec<KeptBlocks> {
            self.scheduler.view().unwrap().kept.clone()
        }

        fn restart(&mut self) {
            self.syncer = Syncer::new(self.dir.path());
            self.scheduler = Scheduler::new(self.dir.path(), self.dir.path());
        }

        fn run(&mut self, now: Timestamp) -> (recupero_config::SyncStatus, PlanStatus) {
            let (sync, plan) = self.try_run(now);
            assert_eq!(plan.writes.as_ref().unwrap().error, None);
            (sync, plan)
        }

        /// [`World::run`], where writing may fail.
        fn try_run(&mut self, now: Timestamp) -> (recupero_config::SyncStatus, PlanStatus) {
            let heartbeat = Heartbeat::new(std::time::Duration::from_secs(60));
            let sync = self.syncer.run(&self.instance, &heartbeat);
            self.scheduler.poll(&self.instance, now, &heartbeat);
            let (plan, _) = self.scheduler.plan(
                &self.instance,
                &self.syncer.tasks(),
                &self.syncer.unread(),
                now,
            );
            (sync, plan)
        }

        /// The ledger's blocks of the to-dos whose `UID` starts with
        /// `prefix`, as saved.
        fn blocks(&self, prefix: &str) -> Vec<blocks::LedgerBlock> {
            Ledger::load(
                &self.dir.path().join(LEDGER_FILE_NAME),
                "home",
                "/cal/",
                false,
            )
            .unwrap()
            .blocks
            .into_iter()
            .filter(|b| b.task.starts_with(prefix))
            .collect()
        }
    }

    fn monday(h: i8, m: i8) -> Timestamp {
        TimeZone::UTC
            .to_timestamp(date(2027, 1, 4).at(h, m, 0, 0))
            .unwrap()
    }

    #[test]
    fn the_counters_count_a_to_do_with_a_checklist_once() {
        // Arrange: next to the four to-dos of `World::new`, one whose items
        // are all overdue, one whose items are longer than any day, and one
        // of whose items only some fit into the horizon.
        let mut world = World::new();
        for (uid, extra, items) in [
            ("overdue", "DUE:20270101T120000Z\r\nDURATION:PT2H", 2),
            ("no-time", "DUE:20270108T120000Z\r\nDURATION:PT80H", 4),
            ("deferred", "PRIORITY:9\r\nDURATION:PT160H", 40),
        ] {
            let list = "- [ ] Item\\n".repeat(items);
            let ics = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
                 UID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:20270101T000000Z\r\n\
                 SUMMARY:{uid}\r\nDESCRIPTION:{list}\r\n{extra}\r\n\
                 END:VTODO\r\nEND:VCALENDAR\r\n"
            );
            world.stub.put("/first/", &format!("{uid}.ics"), &ics);
        }

        // Act
        let (_, plan) = world.run(monday(7, 0));

        // Assert: some items of the last one are planned, which does not
        // make it a planned to-do.
        assert_ne!(world.blocks("deferred").len(), 0);
        assert_eq!(plan.scheduled_task_count, 5);
        assert_eq!(plan.overdue_task_count, 1);
        assert_eq!((plan.conflict_count, plan.conflicts.len()), (1, 1));
        assert_eq!(plan.deferred_task_count, 1);
    }

    #[test]
    fn blocks_of_a_source_not_read_yet_are_kept_and_planned_around() {
        // Arrange: blocks of both sources; that of first-1 has ended.
        let mut world = World::new();
        world.run(monday(7, 0));
        let before = world.blocks("first");
        assert_eq!(before.len(), 2, "{before:?}");
        assert!(before.iter().all(|b| b.source.as_deref() == Some("first")));
        let now = before[0].end;
        assert!(before[1].start > now);
        let on_server = world.stub.objects("/cal/");

        // Act: after a restart the first source cannot be read, and the
        // second one has a new, urgent to-do.
        world.stub.rename("/first/", "/moved/");
        world.add_task("/second/", "second-3", 1);
        world.restart();
        let (sync, _) = world.run(now);

        // Assert
        assert_eq!(world.blocks("first"), before);
        let after = world.stub.objects("/cal/");
        for b in &before {
            assert_eq!(after.get(&b.href), on_server.get(&b.href));
        }
        let others = world.blocks("second");
        assert!(others.iter().any(|b| b.task == "second-3"), "{others:?}");
        for b in &others {
            assert!(
                b.end <= before[1].start || b.start >= before[1].end,
                "{b:?} overlaps {:?}",
                before[1]
            );
        }
        let held = sync.sources.iter().find(|s| s.id == "first").unwrap();
        let error = held.error.as_deref().unwrap();
        assert!(error.contains("HTTP 404"), "{error}");
        assert!(error.contains("blocks of its to-dos are kept"), "{error}");
        assert!(sync.error.unwrap().starts_with("task source \"first\""));
        // Of the two blocks, the one that has not ended is named.
        assert_eq!(world.kept(), [kept(KeptReason::UnreadTaskList, "first", 1)]);
    }

    fn kept(reason: KeptReason, id: &str, count: u32) -> KeptBlocks {
        KeptBlocks {
            reason,
            id: Some(id.to_owned()),
            count,
        }
    }

    #[test]
    fn a_block_of_a_deleted_to_do_in_a_list_never_read_is_named() {
        let mut world = World::new();
        world.run(monday(7, 0));
        assert_eq!(world.kept(), []);

        world.stub.remove("/first/", "first-2.ics");
        world.stub.rename("/first/", "/moved/");
        world.restart();
        world.run(monday(7, 0));

        assert_eq!(world.kept(), [kept(KeptReason::UnreadTaskList, "first", 2)]);
    }

    /// A weekly to-do of an hour with the dates of one run. Completing it,
    /// some apps keep the object and its `UID` and move both dates on.
    fn add_weekly(world: &World, start: &str, due: &str) {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
             UID:weekly\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:weekly\r\n\
             DTSTART:{start}\r\nDUE:{due}\r\nRRULE:FREQ=WEEKLY\r\n\
             X-ESTIMATED-DURATION:PT1H\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        );
        world.stub.put("/first/", "weekly.ics", &ics);
    }

    #[test]
    fn the_next_run_of_a_repeating_to_do_is_planned_in_full() {
        // Arrange: the block of the first run has ended.
        let mut world = World::new();
        add_weekly(&world, "20270104T000000Z", "20270108T180000Z");
        world.run(monday(7, 0));
        let first = world.blocks("weekly");
        assert_eq!(first.len(), 1);
        world.run(first[0].end);

        // Act: the run is completed, so the to-do moves on a week.
        add_weekly(&world, "20270111T000000Z", "20270115T180000Z");
        let next_monday = monday(7, 0) + SignedDuration::from_hours(7 * 24);
        world.run(next_monday);

        // Assert
        let planned: SignedDuration = world
            .blocks("weekly")
            .iter()
            .filter(|b| b.start >= next_monday)
            .map(|b| b.end.duration_since(b.start))
            .sum();
        assert_eq!(planned, SignedDuration::from_hours(1));
    }

    #[test]
    fn a_to_do_the_server_fails_on_keeps_its_blocks() {
        // Arrange
        let mut world = World::new();
        world.run(monday(7, 0));
        let before = world.blocks("");
        let now = world.blocks("first")[0].start;
        let fails = |seen: &Seen| {
            let all = seen.path == "/first/" && seen.body.contains("calendar-data");
            let query = all && seen.body.contains("calendar-query");
            (query || seen.body.contains("/first/first-2.ics")).then(|| Reply::status(500))
        };

        // Act and assert: the to-do changed and cannot be read. While the
        // worker runs, it is known as it was; after a restart it is not
        // known at all.
        world.add_task("/first/", "first-2", 3);
        world.stub.fail(fails);
        for restart in [false, true] {
            if restart {
                world.restart();
            }
            let (sync, plan) = world.run(now);
            let writes = plan.writes.unwrap();
            assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));
            assert_eq!(world.blocks(""), before, "restart={restart}");
            assert!(sync.error.unwrap().contains("fails on 1 to-do(s)"));
            assert_eq!(!world.syncer.unread().is_empty(), restart);
        }
    }

    #[test]
    fn slow_writes_leave_the_worker_healthy() {
        // Arrange: four writes that take longer together than the worker
        // may go without a sign of life.
        let mut world = World::new();
        let limit = std::time::Duration::from_millis(400);
        let heartbeat = Heartbeat::new(limit);
        world.scheduler.attend(&heartbeat);
        let (tx, alive) = std::sync::mpsc::channel();
        let seen = heartbeat.clone();
        world.stub.fail(move |request| {
            if request.method == "PUT" {
                std::thread::sleep(limit / 2);
                tx.send(seen.is_alive()).unwrap();
            }
            None
        });

        // Act
        let started = std::time::Instant::now();
        world.run(monday(7, 0));

        // Assert
        assert!(started.elapsed() > limit);
        let alive: Vec<bool> = alive.try_iter().collect();
        assert!(alive.len() >= 4 && alive.iter().all(|a| *a), "{alive:?}");
    }

    #[test]
    fn writing_ends_when_the_server_cannot_be_reached_and_goes_on_later() {
        // Arrange: a fifth to-do; the connection breaks from the second
        // write on.
        let mut world = World::new();
        world.add_task("/first/", "first-3", 5);
        let attempts = std::sync::Arc::new(std::sync::Mutex::new(0));
        let count = std::sync::Arc::clone(&attempts);
        world.stub.fail(move |request| {
            if request.method != "PUT" {
                return None;
            }
            let mut count = count.lock().unwrap();
            *count += 1;
            (*count > 1).then(Reply::hang_up)
        });

        // Act
        let (_, plan) = world.try_run(monday(7, 0));

        // Assert: one failed attempt, and the one block written is known.
        assert_eq!(*attempts.lock().unwrap(), 2);
        let writes = plan.writes.unwrap();
        assert_eq!((writes.created, writes.block_count), (1, 1));
        let error = writes.error.unwrap();
        assert!(error.contains("connection failed"));
        assert!(error.ends_with("; 3 more write(s) postponed"));
        assert_eq!(world.blocks("").len(), 1);

        // The next check asks for a new plan once, which writes the rest.
        world.stub.recover();
        let heartbeat = Heartbeat::new(std::time::Duration::from_secs(60));
        let now = monday(7, 0);
        assert!(world.scheduler.poll(&world.instance, now, &heartbeat));
        assert!(!world.scheduler.poll(&world.instance, now, &heartbeat));
        let (_, plan) = world.run(now);
        assert_eq!(plan.writes.unwrap().created, 4);
        assert_eq!(world.stub.objects("/cal/").len(), 5);
    }

    #[test]
    fn a_single_write_that_does_not_arrive_is_made_up_for_at_the_next_check() {
        // Arrange: all is written; one more to-do needs one more block.
        let mut world = World::new();
        let now = monday(7, 0);
        world.run(now);
        world.add_task("/second/", "second-9", 9);
        world
            .stub
            .fail(|request| (request.method == "PUT").then(Reply::hang_up));

        // Act
        let (_, plan) = world.try_run(now);

        // Assert
        let writes = plan.writes.unwrap();
        assert_eq!((writes.created, writes.updated), (0, 0));
        let error = writes.error.unwrap();
        assert!(error.contains("connection failed") && !error.contains("postponed"));
        world.stub.recover();
        let heartbeat = Heartbeat::new(std::time::Duration::from_secs(60));
        assert!(world.scheduler.poll(&world.instance, now, &heartbeat));
        assert!(!world.scheduler.poll(&world.instance, now, &heartbeat));
        let (_, plan) = world.run(now);
        assert_eq!(plan.writes.unwrap().created, 1);
    }

    #[test]
    fn a_write_the_server_refuses_does_not_hold_up_the_others() {
        let mut world = World::new();
        let refused = std::sync::atomic::AtomicBool::new(false);
        world.stub.fail(move |request| {
            let first = request.method == "PUT"
                && !refused.swap(true, std::sync::atomic::Ordering::Relaxed);
            first.then(|| Reply::status(500))
        });
        let (_, plan) = world.try_run(monday(7, 0));
        let writes = plan.writes.unwrap();
        assert_eq!(writes.created, 3);
        let error = writes.error.unwrap();
        assert!(error.contains("HTTP 500") && !error.contains("postponed"));
    }

    #[test]
    fn a_stop_while_writing_leaves_a_ledger_of_what_was_written() {
        // Arrange: the writes of the second plan delete, move and create
        // blocks; each looks at the ledger on disk as a kill would leave it.
        let mut world = World::new();
        world.run(monday(7, 0));
        world.stub.remove("/first/", "first-1.ics");
        world.stub.remove("/second/", "second-2.ics");
        world.add_task("/second/", "second-0", 1);
        world.add_task("/second/", "second-9", 9);
        let heartbeat = Heartbeat::new(std::time::Duration::from_secs(60));
        world.scheduler.attend(&heartbeat);
        let ledger = world.dir.path().join(LEDGER_FILE_NAME);
        let hrefs = move || -> BTreeSet<String> {
            let ledger = Ledger::load(&ledger, "home", "/cal/", false).unwrap();
            ledger.blocks.into_iter().map(|b| b.href).collect()
        };
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        let on_disk = hrefs.clone();
        let stop_at = 3;
        world.stub.fail(move |request| {
            if matches!(request.method.as_str(), "PUT" | "DELETE") {
                let mut log = log.lock().unwrap();
                log.push((request.method.clone(), request.path.clone(), on_disk()));
                if log.len() == stop_at {
                    heartbeat.stop();
                }
            }
            None
        });

        // Act
        let (_, plan) = world.run(monday(7, 0));

        // Assert: the write under way was finished, and no other sent.
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), stop_at);
        let on_server = |world: &World| -> BTreeSet<String> {
            world.stub.objects("/cal/").into_keys().collect()
        };
        assert_eq!(hrefs(), on_server(&world));
        for pair in seen.windows(2) {
            let (method, path, _) = &pair[0];
            assert_eq!(pair[1].2.contains(path), method == "PUT");
        }
        assert!(seen.iter().any(|(method, ..)| method == "DELETE"));
        assert!(seen.iter().any(|(method, ..)| method == "PUT"));
        let writes = plan.writes.unwrap();
        assert_eq!(writes.created + writes.updated + writes.deleted, 3);

        // The next start makes up for the rest, without duplicates.
        world.stub.recover();
        world.restart();
        let (_, plan) = world.run(monday(7, 0));
        let writes = plan.writes.unwrap();
        assert!(writes.created + writes.updated + writes.deleted > 0);
        assert_eq!(hrefs(), on_server(&world));
        let (_, plan) = world.run(monday(7, 0));
        let writes = plan.writes.unwrap();
        assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));
    }

    #[test]
    fn an_ended_block_moved_ahead_is_planned_around_and_counts() {
        // Arrange: first-1 of an hour is planned; its first block has ended.
        let mut world = World::new();
        world.run(monday(7, 0));
        let blocks = world.blocks("first-1");
        let moved = blocks[0].clone();
        let now = moved.end;
        let length = moved.end.duration_since(moved.start);
        let total = |blocks: &[blocks::LedgerBlock]| {
            blocks.iter().fold(SignedDuration::ZERO, |sum, b| {
                sum + b.end.duration_since(b.start)
            })
        };
        let before = total(&blocks);

        // Act: dragged to tomorrow, 10:00.
        let (_, ics) = world.stub.objects("/cal/").remove(&moved.href).unwrap();
        let stamp = |t: Timestamp| t.strftime("%Y%m%dT%H%M%SZ").to_string();
        let to = monday(10, 0) + SignedDuration::from_hours(24);
        let ics = ics
            .replace(&stamp(moved.start), &stamp(to))
            .replace(&stamp(moved.end), &stamp(to + length));
        let name = moved.href.strip_prefix("/cal/").unwrap();
        world.stub.put("/cal/", name, &ics);
        world.run(now);
        world.run(now);

        // Assert: it stays there, nothing overlaps it, and its to-do gets
        // neither more nor less time.
        let after = world.blocks("first-1");
        let there = after.iter().find(|b| b.href == moved.href).unwrap();
        assert!(there.fixed);
        assert_eq!((there.start, there.end), (to, to + length));
        assert_eq!(world.stub.objects("/cal/")[&moved.href].1, ics);
        assert_eq!(total(&after), before);
        for b in world.blocks("").iter().filter(|b| b.href != moved.href) {
            assert!(b.end <= there.start || b.start >= there.end);
        }
    }

    #[test]
    fn a_corrected_path_goes_on_without_duplicate_blocks() {
        // Arrange: the path of the first source is wrong for one run.
        let mut world = World::new();
        world.run(monday(7, 0));
        let before = world.blocks("");
        let now = world.blocks("first")[0].end;
        let good = world.instance.clone();
        world.instance.task_sources[0].collection = Some("/wrong/".into());
        let (_, status) = world.run(now);
        assert_eq!(status.writes.unwrap().deleted, 0);

        // Act
        world.instance = good;
        let (sync, status) = world.run(now);

        // Assert
        assert_eq!(sync.error, None);
        let writes = status.writes.unwrap();
        assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));
        assert_eq!(world.blocks(""), before);
    }

    #[test]
    fn a_ledger_without_sources_is_held_and_then_gains_them() {
        // Arrange: a ledger as written before it kept the source.
        let mut world = World::new();
        world.run(monday(7, 0));
        let path = world.dir.path().join(LEDGER_FILE_NAME);
        let mut old: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for block in old["blocks"].as_array_mut().unwrap() {
            block.as_object_mut().unwrap().remove("source").unwrap();
        }
        std::fs::write(&path, old.to_string()).unwrap();
        let before = world.blocks("first");
        assert!(before.iter().all(|b| b.source.is_none()));
        let now = before[0].end;

        // Act and assert: held while the first source cannot be read; the
        // blocks of the other one gain their source.
        world.stub.rename("/first/", "/moved/");
        world.restart();
        world.run(now);
        assert_eq!(world.blocks("first"), before);
        let others = world.blocks("second");
        assert!(others.iter().all(|b| b.source.as_deref() == Some("second")));

        // Read again: they gain it too.
        world.stub.rename("/moved/", "/first/");
        world.run(now);
        let after = world.blocks("first");
        assert_eq!(after.len(), before.len());
        assert!(after.iter().all(|b| b.source.as_deref() == Some("first")));
    }

    #[test]
    fn a_source_taken_out_of_the_configuration_loses_its_blocks() {
        let mut world = World::new();
        world.run(monday(7, 0));
        world.stub.rename("/first/", "/moved/");
        world.instance.task_sources.remove(0);
        world.run(monday(7, 0));
        assert_eq!(world.blocks("first"), []);
        assert_eq!(world.blocks("second").len(), 2);
    }

    #[test]
    fn replanning_after_a_trip_writes_no_second_travel_block() {
        // Arrange: an event from 10:00 to 11:00 with a way there and back.
        let mut world = World::new();
        world.instance.planning.travel.enabled = true;
        world.instance.planning.travel.default_minutes = 5;
        world.stub.put(
            "/cal/",
            "dentist.ics",
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
             UID:dentist\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:20270104T100000Z\r\n\
             DTEND:20270104T110000Z\r\nSUMMARY:Dentist\r\nLOCATION:Musterstraße 1\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        world.run(monday(7, 0));
        let before = world.blocks("dentist");
        assert_eq!(before.len(), 2, "{before:?}");

        // Act: during the event, after it, and after the way back.
        world.run(monday(10, 30));
        world.run(monday(11, 2));
        world.run(monday(11, 30));
        world.run(monday(11, 31));

        // Assert
        assert_eq!(world.blocks("dentist"), before);
        let travel = |(_, ics): &&(u64, String)| ics.contains("X-RECUPERO-TRAVEL");
        let on_server = world.stub.objects("/cal/");
        assert_eq!(on_server.values().filter(travel).count(), 2);
    }

    /// The names of the files in the data directory that start with
    /// `blocks.json`.
    fn ledger_files(world: &World) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(world.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with(LEDGER_FILE_NAME))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_unusable_ledger_is_kept_and_nothing_is_written_until_it_is_dealt_with() {
        for (broken, reason) in [
            (r#"{"schema_version": 1, "blo"#, "EOF while parsing"),
            (r#"{"schema_version": 2}"#, "format version 2"),
        ] {
            // Arrange
            let mut world = World::new();
            world.run(monday(7, 0));
            let path = world.dir.path().join(LEDGER_FILE_NAME);
            let good = std::fs::read_to_string(&path).unwrap();
            let on_server = world.stub.objects("/cal/");
            std::fs::write(&path, broken).unwrap();
            world.add_task("/first/", "first-3", 1);

            // Act and assert: also after another restart.
            for _ in 0..2 {
                world.restart();
                for _ in 0..2 {
                    let (_, plan) = world.try_run(monday(7, 0));
                    let writes = plan.writes.unwrap();
                    assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));
                    let files = ledger_files(&world);
                    assert_eq!(files.len(), 1);
                    let file = &files[0];
                    assert!(file.starts_with("blocks.json.unreadable-"));
                    let error = writes.error.unwrap();
                    assert!(error.contains(file) && error.contains(reason));
                    let kept = std::fs::read_to_string(world.dir.path().join(file)).unwrap();
                    assert_eq!(kept, broken);
                    assert_eq!(world.stub.objects("/cal/"), on_server);
                }
            }

            // Repaired and renamed, it is used again without a restart.
            let aside = world.dir.path().join(&ledger_files(&world)[0]);
            std::fs::write(&aside, &good).unwrap();
            std::fs::rename(&aside, &path).unwrap();
            let (_, plan) = world.run(monday(7, 0));
            assert_eq!(plan.writes.unwrap().block_count, 5, "one for first-3");

            // Deleted instead: a new one, which finds the blocks again.
            std::fs::remove_file(&path).unwrap();
            world.restart();
            let (_, plan) = world.run(monday(7, 0));
            assert_eq!(plan.writes.unwrap().created, 0);
            assert_eq!(world.stub.objects("/cal/").len(), 5);
        }
    }

    #[test]
    fn a_preview_leaves_an_unusable_ledger_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LEDGER_FILE_NAME);
        std::fs::write(&path, "?").unwrap();
        let error = Ledger::load(&path, "home", "/cal/", false).unwrap_err();
        assert!(
            error.contains("blocks.json in the data directory"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"?");
    }

    /// Blocks that cannot be read, made so by `spoil`, given the world and
    /// the hrefs of one block that has ended and one that has not.
    fn unreadable_blocks_stay(spoil: impl Fn(&World, &[String; 2])) {
        for restart in [false, true] {
            // Arrange
            let mut world = World::new();
            world.run(monday(7, 0));
            let blocks = world.blocks("first");
            let hrefs = [blocks[0].href.clone(), blocks[1].href.clone()];
            let now = blocks[0].end;
            assert!(blocks[1].start > now);
            world.run(now);
            let before = world.blocks("");
            spoil(&world, &hrefs);
            let on_server = world.stub.objects("/cal/");

            // Act: something else to plan, more urgent than all others.
            world.add_task("/second/", "second-0", 1);
            if restart {
                world.restart();
            }
            for _ in 0..2 {
                let (_, plan) = world.run(now);

                // Assert
                let after = world.blocks("first");
                let old: Vec<_> = before.iter().filter(|b| hrefs.contains(&b.href)).collect();
                assert_eq!(after.iter().collect::<Vec<_>>(), old, "restart={restart}");
                let writes = plan.writes.unwrap();
                assert_eq!((writes.deleted, writes.conflicts), (0, 0));
                let now_there = world.stub.objects("/cal/");
                assert_eq!(now_there.len(), 5, "one new block, for second-0");
                for href in &hrefs {
                    assert_eq!(now_there.get(href), on_server.get(href));
                }
                let error = plan.error.unwrap();
                assert!(error.contains("the block object ") && error.contains(" and 1 more"));
            }

            // Also when their to-dos are done.
            world.stub.remove("/first/", "first-1.ics");
            world.stub.remove("/first/", "first-2.ics");
            world.run(now);
            assert_eq!(world.blocks("first").len(), 2);
            assert_eq!(world.kept(), [kept(KeptReason::Unreadable, "main", 2)]);

            // Readable again: gone like those of any to-do that is done.
            world.stub.recover();
            for href in &hrefs {
                let (_, ics) = &world.stub.objects("/cal/")[href];
                if !ics.contains("END:VCALENDAR") {
                    return;
                }
            }
            let (_, plan) = world.run(now);
            assert_eq!(world.blocks("first").len(), 0, "restart={restart}");
            assert_eq!(plan.error, None);
            assert_eq!(world.kept(), []);
        }
    }

    #[test]
    fn a_block_with_broken_data_is_not_taken_for_deleted() {
        unreadable_blocks_stay(|world, hrefs| {
            for href in hrefs {
                let name = href.strip_prefix("/cal/").unwrap();
                world
                    .stub
                    .put("/cal/", name, "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n");
            }
        });
    }

    #[test]
    fn a_block_the_server_fails_on_is_not_taken_for_deleted() {
        unreadable_blocks_stay(|world, hrefs| {
            // Changed on the server, so that it is asked for at all.
            for href in hrefs {
                let (_, ics) = world.stub.objects("/cal/").remove(href).unwrap();
                world
                    .stub
                    .put("/cal/", href.strip_prefix("/cal/").unwrap(), &ics);
            }
            let hrefs = hrefs.clone();
            world.stub.fail(move |seen| {
                let all = seen.path == "/cal/" && seen.body.contains("calendar-data");
                let query = all && seen.body.contains("calendar-query");
                (query
                    || hrefs
                        .iter()
                        .any(|h| seen.method == "REPORT" && seen.body.contains(h)))
                .then(|| Reply::status(500))
            });
        });
    }

    /// Plans the sandbox scenario `full-week` (seed date 2027-03-28, the
    /// day the clocks change); see crates/recupero-caldav/tests/sandbox.rs.
    #[cfg(feature = "sandbox-tests")]
    #[test]
    #[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
    fn plans_the_full_week_sandbox() {
        use std::time::Duration;

        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if env("RECUPERO_SANDBOX_SCENARIO").as_deref() != Some("full-week") {
            return;
        }
        let required =
            |name: &str| env(name).unwrap_or_else(|| panic!("{name} is not set; see README"));
        let url = required("RECUPERO_SANDBOX_URL");
        let user = required("RECUPERO_SANDBOX_USER");
        let seed: Date = env("RECUPERO_SANDBOX_SEED_DATE")
            .unwrap_or_else(|| "2027-03-28".to_owned())
            .parse()
            .unwrap();
        assert_eq!(
            seed,
            date(2027, 3, 28),
            "the expectations below assume this seed date"
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), required("RECUPERO_SANDBOX_PASSWORD")).unwrap();

        let base = url.trim_end_matches('/');
        let path = |name: &str| {
            let rest = base.split_once("://").map_or(base, |(_, r)| r);
            let root = rest.find('/').map_or("", |i| &rest[i..]);
            format!("{root}/calendars/{user}/{name}/")
        };
        let instance = parse(
            format!(
                r#"{{"schema_version": 1, "timezone": "Europe/Berlin",
                "accounts": [{{"id": "sandbox", "type": "caldav", "url": "{url}",
                    "username": "{user}", "password": {{"secret_file": "pw"}}}}],
                "task_sources": [{{"id": "tasks", "account": "sandbox", "collection": "{tasks}"}}],
                "calendars": [
                    {{"id": "personal", "account": "sandbox", "collection": "{personal}", "role": "target"}},
                    {{"id": "work", "account": "sandbox", "collection": "{work}", "role": "busy"}},
                    {{"id": "birthdays", "account": "sandbox", "collection": "{birthdays}", "role": "busy", "busy": "never"}},
                    {{"id": "holidays", "account": "sandbox", "collection": "{holidays}", "role": "busy", "busy": "always"}},
                    {{"id": "absences", "account": "sandbox", "collection": "{absences}", "role": "busy"}}
                ],
                "planning": {{"contexts": [{{"id": "work", "default": true, "calendars": ["work"],
                    "hours": {{
                        "mon": {{"windows": [{{"start": "08:00", "end": "18:00"}}], "max_minutes": 510}},
                        "tue": {{"windows": [{{"start": "08:00", "end": "18:00"}}], "max_minutes": 510}},
                        "wed": {{"windows": [{{"start": "08:00", "end": "18:00"}}], "max_minutes": 510}},
                        "thu": {{"windows": [{{"start": "08:00", "end": "18:00"}}], "max_minutes": 510}},
                        "fri": {{"windows": [{{"start": "08:00", "end": "18:00"}}], "max_minutes": 510}}
                    }}}}]}}, "writing": {{"dry_run": true}}}}"#,
                tasks = path("tasks"),
                personal = path("personal"),
                work = path("work"),
                birthdays = path("birthdays"),
                holidays = path("holidays"),
                absences = path("absences"),
            )
            .as_bytes(),
        )
        .unwrap();

        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut syncer = Syncer::new(dir.path());
        let sync = syncer.run(&instance, &heartbeat);
        assert_eq!(sync.error, None, "{sync:?}");
        assert_eq!(sync.open_task_count, 6);

        let mut scheduler = Scheduler::new(dir.path(), dir.path());
        let now = local(seed, 7, 0);
        scheduler.poll(&instance, now, &heartbeat);
        let (status, plan) = scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), now);
        assert_eq!(status.error, None, "{status:?}");
        assert!(dir.path().join(PLAN_FILE_NAME).is_file());

        // Monday to Thursday are full of work; Friday (day 5) is the first
        // free day, in summer time after the clock change on day 0.
        let outcome = |uid: &str| {
            let uid = format!("recupero-full-week-task-{uid}");
            plan.tasks.iter().find(|t| t.uid == uid).unwrap().clone()
        };
        let blocks = |uid: &str| {
            let uid = format!("recupero-full-week-task-{uid}");
            plan.blocks
                .iter()
                .filter(|b| b.uid == uid)
                .map(|b| (b.start, b.end))
                .collect::<Vec<_>>()
        };
        let friday = date(2027, 4, 2);
        assert_eq!(
            blocks("urgent-no-due").first().map(|b| b.0.to_string()),
            Some("2027-04-02T06:00:00Z".to_owned())
        );
        // 6 h due on Tuesday 17:00 and 15 min due on Wednesday 18:00
        // (floating): the work calendar leaves only gaps that the buffer
        // eats. Both are planned late and reported.
        let mut conflicts: Vec<String> = plan.conflicts().map(|t| t.uid.clone()).collect();
        conflicts.sort();
        assert_eq!(
            conflicts,
            [
                "recupero-full-week-task-floating-due",
                "recupero-full-week-task-too-long"
            ]
        );
        assert_eq!(outcome("too-long").outcome, Outcome::Late);
        // Half done: 2 of 4 h left, due Saturday; the talk may not start
        // before Friday 09:00 and is due next Tuesday, which is taken by a
        // conference. Both must go on Friday, ahead of the 6 h task even
        // though that has the higher priority.
        assert_eq!(outcome("half-done").planned, SignedDuration::from_hours(2));
        for name in ["half-done", "future-start", "urgent-no-due"] {
            let t = outcome(name);
            assert_eq!(t.outcome, Outcome::Scheduled, "{name}");
            assert!(
                blocks(name)
                    .iter()
                    .all(|b| b.0 >= local(friday, 8, 0) && b.1 <= local(friday, 18, 0)),
                "{name}"
            );
        }
        assert!(blocks("future-start")[0].0 >= local(friday, 9, 0));
        // Friday's budget of 8.5 h holds.
        let friday_minutes: i64 = plan
            .blocks
            .iter()
            .filter(|b| b.start >= local(friday, 0, 0) && b.end <= local(date(2027, 4, 3), 0, 0))
            .map(|b| b.end.duration_since(b.start).as_mins())
            .sum();
        assert!(friday_minutes <= 510, "{friday_minutes}");

        // No block touches a time that is busy.
        let events = scheduler.calendars.events();
        let taken = busy(&instance, &berlin(), &events);
        for block in &plan.blocks {
            for b in &taken {
                assert!(
                    block.end <= b.start || block.start >= b.end,
                    "{block:?} overlaps {b:?}"
                );
            }
        }
    }

    /// Writes blocks to the sandbox scenario `default` (seed date
    /// 2027-01-04, a Monday) and follows what the user does to them. Changes
    /// the sandbox's data, so it runs in a job of its own.
    #[cfg(feature = "sandbox-tests")]
    #[test]
    #[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
    fn writes_blocks_to_the_sandbox() {
        use std::time::Duration;

        use recupero_caldav::{Client, Condition, agent};

        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if env("RECUPERO_SANDBOX_SCENARIO").is_some_and(|s| s != "default") {
            return;
        }
        let required =
            |name: &str| env(name).unwrap_or_else(|| panic!("{name} is not set; see README"));
        let url = required("RECUPERO_SANDBOX_URL");
        let user = required("RECUPERO_SANDBOX_USER");
        let password = required("RECUPERO_SANDBOX_PASSWORD");
        let seed: Date = env("RECUPERO_SANDBOX_SEED_DATE")
            .unwrap_or_else(|| "2027-01-04".to_owned())
            .parse()
            .unwrap();
        assert_eq!(
            seed,
            date(2027, 1, 4),
            "the steps below assume this seed date"
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), &password).unwrap();

        let base = url.trim_end_matches('/');
        let rest = base.split_once("://").map_or(base, |(_, r)| r);
        let root = rest.find('/').map_or("", |i| &rest[i..]);
        let personal = format!("{root}/calendars/{user}/personal/");
        let tasks_path = format!("{root}/calendars/{user}/tasks/");
        let instance = parse(
            format!(
                r#"{{"schema_version": 1, "timezone": "Europe/Berlin",
                "accounts": [{{"id": "sandbox", "type": "caldav", "url": "{url}",
                    "username": "{user}", "password": {{"secret_file": "pw"}}}}],
                "task_sources": [{{"id": "tasks", "account": "sandbox", "collection": "{tasks_path}"}}],
                "calendars": [{{"id": "personal", "account": "sandbox", "collection": "{personal}", "role": "target"}}]}}"#
            )
            .as_bytes(),
        )
        .unwrap();

        let agent = agent();
        let client = Client::new(&agent, &url, &user, &password).unwrap();
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut syncer = Syncer::new(dir.path());
        let mut scheduler = Scheduler::new(dir.path(), dir.path());
        let now = local(seed, 7, 0);
        let run = |syncer: &mut Syncer, scheduler: &mut Scheduler| {
            let sync = syncer.run(&instance, &heartbeat);
            assert_eq!(sync.error, None, "{sync:?}");
            let changed = scheduler.poll(&instance, now, &heartbeat);
            let (status, plan) = scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), now);
            assert_eq!(status.error, None, "{status:?}");
            (changed, status, plan)
        };
        // Recupero's blocks on the server, by task.
        let blocks_on_server = || {
            let events = client
                .events(&personal, now, local(date(2027, 1, 20), 0, 0))
                .unwrap()
                .events;
            events
                .into_iter()
                .filter(|e| e.recupero_task.is_some())
                .collect::<Vec<_>>()
        };
        let task_uid = |n: &str| format!("recupero-mock-{n}");
        let of = |events: &[Event], task: &str| {
            events
                .iter()
                .filter(|e| e.recupero_task.as_deref() == Some(task))
                .cloned()
                .collect::<Vec<_>>()
        };
        let span = |e: &Event| e.span(&TimeZone::UTC).unwrap();
        let put_event = |name: &str, start: Timestamp, end: Timestamp| {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
                 UID:{name}\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:{}\r\nDTEND:{}\r\n\
                 SUMMARY:Meeting\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
                recupero_caldav::utc(start),
                recupero_caldav::utc(end)
            );
            client
                .put(&format!("{personal}{name}.ics"), &ics, Condition::Absent)
                .unwrap();
        };

        // 1. Blocks are written, marked and linked to their task.
        let (_, status, plan) = run(&mut syncer, &mut scheduler);
        let writes = status.writes.clone().unwrap();
        assert!(!writes.dry_run);
        assert_eq!(writes.created as usize, plan.blocks.len(), "{writes:?}");
        assert!(writes.created > 0);
        let on_server = blocks_on_server();
        assert_eq!(on_server.len(), plan.blocks.len());
        for e in &on_server {
            assert!(e.uid.starts_with("recupero-"));
            let hash = crate::blocks::block_hash(&e.hash_input(&TimeZone::UTC).unwrap());
            assert_eq!(e.recupero_hash.as_deref(), Some(hash.as_str()));
            assert!(e.categories.iter().any(|c| c == "Recupero"));
        }
        // Its own writes are no change, and nothing is written again.
        let (changed, status, _) = run(&mut syncer, &mut scheduler);
        assert!(!changed, "own writes must not count as a change");
        let writes = status.writes.unwrap();
        assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));

        // 2. A completed task loses its blocks.
        let groceries = task_uid("04");
        assert_ne!(of(&on_server, &groceries).len(), 0);
        let object = client
            .vtodo_objects(&tasks_path)
            .unwrap()
            .into_iter()
            .find(|o| o.data.contains(&format!("UID:{groceries}")))
            .unwrap();
        let done = object.data.replacen(
            "END:VTODO",
            "STATUS:COMPLETED\r\nCOMPLETED:20270104T050000Z\r\nEND:VTODO",
            1,
        );
        client
            .put(
                &object.href,
                &done,
                Condition::Matches(object.etag.as_deref().unwrap()),
            )
            .unwrap();
        let (_, status, _) = run(&mut syncer, &mut scheduler);
        assert!(status.writes.unwrap().deleted >= 1);
        let on_server = blocks_on_server();
        assert_eq!(of(&on_server, &groceries).len(), 0);

        // 3. An event over a block moves that block; it keeps its UID.
        let report = task_uid("01");
        let block = of(&on_server, &report)[0].clone();
        let (start, end) = span(&block);
        put_event("test-meeting-1", start, end);
        let (changed, status, _) = run(&mut syncer, &mut scheduler);
        assert!(changed);
        assert!(status.writes.unwrap().updated >= 1);
        let on_server = blocks_on_server();
        let moved = on_server.iter().find(|e| e.uid == block.uid).unwrap();
        let (s, e) = span(moved);
        assert!(
            e <= start || s >= end,
            "the block still overlaps the meeting"
        );

        // 4. A block deleted by hand: the task is planned again at once,
        // but not into the deleted time.
        let plumber = task_uid("02");
        let block = of(&on_server, &plumber)[0].clone();
        let (start, end) = span(&block);
        client
            .delete(&block.href, block.etag.as_deref().unwrap())
            .unwrap();
        let (changed, status, _) = run(&mut syncer, &mut scheduler);
        assert!(changed);
        assert!(status.writes.unwrap().created >= 1);
        let on_server = blocks_on_server();
        let again = of(&on_server, &plumber);
        assert_ne!(again.len(), 0);
        for b in &again {
            assert_ne!(b.uid, block.uid);
            let (s, e) = span(b);
            assert!(e <= start || s >= end, "planned into the deleted time");
        }

        // 5. A block changed on the server while Recupero writes it: the
        // write is refused (412), the user's version stays, and the block
        // is then fixed.
        let passport = task_uid("05");
        let block = of(&on_server, &passport)[0].clone();
        let (start, end) = span(&block);
        put_event("test-meeting-2", start, end);
        scheduler.poll(&instance, now, &heartbeat);
        let object = client
            .multiget(
                &personal,
                std::slice::from_ref(&block.href),
                recupero_caldav::Content::Todos,
            )
            .unwrap()
            .remove(0);
        let edited = object.data.replacen("SUMMARY:", "SUMMARY:Mine: ", 1);
        client
            .put(
                &block.href,
                &edited,
                Condition::Matches(object.etag.as_deref().unwrap()),
            )
            .unwrap();
        let (status, _) = scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), now);
        let writes = status.writes.unwrap();
        assert_eq!(writes.conflicts, 1, "{writes:?}");
        assert!(
            status
                .conflicts
                .iter()
                .any(|c| c.uid == passport && c.reason == ConflictReason::WriteConflict)
        );
        let on_server = blocks_on_server();
        let kept = on_server.iter().find(|e| e.uid == block.uid).unwrap();
        assert_eq!(
            span(kept),
            (start, end),
            "the user's version was overwritten"
        );

        let (changed, status, _) = run(&mut syncer, &mut scheduler);
        assert!(changed);
        let writes = status.writes.unwrap();
        assert_eq!(writes.conflicts, 0);
        assert!(writes.fixed_count >= 1);
        assert!(
            status
                .conflicts
                .iter()
                .any(|c| c.uid == passport && c.reason == ConflictReason::PinnedOverlap)
        );
        let on_server = blocks_on_server();
        let kept = on_server.iter().find(|e| e.uid == block.uid).unwrap();
        assert_eq!(span(kept), (start, end));

        // Nothing left to do: a further run writes nothing.
        let (changed, status, _) = run(&mut syncer, &mut scheduler);
        assert!(!changed);
        let writes = status.writes.unwrap();
        assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));

        // 6. Later, a block that has passed counts as done. Deleted by
        // hand, it no longer does: its task gets that time again.
        let mut on_server = blocks_on_server();
        on_server.sort_by_key(|e| span(e).0);
        let past = on_server[0].clone();
        let task = past.recupero_task.clone().unwrap();
        let (start, end) = span(&past);
        let later = end;
        let planned = |scheduler: &mut Scheduler| {
            scheduler.poll(&instance, later, &heartbeat);
            let (status, plan) =
                scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), later);
            assert_eq!(status.error, None, "{status:?}");
            plan.tasks
                .iter()
                .filter(|t| t.uid == task)
                .map(|t| t.planned)
                .sum::<SignedDuration>()
        };
        let before = planned(&mut scheduler);
        client
            .delete(&past.href, past.etag.as_deref().unwrap())
            .unwrap();
        let after = planned(&mut scheduler);
        assert_eq!(after, before + end.duration_since(start));
    }

    /// Subtasks, checklists, rhythms and changes by hand against the
    /// sandbox scenario `default` (seed date 2027-01-04, a Monday). Adds
    /// to-dos of its own and looks only at their blocks, so it can run after
    /// [`writes_blocks_to_the_sandbox`] in the same sandbox. Changes the
    /// sandbox's data.
    #[cfg(feature = "sandbox-tests")]
    #[test]
    #[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
    fn plans_subtasks_and_checklists_in_the_sandbox() {
        use std::time::Duration;

        use recupero_caldav::{Client, Condition, Content, agent};

        use crate::blocks::block_hash;
        use crate::sync::Syncer;

        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if env("RECUPERO_SANDBOX_SCENARIO").is_some_and(|s| s != "default") {
            return;
        }
        let required =
            |name: &str| env(name).unwrap_or_else(|| panic!("{name} is not set; see README"));
        let url = required("RECUPERO_SANDBOX_URL");
        let user = required("RECUPERO_SANDBOX_USER");
        let password = required("RECUPERO_SANDBOX_PASSWORD");
        let seed: Date = env("RECUPERO_SANDBOX_SEED_DATE")
            .unwrap_or_else(|| "2027-01-04".to_owned())
            .parse()
            .unwrap();
        assert_eq!(
            seed,
            date(2027, 1, 4),
            "the steps below assume this seed date"
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), &password).unwrap();

        let base = url.trim_end_matches('/');
        let rest = base.split_once("://").map_or(base, |(_, r)| r);
        let root = rest.find('/').map_or("", |i| &rest[i..]);
        let personal = format!("{root}/calendars/{user}/personal/");
        let tasks_path = format!("{root}/calendars/{user}/tasks/");
        let instance = parse(
            format!(
                r#"{{"schema_version": 2, "timezone": "Europe/Berlin",
                "accounts": [{{"id": "sandbox", "type": "caldav", "url": "{url}",
                    "username": "{user}", "password": {{"secret_file": "pw"}}}}],
                "task_sources": [{{"id": "tasks", "account": "sandbox", "collection": "{tasks_path}"}}],
                "calendars": [{{"id": "personal", "account": "sandbox", "collection": "{personal}", "role": "target"}}],
                "planning": {{
                    "categories": [{{"name": "Focus", "rhythm": "pomodoro"}}],
                    "rhythms": [{{"id": "pomodoro", "work_minutes": 25, "break_minutes": 5,
                                  "long_break_minutes": 15, "long_break_after": 4}}]
                }},
                "writing": {{"delete_past_blocks": true}}}}"#
            )
            .as_bytes(),
        )
        .unwrap();

        let agent = agent();
        let client = Client::new(&agent, &url, &user, &password).unwrap();
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut syncer = Syncer::new(dir.path());
        let mut scheduler = Scheduler::new(dir.path(), dir.path());
        let now = local(seed, 7, 0);
        let run = |syncer: &mut Syncer, scheduler: &mut Scheduler| {
            let sync = syncer.run(&instance, &heartbeat);
            assert_eq!(sync.error, None, "{sync:?}");
            scheduler.poll(&instance, now, &heartbeat);
            let (status, _) = scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), now);
            assert_eq!(status.error, None, "{status:?}");
            let writes = status.writes.clone().unwrap();
            assert_eq!(writes.conflicts, 0, "{writes:?}");
            assert_eq!(writes.error, None, "{writes:?}");
            status
        };
        let parent = "recupero-step4-parent";
        let child = "recupero-step4-child";
        // The blocks of a to-do on the server, by start.
        let blocks_of = |task: &str| {
            let mut events: Vec<Event> = client
                .events(&personal, now, local(date(2027, 1, 20), 0, 0))
                .unwrap()
                .events
                .into_iter()
                .filter(|e| e.recupero_task.as_deref() == Some(task))
                .collect();
            events.sort_by_key(|e| e.span(&TimeZone::UTC).unwrap().0);
            events
        };
        let span = |e: &Event| e.span(&TimeZone::UTC).unwrap();
        let minutes_of = |e: &Event| {
            let (s, e) = span(e);
            e.duration_since(s).as_mins()
        };
        let put_todo = |uid: &str, body: &str| {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
                 UID:{uid}\r\nDTSTAMP:20270101T000000Z\r\n{body}END:VTODO\r\nEND:VCALENDAR\r\n"
            );
            let href = format!("{tasks_path}{uid}.ics");
            match client.etag(&href).unwrap() {
                Some(etag) => client.put(&href, &ics, Condition::Matches(&etag)),
                None => client.put(&href, &ics, Condition::Absent),
            }
            .unwrap();
        };
        // Changes one of Recupero's events on the server, as an app would.
        let edit_event = |event: &Event, edit: &dyn Fn(&str) -> String| {
            let object = client
                .multiget(&personal, std::slice::from_ref(&event.href), Content::Todos)
                .unwrap()
                .remove(0);
            client
                .put(
                    &event.href,
                    &edit(&object.data),
                    Condition::Matches(object.etag.as_deref().unwrap()),
                )
                .unwrap();
        };
        let parent_body = |list: &str| {
            format!(
                "SUMMARY:Move flat\r\nX-ESTIMATED-DURATION:PT2H\r\nDUE:20270115T170000Z\r\n\
                 DESCRIPTION:Before the move\\n{list}\r\n"
            )
        };

        // 1. A parent of 2 h with a subtask of 1 h: 1 h is left for the
        // parent's checklist of three items, 20 min each; the ticked one
        // gets none. The subtask is worked in Pomodoro units: 25 + 35 min
        // (a rest of 10 min joins the last unit).
        put_todo(
            parent,
            &parent_body("- [ ] Book van\\n- [x] Boxes\\n- [ ] Hand over keys"),
        );
        put_todo(
            child,
            &format!(
                "SUMMARY:Pack books\r\nRELATED-TO:{parent}\r\nCATEGORIES:Focus\r\n\
                 X-ESTIMATED-DURATION:PT1H\r\nDUE:20270112T170000Z\r\n"
            ),
        );
        run(&mut syncer, &mut scheduler);
        let items = blocks_of(parent);
        let titles: Vec<&str> = items
            .iter()
            .map(|e| e.summary.as_deref().unwrap())
            .collect();
        assert_eq!(titles, ["Move flat: Book van", "Move flat: Hand over keys"]);
        for e in &items {
            assert_eq!(minutes_of(e), 20);
            assert!(e.recupero_item.is_some());
            assert_eq!(
                e.description.as_deref(),
                Some("Before the move\n- [ ] Book van\n- [x] Boxes\n- [ ] Hand over keys")
            );
            // The hash Recupero wrote matches the event as it is read.
            assert_eq!(
                e.recupero_hash.as_deref(),
                Some(block_hash(&e.hash_input(&TimeZone::UTC).unwrap()).as_str())
            );
        }
        let units = blocks_of(child);
        let lengths: Vec<i64> = units.iter().map(minutes_of).collect();
        assert_eq!(lengths, [25, 35]);
        assert!(
            span(&units[1]).0.duration_since(span(&units[0]).1) >= SignedDuration::from_mins(5)
        );

        // 2. Ticking off an item removes its block; the other one stays.
        let keys = items[1].clone();
        put_todo(
            parent,
            &parent_body("- [x] Book van\\n- [x] Boxes\\n- [ ] Hand over keys"),
        );
        let status = run(&mut syncer, &mut scheduler);
        assert!(status.writes.unwrap().deleted >= 1);
        let items = blocks_of(parent);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].uid, keys.uid);

        // 3. A note added to a block makes it fixed: it is not rewritten,
        // even when the to-do's description changes.
        edit_event(&keys, &|ics| {
            ics.replacen("DESCRIPTION:", "DESCRIPTION:Ask for the second key. ", 1)
        });
        put_todo(
            parent,
            &parent_body("- [x] Book van\\n- [x] Boxes\\n- [ ] Hand over keys\\n"),
        );
        let status = run(&mut syncer, &mut scheduler);
        assert!(status.writes.unwrap().fixed_count >= 1);
        let items = blocks_of(parent);
        assert_eq!(items[0].uid, keys.uid);
        assert!(
            items[0]
                .description
                .as_deref()
                .unwrap()
                .starts_with("Ask for the second key.")
        );

        // 4. A unit lengthened by hand by half an hour: the other unit
        // keeps its length; the task gets the extra time.
        let first = units[0].clone();
        let (start, end) = span(&first);
        let longer = end.checked_add(SignedDuration::from_mins(30)).unwrap();
        edit_event(&first, &|ics| {
            ics.replacen(
                &format!("DTEND:{}", recupero_caldav::utc(end)),
                &format!("DTEND:{}", recupero_caldav::utc(longer)),
                1,
            )
        });
        run(&mut syncer, &mut scheduler);
        let units = blocks_of(child);
        let got: Vec<(String, i64)> = units
            .iter()
            .map(|e| (e.uid.clone(), minutes_of(e)))
            .collect();
        assert_eq!(got[0], (first.uid.clone(), 55));
        assert_eq!(span(&units[0]).0, start);
        assert_eq!(got.iter().map(|g| g.1).sum::<i64>(), 90, "{got:?}");
        assert!(got[1..].iter().all(|g| g.1 <= 35), "{got:?}");

        // 5. The subtask done: all its blocks go, the one changed by hand
        // too. Then a block cancelled by hand counts as deleted.
        put_todo(
            child,
            &format!(
                "SUMMARY:Pack books\r\nRELATED-TO:{parent}\r\nSTATUS:COMPLETED\r\n\
                 COMPLETED:20270104T060000Z\r\nX-ESTIMATED-DURATION:PT1H\r\n"
            ),
        );
        run(&mut syncer, &mut scheduler);
        assert_eq!(blocks_of(child), []);
        edit_event(&blocks_of(parent)[0], &|ics| {
            ics.replacen("END:VEVENT", "STATUS:CANCELLED\r\nEND:VEVENT", 1)
        });
        run(&mut syncer, &mut scheduler);
        let again = blocks_of(parent);
        let live: Vec<&Event> = again
            .iter()
            .filter(|e| e.status != EventStatus::Cancelled)
            .collect();
        // Planned again, not into the cancelled time.
        assert_eq!(live.len(), 1);
        assert_ne!(live[0].uid, keys.uid);

        // 6. A to-do in one block, then switched to always split: blocks
        // of the shortest part (30 min), the rest with the last one.
        let split = "recupero-always-split";
        let body = "SUMMARY:Sort photos\r\nX-ESTIMATED-DURATION:PT1H40M\r\n";
        let minutes = || blocks_of(split).iter().map(minutes_of).collect::<Vec<_>>();
        put_todo(split, &format!("{body}X-RECUPERO-SPLIT:FALSE\r\n"));
        run(&mut syncer, &mut scheduler);
        assert_eq!(minutes(), [100]);
        put_todo(split, &format!("{body}X-RECUPERO-SPLIT:ALWAYS\r\n"));
        run(&mut syncer, &mut scheduler);
        let mut lengths = minutes();
        lengths.sort_unstable();
        assert_eq!(lengths, [30, 30, 40]);

        // Nothing left to do: a further run writes nothing.
        let status = run(&mut syncer, &mut scheduler);
        let writes = status.writes.unwrap();
        assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));
    }

    /// Travel time against the sandbox scenario `default` (seed date
    /// 2027-01-04, a Monday). Adds events and a to-do of its own and looks
    /// only at their travel blocks, so it can run after the other writing
    /// tests in the same sandbox. Changes the sandbox's data.
    #[cfg(feature = "sandbox-tests")]
    #[test]
    #[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
    fn writes_travel_to_the_sandbox() {
        use std::time::Duration;

        use recupero_caldav::{Client, Condition, Content, agent};

        use crate::blocks::block_hash;
        use crate::sync::Syncer;

        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if env("RECUPERO_SANDBOX_SCENARIO").is_some_and(|s| s != "default") {
            return;
        }
        let required =
            |name: &str| env(name).unwrap_or_else(|| panic!("{name} is not set; see README"));
        let url = required("RECUPERO_SANDBOX_URL");
        let user = required("RECUPERO_SANDBOX_USER");
        let password = required("RECUPERO_SANDBOX_PASSWORD");
        let seed: Date = env("RECUPERO_SANDBOX_SEED_DATE")
            .unwrap_or_else(|| "2027-01-04".to_owned())
            .parse()
            .unwrap();
        assert_eq!(
            seed,
            date(2027, 1, 4),
            "the steps below assume this seed date"
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pw"), &password).unwrap();

        let base = url.trim_end_matches('/');
        let rest = base.split_once("://").map_or(base, |(_, r)| r);
        let root = rest.find('/').map_or("", |i| &rest[i..]);
        let personal = format!("{root}/calendars/{user}/personal/");
        let tasks_path = format!("{root}/calendars/{user}/tasks/");
        let instance = parse(
            format!(
                r#"{{"schema_version": 3, "timezone": "Europe/Berlin",
                "accounts": [{{"id": "sandbox", "type": "caldav", "url": "{url}",
                    "username": "{user}", "password": {{"secret_file": "pw"}}}}],
                "task_sources": [{{"id": "tasks", "account": "sandbox", "collection": "{tasks_path}"}}],
                "calendars": [{{"id": "personal", "account": "sandbox", "collection": "{personal}", "role": "target"}}],
                "planning": {{"travel": {{"enabled": true, "default_minutes": 20,
                    "places": [{{"location": "Musterstraße 1", "minutes": 40}}]}}}}}}"#
            )
            .as_bytes(),
        )
        .unwrap();

        let agent = agent();
        let client = Client::new(&agent, &url, &user, &password).unwrap();
        let heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut syncer = Syncer::new(dir.path());
        let mut scheduler = Scheduler::new(dir.path(), dir.path());
        let now = local(seed, 7, 0);
        let thursday = date(2027, 1, 7);
        let at = |h: i8, m: i8| local(thursday, h, m);
        let run = |syncer: &mut Syncer, scheduler: &mut Scheduler| {
            let sync = syncer.run(&instance, &heartbeat);
            assert_eq!(sync.error, None, "{sync:?}");
            scheduler.poll(&instance, now, &heartbeat);
            let (status, plan) = scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), now);
            assert_eq!(status.error, None, "{status:?}");
            let writes = status.writes.clone().unwrap();
            assert_eq!(writes.conflicts, 0, "{writes:?}");
            assert_eq!(writes.error, None, "{writes:?}");
            (status, plan)
        };
        let all_blocks = || {
            client
                .events(&personal, now, local(date(2027, 1, 20), 0, 0))
                .unwrap()
                .events
                .into_iter()
                .filter(|e| e.recupero_task.is_some())
                .collect::<Vec<Event>>()
        };
        // The travel blocks of an event or to-do: (way, start, end), by start.
        let span = |e: &Event| e.span(&TimeZone::UTC).unwrap();
        let travel_of = |related: &str| {
            let mut out: Vec<(String, Timestamp, Timestamp)> = all_blocks()
                .iter()
                .filter(|e| e.recupero_task.as_deref() == Some(related))
                .filter_map(|e| {
                    let (s, end) = span(e);
                    e.recupero_travel.clone().map(|t| (t, s, end))
                })
                .collect();
            out.sort_by_key(|t| t.1);
            out
        };
        let leg = |way: &str, s: Timestamp, e: Timestamp| (way.to_owned(), s, e);
        let put_event = |uid: &str, start: Timestamp, end: Timestamp, location: &str| {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
                 UID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:{}\r\nDTEND:{}\r\n\
                 SUMMARY:Appointment\r\nLOCATION:{location}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
                recupero_caldav::utc(start),
                recupero_caldav::utc(end)
            );
            let href = format!("{personal}{uid}.ics");
            match client.etag(&href).unwrap() {
                Some(etag) => client.put(&href, &ics, Condition::Matches(&etag)),
                None => client.put(&href, &ics, Condition::Absent),
            }
            .unwrap();
        };
        let dentist = "test-travel-dentist";
        let review = "test-travel-review";
        let errand = "recupero-step5-errand";

        // 1. Events with a place get travel; an online meeting gets none. An
        // errand gets its way there and back around its block.
        put_event(dentist, at(10, 0), at(11, 0), "Dentist\\, Musterstraße 1");
        put_event(review, at(14, 0), at(15, 0), "Office");
        put_event(
            "test-travel-call",
            at(12, 0),
            at(12, 30),
            "https://meet.example.test/abc",
        );
        client
            .put(
                &format!("{tasks_path}{errand}.ics"),
                &format!(
                    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
                     UID:{errand}\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:Post office\r\n\
                     LOCATION:Station Road 2\r\nX-ESTIMATED-DURATION:PT30M\r\n\
                     DTSTART:{}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
                    recupero_caldav::utc(at(7, 0))
                ),
                Condition::Absent,
            )
            .unwrap();
        // A subtask without a location of its own, at its parent's place
        // (which has no estimate and is not planned itself): it shares a
        // visit with the errand there.
        let put_todo = |uid: &str, body: &str| {
            client
                .put(
                    &format!("{tasks_path}{uid}.ics"),
                    &format!(
                        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
                         UID:{uid}\r\nDTSTAMP:20270101T000000Z\r\n{body}\r\n\
                         DTSTART:{}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
                        recupero_caldav::utc(at(7, 0))
                    ),
                    Condition::Absent,
                )
                .unwrap();
        };
        let town = "recupero-step5-town";
        let parcel = "recupero-step5-parcel";
        put_todo(town, "SUMMARY:In town\r\nLOCATION:Station Road 2");
        put_todo(
            parcel,
            &format!("SUMMARY:Parcel\r\nRELATED-TO:{town}\r\nX-ESTIMATED-DURATION:PT15M"),
        );
        run(&mut syncer, &mut scheduler);
        assert_eq!(travel_of(dentist), [leg("to", at(9, 20), at(10, 0))]);
        // From the dentist's to the office the same day: one trip, the
        // longer time of the two places.
        assert_eq!(
            travel_of(review),
            [
                leg("to", at(13, 20), at(14, 0)),
                leg("back", at(15, 0), at(15, 20))
            ]
        );
        assert_eq!(travel_of("test-travel-call"), []);
        let trips = all_blocks();
        for e in trips.iter().filter(|e| e.recupero_travel.is_some()) {
            assert!(!e.transparent);
            assert!(e.categories.iter().any(|c| c == "Recupero"));
            assert!(e.summary.as_deref().unwrap().starts_with("Travel"));
            assert_eq!(
                e.recupero_hash.as_deref(),
                Some(block_hash(&e.hash_input(&TimeZone::UTC).unwrap()).as_str())
            );
        }
        let block_of = |uid: &str| {
            trips
                .iter()
                .find(|e| e.recupero_task.as_deref() == Some(uid) && e.recupero_travel.is_none())
                .map(span)
                .unwrap()
        };
        // The errand and the parcel back to back: one way there before the
        // first, one way back after the last, none between them.
        let (post, box_) = (block_of(errand), block_of(parcel));
        let visit = if post.0 <= box_.0 {
            assert_eq!(post.1, box_.0);
            (post.0, box_.1)
        } else {
            assert_eq!(box_.1, post.0);
            (box_.0, post.1)
        };
        let minutes = SignedDuration::from_mins;
        let mut legs = travel_of(errand);
        legs.extend(travel_of(parcel));
        legs.sort_by_key(|l| l.1);
        assert_eq!(
            legs,
            [
                leg("to", visit.0.checked_sub(minutes(20)).unwrap(), visit.0),
                leg("back", visit.1, visit.1.checked_add(minutes(20)).unwrap()),
            ]
        );
        let titles: Vec<String> = trips
            .iter()
            .filter(|e| {
                e.recupero_travel.is_some()
                    && [Some(errand), Some(parcel)].contains(&e.recupero_task.as_deref())
            })
            .filter_map(|e| e.summary.clone())
            .collect();
        assert!(
            titles.iter().all(|t| t.ends_with(": Station Road 2")),
            "{titles:?}"
        );
        assert_eq!(travel_of(town), []);
        // No block of a to-do lies in the travel time (blocks changed by hand
        // in the tests before stay where they are).
        let taken: Vec<(Timestamp, Timestamp)> = trips
            .iter()
            .filter(|e| e.recupero_travel.is_some())
            .map(span)
            .collect();
        let untouched = |e: &&Event| {
            e.recupero_hash.as_deref()
                == Some(block_hash(&e.hash_input(&TimeZone::UTC).unwrap()).as_str())
        };
        for e in trips
            .iter()
            .filter(|e| e.recupero_travel.is_none())
            .filter(untouched)
        {
            let (s, end) = span(e);
            assert!(
                taken.iter().all(|t| end <= t.0 || s >= t.1),
                "a block lies in travel time"
            );
        }

        // 2. The event moves: its travel moves with it and keeps its UID.
        let before: Vec<String> = all_blocks()
            .iter()
            .filter(|e| e.recupero_task.as_deref() == Some(dentist))
            .map(|e| e.uid.clone())
            .collect();
        put_event(dentist, at(11, 0), at(12, 0), "Dentist\\, Musterstraße 1");
        run(&mut syncer, &mut scheduler);
        assert_eq!(travel_of(dentist), [leg("to", at(10, 20), at(11, 0))]);
        let after: Vec<String> = all_blocks()
            .iter()
            .filter(|e| e.recupero_task.as_deref() == Some(dentist))
            .map(|e| e.uid.clone())
            .collect();
        assert_eq!(before, after);

        // 3. A travel block changed by hand stays as it is, even when its
        // event moves.
        let back = all_blocks()
            .into_iter()
            .find(|e| {
                e.recupero_task.as_deref() == Some(review)
                    && e.recupero_travel.as_deref() == Some("back")
            })
            .unwrap();
        let object = client
            .multiget(&personal, std::slice::from_ref(&back.href), Content::Todos)
            .unwrap()
            .remove(0);
        client
            .put(
                &back.href,
                &object.data.replacen("SUMMARY:", "SUMMARY:By bike: ", 1),
                Condition::Matches(object.etag.as_deref().unwrap()),
            )
            .unwrap();
        put_event(review, at(15, 0), at(16, 0), "Office");
        let (status, _) = run(&mut syncer, &mut scheduler);
        assert!(status.writes.unwrap().fixed_count >= 1);
        assert_eq!(
            travel_of(review),
            [
                leg("to", at(14, 20), at(15, 0)),
                leg("back", at(15, 0), at(15, 20))
            ]
        );

        // 4. The event deleted: its travel goes, the block changed by hand
        // too. The dentist's way back comes instead.
        let href = format!("{personal}{review}.ics");
        client
            .delete(&href, &client.etag(&href).unwrap().unwrap())
            .unwrap();
        run(&mut syncer, &mut scheduler);
        assert_eq!(travel_of(review), []);
        assert_eq!(
            travel_of(dentist),
            [
                leg("to", at(10, 20), at(11, 0)),
                leg("back", at(12, 0), at(12, 40))
            ]
        );

        // Nothing left to do: a further run writes nothing.
        let (status, _) = run(&mut syncer, &mut scheduler);
        let writes = status.writes.unwrap();
        assert_eq!((writes.created, writes.updated, writes.deleted), (0, 0, 0));
    }
}
