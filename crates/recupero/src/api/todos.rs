//! The to-dos and their blocks: changing the controls of a to-do, resetting
//! it and rescheduling a block.

use std::time::Instant;

use jiff::Timestamp;
use recupero_caldav::{Condition, parse_task, patch_vtodo};
use recupero_config::api::{BlocksDeleted, CONTROL_CHANGES_PER_MINUTE, ControlsChange, TaskBlock};

use super::{Shared, allow, client, error, lock, log_error};
use crate::blocks::{Ledger, LedgerBlock};
use crate::http::{Request, Response};
use crate::redact::log;
use crate::tasks::{Snapshot, as_patch, property_changes};

/// The still encoded `UID` in a path `/tasks/<uid>/controls`.
pub(super) fn controls_path(path: &str) -> Option<&str> {
    path.strip_prefix("/tasks/")?
        .strip_suffix("/controls")
        .filter(|uid| !uid.is_empty() && !uid.contains('/'))
}

/// Changes the controls of the open to-do `uid`, if it still has the
/// `ETag` the request names: reads it fresh, changes only the
/// `X-RECUPERO-*` controls asked for and `LAST-MODIFIED`, and writes it
/// back only if nobody changed it meanwhile.
pub(super) fn change_controls(shared: &Shared, uid: &str, request: &Request) -> Response {
    let Some(if_match) = request.header("if-match") else {
        return error(428, "If-Match with the to-do's ETag is required");
    };
    let change = match serde_json::from_slice::<ControlsChange>(&request.body) {
        Ok(change) => change,
        Err(e) => return error(400, format!("invalid request: {e}")),
    };
    if !allow(&shared.changes, CONTROL_CHANGES_PER_MINUTE, Instant::now()) {
        return error(429, "too many changes; try again in a minute");
    }
    let Some(snapshot) = lock(&shared.tasks).clone() else {
        return error(503, "the worker has not read the task lists yet");
    };
    let Some((source, task)) = snapshot.open(uid) else {
        return error(404, "no such open to-do");
    };
    let changes = match property_changes(&snapshot.instance, &task.controls, &change) {
        Ok(changes) => changes,
        Err(e) => return Response::json(400, &e),
    };
    let Some(account) = snapshot
        .instance
        .task_sources
        .iter()
        .find(|s| s.id.as_str() == source)
        .and_then(|s| {
            snapshot
                .instance
                .accounts
                .iter()
                .find(|a| a.id() == &s.account)
        })
    else {
        return error(404, "no such open to-do");
    };
    let Ok(client) = client(&shared.agent, &shared.secrets_dir, account) else {
        return error(502, "the to-do's account cannot be used");
    };
    let object = match client.get(&task.href) {
        Ok(Some(object)) => object,
        Ok(None) => return error(404, "the to-do is gone"),
        Err(e) => return error(502, format!("cannot read the to-do: {}", log_error(&e))),
    };
    let Some(etag) = object.etag.clone() else {
        return error(
            502,
            "the server sends no ETag, so the to-do cannot be changed safely",
        );
    };
    if etag != if_match {
        return error(409, "the to-do was changed meanwhile; read it again");
    }
    if changes.is_empty() {
        return entry_response(shared, &snapshot, uid);
    }
    let patched = match patch_vtodo(&object.data, &as_patch(&changes), Timestamp::now()) {
        Ok(patched) => patched,
        Err(e) => return error(502, format!("cannot change the to-do: {e}")),
    };
    let new_etag = match client.put(&task.href, &patched, Condition::Matches(&etag)) {
        Ok(Some(etag)) => Some(etag),
        Ok(None) => client.etag(&task.href).ok().flatten(),
        Err(e) if e.is_precondition_failed() => {
            return error(409, "the to-do was changed meanwhile; read it again");
        }
        Err(e) => return error(502, format!("cannot write the to-do: {}", log_error(&e))),
    };
    log!(
        "controls of a to-do changed: {} propert(ies)",
        changes.len()
    );
    let updated = match parse_task(&task.href, new_etag.as_deref(), &patched) {
        Ok(Some(mut updated)) => {
            updated.list_color.clone_from(&task.list_color);
            updated
        }
        _ => return error(502, "cannot read the changed to-do"),
    };
    let snapshot = {
        let mut tasks = lock(&shared.tasks);
        if let Some(current) = tasks.as_mut() {
            current.replace(updated);
        }
        tasks.clone().unwrap_or(snapshot)
    };
    if let Some(wake) = lock(&shared.waker).as_ref() {
        wake();
    }
    entry_response(shared, &snapshot, uid)
}

/// The still encoded `UID` in a path `/tasks/<uid>/reset`.
pub(super) fn reset_path(path: &str) -> Option<&str> {
    path.strip_prefix("/tasks/")?
        .strip_suffix("/reset")
        .filter(|uid| !uid.is_empty() && !uid.contains('/'))
}

/// The blocks of the to-do `uid` in `ledger`, in time order.
pub(super) fn task_blocks(ledger: &Ledger, uid: &str) -> Vec<TaskBlock> {
    let mut blocks: Vec<&LedgerBlock> = ledger.blocks.iter().filter(|b| b.task == uid).collect();
    blocks.sort_by_key(|b| (b.start, b.end));
    blocks
        .into_iter()
        .map(|b| TaskBlock {
            uid: b.uid.clone(),
            item: b.item.clone(),
            travel: b.travel.clone(),
            start: b.start.to_string(),
            end: b.end.to_string(),
            fixed: b.fixed,
        })
        .collect()
}

/// Reschedules one block: deletes it from the target calendar, so that
/// its time is planned anew, as if the user had deleted it there.
pub(super) fn delete_block(shared: &Shared, uid: &str) -> Response {
    let block = lock(&shared.ledger)
        .as_ref()
        .and_then(|l| l.blocks.iter().find(|b| b.uid == uid).cloned());
    let Some(block) = block else {
        return error(404, "no such block");
    };
    match delete_blocks(shared, &[block]) {
        Ok(_) => Response::empty(204),
        Err(response) => response,
    }
}

/// Resets the open to-do `uid`: deletes its blocks that have begun at
/// `now`, so that none of their time counts as done and it is planned
/// anew in full.
pub(super) fn reset_task(shared: &Shared, uid: &str, now: Timestamp) -> Response {
    let open = lock(&shared.tasks)
        .as_ref()
        .is_some_and(|s| s.open(uid).is_some());
    if !open {
        return error(404, "no such open to-do");
    }
    let begun: Vec<LedgerBlock> = lock(&shared.ledger)
        .as_ref()
        .map_or_default(|l| l.begun(uid, now).cloned().collect());
    match delete_blocks(shared, &begun) {
        Ok(deleted) => Response::json(200, &BlocksDeleted { deleted }),
        Err(response) => response,
    }
}

/// Deletes `blocks` from the target calendar, each only if it still has
/// the `ETag` the ledger knows, and tells the worker. Stops at the first
/// that fails; those deleted until then stay deleted.
pub(super) fn delete_blocks(shared: &Shared, blocks: &[LedgerBlock]) -> Result<u32, Response> {
    let Some(instance) = lock(&shared.tasks).as_ref().map(|s| s.instance.clone()) else {
        return Err(error(503, "the worker has not read the task lists yet"));
    };
    if instance.writing.dry_run {
        return Err(error(
            409,
            "writing is off (dry run): Recupero deletes no blocks",
        ));
    }
    if !allow(&shared.changes, CONTROL_CHANGES_PER_MINUTE, Instant::now()) {
        return Err(error(429, "too many changes; try again in a minute"));
    }
    let Some(account) = instance
        .target()
        .and_then(|t| instance.accounts.iter().find(|a| a.id() == &t.account))
    else {
        return Err(error(409, "no target calendar is configured"));
    };
    let Ok(client) = client(&shared.agent, &shared.secrets_dir, account) else {
        return Err(error(502, "the target calendar's account cannot be used"));
    };
    let mut deleted = 0;
    let mut outcome = Ok(());
    for block in blocks {
        let Some(etag) = &block.etag else {
            outcome = Err(error(
                409,
                "the block has no ETag, so it cannot be deleted safely; delete it in the calendar",
            ));
            break;
        };
        match client.delete(&block.href, etag) {
            Ok(()) => {
                lock(&shared.gone).insert(block.href.clone());
                deleted += 1;
            }
            Err(e) if e.is_precondition_failed() => {
                outcome = Err(error(409, "the block was changed meanwhile; read it again"));
                break;
            }
            Err(e) => {
                outcome = Err(error(
                    502,
                    format!("cannot delete the block: {}", log_error(&e)),
                ));
                break;
            }
        }
    }
    if deleted > 0 {
        log!("{deleted} block(s) deleted on request, to be planned anew");
        if let Some(wake) = lock(&shared.waker).as_ref() {
            wake();
        }
    }
    outcome.map(|()| deleted)
}

pub(super) fn entry_response(shared: &Shared, snapshot: &Snapshot, uid: &str) -> Response {
    match snapshot.entry(uid) {
        Some(mut entry) => {
            if let Some(ledger) = lock(&shared.ledger).as_ref() {
                entry.blocks = task_blocks(ledger, uid);
            }
            Response::json(200, &entry)
        }
        None => error(404, "no such open to-do"),
    }
}
