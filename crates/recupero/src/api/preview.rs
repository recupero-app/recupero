//! Previews: the plan for an unsaved configuration, and the temporary
//! calendars that show it in a calendar app.

use std::sync::TryLockError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use recupero_caldav::{BlockEvent, Condition, Error, block_ics};
use recupero_config::api::{
    ApiError, PREVIEW_CALENDAR_MINUTES, PlanView, PreviewCalendar, PreviewRequest,
};
use recupero_config::{Account, Instance, parse};

use super::{Shared, client, error, lock, log_error};
use crate::health::Heartbeat;
use crate::http::Response;
use crate::redact::log;
use crate::schedule::Scheduler;
use crate::sync::Syncer;

pub(super) struct TempCalendar {
    pub(super) id: String,
    pub(super) account: Account,
    pub(super) path: String,
    pub(super) expires: Instant,
}

impl Shared {
    /// Deletes the temporary calendars whose time is up, or all of them.
    pub fn expire_previews(&self, all: bool) {
        // A calendar that could not be deleted stays and is tried again
        // after this.
        const RETRY_AFTER: Duration = Duration::from_mins(10);
        let now = Instant::now();
        let expired: Vec<TempCalendar> = {
            let mut previews = lock(&self.previews);
            let (gone, kept) = previews
                .drain(..)
                .partition(|p: &TempCalendar| all || p.expires <= now);
            *previews = kept;
            gone
        };
        for mut preview in expired {
            if self.delete_calendar(&preview).is_err() {
                preview.expires = now + RETRY_AFTER;
                lock(&self.previews).push(preview);
            }
        }
    }

    pub(super) fn delete_calendar(&self, preview: &TempCalendar) -> Result<(), String> {
        // The client's own error names the secret file: it stays out of the
        // log, which only says that the account cannot be used.
        let Ok(client) = client(&self.agent, &self.secrets_dir, &preview.account) else {
            log!(
                "warning: cannot delete preview calendar {}: its account cannot be used",
                preview.id
            );
            return Err("its account cannot be used".to_owned());
        };
        match client.delete_collection(&preview.path) {
            Ok(()) => {
                log!("preview calendar {} deleted", preview.id);
                Ok(())
            }
            Err(e) => {
                let cause = log_error(&e);
                log!(
                    "warning: cannot delete preview calendar {}: {cause}",
                    preview.id
                );
                Err(cause)
            }
        }
    }

    /// Deletes the preview calendars on the accounts of `instance` that
    /// this worker does not know: those an earlier run left behind when it
    /// was killed or crashed. Runs while no preview does.
    pub fn sweep_previews(&self, instance: &Instance) {
        let _running = lock(&self.preview);
        let known: Vec<String> = lock(&self.previews).iter().map(|p| p.id.clone()).collect();
        let mut deleted = 0;
        for account in &instance.accounts {
            // The worker reports accounts it cannot reach elsewhere.
            let Ok(client) = client(&self.agent, &self.secrets_dir, account) else {
                continue;
            };
            let Ok(calendars) = client.calendars() else {
                continue;
            };
            for calendar in calendars {
                match preview_id(&calendar.href) {
                    Some(id) if !known.iter().any(|k| k == id) => {
                        match client.delete_collection(&calendar.href) {
                            Ok(()) => deleted += 1,
                            Err(e) => log!(
                                "warning: cannot delete a preview calendar left behind: {}",
                                log_error(&e)
                            ),
                        }
                    }
                    _ => {}
                }
            }
        }
        if deleted > 0 {
            log!("{deleted} preview calendar(s) left behind deleted");
        }
    }
}

/// The name of every preview calendar starts with this.
pub(super) const PREVIEW_PREFIX: &str = "recupero-preview-";

/// The id of a preview calendar, from its path.
pub(super) fn preview_id(path: &str) -> Option<&str> {
    let name = path.trim_end_matches('/').rsplit('/').next()?;
    name.strip_prefix(PREVIEW_PREFIX)
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether every account of `instance` is one of `saved`, unchanged, so a
/// preview uses each secret only where the saved configuration does.
pub(super) fn bound_to_saved(
    instance: &Instance,
    saved: Option<&[Account]>,
) -> Result<(), ApiError> {
    for (i, account) in instance.accounts.iter().enumerate() {
        if !saved.is_some_and(|saved| saved.contains(account)) {
            return Err(ApiError {
                error: format!(
                    "account \"{}\" is not saved like this; save it before the preview",
                    account.id()
                ),
                path: Some(format!("/accounts/{i}")),
            });
        }
    }
    Ok(())
}

pub(super) fn describe(error: &Error) -> String {
    match error {
        Error::Status { status: 401, .. } => {
            "the server refused the user name or password (HTTP 401)".to_owned()
        }
        e => e.to_string(),
    }
}

pub(super) fn run_preview(shared: &Shared, request: &PreviewRequest) -> Response {
    // A preview that panicked leaves the lock poisoned, not taken.
    let _running = match shared.preview.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return error(409, "another preview is running"),
    };
    let instance = match parse(request.instance.to_string().as_bytes()) {
        Ok(instance) => instance,
        Err(e) => {
            return Response::json(
                422,
                &ApiError {
                    error: e.message,
                    path: e.path,
                },
            );
        }
    };
    if let Err(e) = bound_to_saved(&instance, shared.saved_accounts().as_deref()) {
        return Response::json(422, &e);
    }
    let heartbeat = Heartbeat::new(Duration::from_hours(1));
    let mut syncer = Syncer::new(&shared.secrets_dir);
    let sync = syncer.run(&instance, &heartbeat);
    let mut scheduler = Scheduler::preview(&shared.secrets_dir, &shared.data_dir);
    let now = Timestamp::now();
    scheduler.poll(&instance, now, &heartbeat);
    scheduler.plan(&instance, &syncer.tasks(), &syncer.unread(), now);
    let Some(mut view) = scheduler.view().cloned() else {
        return error(500, "the preview produced no plan");
    };
    if let Some(e) = sync.error {
        view.errors.insert(0, e);
    }
    if request.calendar {
        view.preview_calendar = Some(preview_calendar(shared, &instance, &view, now));
    }
    Response::json(200, &view)
}

pub(super) fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{:x}{:x}",
        nanos & 0xffff_ffff_ffff,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Writes the planned blocks of `view` into a new calendar on the target
/// calendar's account, if the server can create one.
pub(super) fn preview_calendar(
    shared: &Shared,
    instance: &Instance,
    view: &PlanView,
    now: Timestamp,
) -> PreviewCalendar {
    let id = new_id();
    let fail = |message: String| PreviewCalendar {
        id: id.clone(),
        path: None,
        expires_at: None,
        error: Some(message),
    };
    let Some(target) = instance.target() else {
        return fail("the configuration has no target calendar".to_owned());
    };
    let Some(account) = instance.accounts.iter().find(|a| a.id() == &target.account) else {
        return fail("the target calendar's account is missing".to_owned());
    };
    let client = match client(&shared.agent, &shared.secrets_dir, account) {
        Ok(client) => client,
        Err(e) => return fail(e),
    };
    let home = match client.home() {
        Ok(home) => home,
        Err(e) => return fail(describe(&e)),
    };
    let path = format!("{}/{PREVIEW_PREFIX}{id}/", home.trim_end_matches('/'));
    if let Err(e) = client.make_calendar(&path, "Recupero preview") {
        return fail(match e {
            Error::Status { status, .. } => {
                format!("the server cannot create a calendar (MKCALENDAR: HTTP {status})")
            }
            e => e.to_string(),
        });
    }
    let expires = Instant::now() + Duration::from_mins(u64::from(PREVIEW_CALENDAR_MINUTES));
    lock(&shared.previews).push(TempCalendar {
        id: id.clone(),
        account: account.clone(),
        path: path.clone(),
        expires,
    });
    log!("preview calendar {id} created");

    let mut error = None;
    for (n, block) in view.blocks.iter().enumerate() {
        let (Ok(start), Ok(end)) = (block.start.parse(), block.end.parse()) else {
            continue;
        };
        let uid = format!("{PREVIEW_PREFIX}{id}-{n}");
        let ics = block_ics(&BlockEvent {
            uid: &uid,
            task_uid: &block.task,
            item: block.item.as_deref(),
            travel: block.travel.as_deref(),
            summary: &block.title,
            description: None,
            color: None,
            start,
            end,
            sequence: 0,
            stamp: now,
            hash: "",
        });
        if let Err(e) = client.put(&format!("{path}{uid}.ics"), &ics, Condition::Absent) {
            error = Some(describe(&e));
            break;
        }
    }
    let expires_at = now
        .checked_add(jiff::SignedDuration::from_mins(i64::from(
            PREVIEW_CALENDAR_MINUTES,
        )))
        .unwrap_or(now);
    PreviewCalendar {
        id,
        path: Some(path),
        expires_at: Some(expires_at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()),
        error,
    }
}
