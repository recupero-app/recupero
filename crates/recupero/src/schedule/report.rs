//! The plan as `plan.json`, the status and the UI show it.

use super::PLAN_SCHEMA_VERSION;
use std::collections::BTreeMap;

use jiff::Timestamp;
use recupero_caldav::Event;
use recupero_config::api::{BlockView, BusyView, PlanView, TaskView};
use recupero_config::{Instance, NextBlock, PlanStatus};
use recupero_planner::{self as planner, Outcome, Plan};
use serde_json::json;

use crate::blocks::{self, Content};
use crate::units::{UnitKey, leg_name};
use crate::worker::now;

pub(super) fn rfc3339(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub(super) fn outcome_name(outcome: Outcome) -> &'static str {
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
pub(super) fn busy_view(
    events: &[(&str, &Event)],
    blocking: &[(&Event, planner::Busy)],
) -> Vec<BusyView> {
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
pub(super) fn plan_view(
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
