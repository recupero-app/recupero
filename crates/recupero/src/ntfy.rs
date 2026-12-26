//! Push notifications through ntfy (`notifications.ntfy`).
//!
//! The worker tells the [`Notifier`] what it found: the plan, the errors of
//! a check, and the time. The notifier sends a message when something
//! starts, not on every run: a new conflict, a task newly put off, an error
//! that persists or is over, a block about to start. What it has told is
//! kept in `notifications.json` in the data directory, so a restart sends
//! nothing twice. Messages are sent in the background, so a slow or absent
//! ntfy server holds up no planning; one that fails is logged and dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use recupero_caldav::Agent;
use recupero_config::api::PlanView;
use recupero_config::{ConflictReason, Instance, Ntfy, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::redact::log;
use crate::text;

/// File name of the notifier's memory inside the data directory.
const STATE_FILE_NAME: &str = "notifications.json";
/// Messages waiting to be sent at most; more are dropped.
const QUEUE: usize = 32;
/// Titles listed in one message at most.
const MAX_TITLES: usize = 5;
/// Characters of an error message sent at most.
const MAX_ERROR_CHARS: usize = 300;

/// What failed, for the error notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Failure {
    /// Reading the task lists.
    TaskLists,
    /// Reading the calendars.
    Calendars,
    /// Writing the blocks to the target calendar.
    Writing,
}

impl Failure {
    fn key(self) -> &'static str {
        match self {
            Self::TaskLists => "task_lists",
            Self::Calendars => "calendars",
            Self::Writing => "writing",
        }
    }

    /// Checks in a row that must fail before it is told. Reads are checked
    /// every few seconds and a single failed one is usually a hiccup;
    /// writing is checked once per plan.
    fn threshold(self) -> u32 {
        match self {
            Self::TaskLists | Self::Calendars => 2,
            Self::Writing => 1,
        }
    }
}

/// One message to ntfy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub title: String,
    pub body: String,
    /// ntfy's priority, 1 to 5.
    pub priority: u8,
    /// ntfy tag; an emoji short code shows as an icon.
    pub tag: &'static str,
}

/// What has been told, so that it is told once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    /// The conflicts of the last plan: task UID and reason.
    #[serde(default)]
    conflicts: BTreeSet<(String, ConflictReason)>,
    /// The tasks put off in the last plan: task UID and checklist item.
    #[serde(default)]
    deferred: BTreeSet<(String, Option<String>)>,
    /// The failures an error message was sent for.
    #[serde(default)]
    failing: BTreeSet<String>,
    /// The blocks a reminder was sent for: task, item and start.
    #[serde(default)]
    reminded: BTreeSet<(String, Option<String>, String)>,
}

pub struct Notifier {
    secrets_dir: PathBuf,
    state_path: PathBuf,
    state: Option<State>,
    /// Failed checks in a row, per failure.
    failures: BTreeMap<Failure, u32>,
    outbox: Option<SyncSender<Job>>,
}

impl Notifier {
    pub fn new(secrets_dir: &Path, data_dir: &Path) -> Self {
        Self {
            secrets_dir: secrets_dir.to_owned(),
            state_path: data_dir.join(STATE_FILE_NAME),
            state: None,
            failures: BTreeMap::new(),
            outbox: None,
        }
    }

    /// After a plan: tells of new conflicts, tasks newly put off, and of
    /// writing that failed (`write_error`) or works again.
    pub fn planned(
        &mut self,
        instance: &Instance,
        view: Option<&PlanView>,
        write_error: Option<&str>,
    ) {
        let Some(ntfy) = instance.notifications.active_ntfy() else {
            return;
        };
        if let Some(view) = view {
            let messages = plan_messages(ntfy, self.state(), view);
            self.finish(ntfy, messages);
        }
        self.checked(instance, Failure::Writing, write_error);
    }

    /// After a check of the task lists and calendars: the errors of each,
    /// `None` if it worked.
    pub fn read(&mut self, instance: &Instance, tasks: Option<&str>, calendars: Option<&str>) {
        self.checked(instance, Failure::TaskLists, tasks);
        self.checked(instance, Failure::Calendars, calendars);
    }

    /// How long to wait: `wait`, or less if a reminder is due sooner.
    /// Sends the reminders due now.
    pub fn wait(
        &mut self,
        instance: Option<&Instance>,
        view: Option<&PlanView>,
        wait: Duration,
    ) -> Duration {
        let now = Timestamp::now();
        match instance.and_then(|i| self.remind(i, view, now)) {
            Some(at) => wait.min(Duration::try_from(at.duration_since(now)).unwrap_or_default()),
            None => wait,
        }
    }

    /// After a check: `error` is what failed, `None` if it worked.
    fn checked(&mut self, instance: &Instance, failure: Failure, error: Option<&str>) {
        let Some(ntfy) = instance.notifications.active_ntfy() else {
            return;
        };
        let count = self.failures.entry(failure).or_default();
        *count = if error.is_some() {
            count.saturating_add(1)
        } else {
            0
        };
        let count = *count;
        let messages = failure_messages(ntfy, self.state(), failure, error, count);
        self.finish(ntfy, messages);
    }

    /// Reminds of blocks about to start. Returns when the next reminder is
    /// due, to wake up for it.
    fn remind(
        &mut self,
        instance: &Instance,
        view: Option<&PlanView>,
        now: Timestamp,
    ) -> Option<Timestamp> {
        let ntfy = instance.notifications.active_ntfy()?;
        let view = view?;
        let (messages, next) = reminders(ntfy, self.state(), view, now);
        self.finish(ntfy, messages);
        next
    }

    fn state(&mut self) -> &mut State {
        self.state.get_or_insert_with(|| {
            fs::read(&self.state_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default()
        })
    }

    /// Saves the state if it changed and sends the messages.
    fn finish(&mut self, ntfy: &Ntfy, messages: Vec<Message>) {
        self.save();
        if messages.is_empty() {
            return;
        }
        let token = match ntfy.token.as_ref().map(|s| s.resolve(&self.secrets_dir)) {
            None => None,
            Some(Ok(token)) => Some(token),
            Some(Err(_)) => {
                // The name is in status.json (config.missing_secrets).
                log!("warning: ntfy: cannot read the token file; nothing sent");
                return;
            }
        };
        let outbox = self.outbox.get_or_insert_with(start_sender);
        for message in messages {
            let job = Job {
                url: publish_url(&ntfy.url),
                token: token.clone(),
                body: payload(&ntfy.topic, &message),
            };
            match outbox.try_send(job) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    log!("warning: ntfy: too many messages waiting; one dropped");
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.outbox = None;
                    log!("warning: ntfy: sender stopped; message dropped");
                    return;
                }
            }
        }
    }

    fn save(&self) {
        let Some(state) = &self.state else {
            return;
        };
        let current: Option<State> = fs::read(&self.state_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        if current.as_ref() == Some(state) {
            return;
        }
        let mut json = serde_json::to_vec(state).expect("the state serialises to JSON");
        json.push(b'\n');
        if let Err(error) = write_atomic(&self.state_path, &json) {
            log!(
                "warning: cannot write {}: {error}",
                self.state_path.display()
            );
        }
    }
}

/// The URL to publish JSON messages to: the server's root.
fn publish_url(base: &str) -> String {
    format!("{}/", base.trim_end_matches('/'))
}

/// A message in ntfy's JSON form.
fn payload(topic: &str, message: &Message) -> String {
    json!({
        "topic": topic,
        "title": message.title,
        "message": message.body,
        "priority": message.priority,
        "tags": [message.tag],
    })
    .to_string()
}

struct Job {
    url: String,
    token: Option<String>,
    body: String,
}

fn start_sender() -> SyncSender<Job> {
    let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE);
    let spawned = thread::Builder::new().name("ntfy".into()).spawn(move || {
        let agent = recupero_caldav::agent();
        for job in rx {
            if let Err(error) = send(&agent, &job.url, job.token.as_deref(), &job.body) {
                log!("warning: ntfy: {error}");
            }
        }
    });
    if let Err(error) = spawned {
        log!("warning: ntfy: cannot start the sender: {error}");
    }
    tx
}

/// Publishes one message.
fn send(agent: &Agent, url: &str, token: Option<&str>, body: &str) -> Result<(), String> {
    let mut request = agent
        .post(url)
        .header("Content-Type", "application/json")
        .config()
        .timeout_global(Some(Duration::from_secs(15)))
        .build();
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = request
        .send(body)
        .map_err(|e| format!("cannot reach the server: {e}"))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("the server answered HTTP {status}"))
    }
}

/// The title of a task in the plan, if titles are on.
fn task_title(view: &PlanView, task: &str, item: Option<&str>) -> String {
    view.tasks
        .iter()
        .find(|t| t.task == task && t.item.as_deref() == item)
        .or_else(|| view.tasks.iter().find(|t| t.task == task))
        .map(|t| t.title.trim())
        .filter(|t| !t.is_empty())
        .unwrap_or(text::UNTITLED)
        .to_owned()
}

/// One line per title, at most [`MAX_TITLES`].
fn title_list(titles: &[String]) -> String {
    let mut lines: Vec<String> = titles
        .iter()
        .take(MAX_TITLES)
        .map(|t| format!("• {t}"))
        .collect();
    if titles.len() > MAX_TITLES {
        lines.push(text::notify_more(titles.len() - MAX_TITLES));
    }
    lines.join("\n")
}

fn plan_messages(ntfy: &Ntfy, state: &mut State, view: &PlanView) -> Vec<Message> {
    let events = &ntfy.events;
    let priority = ntfy.priority.level();
    let titles = |keys: &[(&str, Option<&str>)]| -> Vec<String> {
        keys.iter()
            .map(|(task, item)| task_title(view, task, *item))
            .collect()
    };
    let mut out = Vec::new();

    let conflicts: BTreeSet<(String, ConflictReason)> = view
        .conflicts
        .iter()
        .map(|c| (c.uid.clone(), c.reason))
        .collect();
    let new: Vec<&(String, ConflictReason)> = conflicts.difference(&state.conflicts).collect();
    for (reason, on) in [
        (Some(ConflictReason::NoTime), events.no_time),
        (Some(ConflictReason::Late), events.late),
        (None, events.other_conflicts),
    ] {
        let matching: Vec<&(String, ConflictReason)> = new
            .iter()
            .copied()
            .filter(|(_, r)| match reason {
                Some(reason) => *r == reason,
                None => !matches!(r, ConflictReason::NoTime | ConflictReason::Late),
            })
            .collect();
        if !on || matching.is_empty() {
            continue;
        }
        let body = if ntfy.include_titles {
            let lines: Vec<String> = matching
                .iter()
                .map(|(uid, r)| {
                    let title = task_title(view, uid, None);
                    if reason.is_some() {
                        title
                    } else {
                        format!("{title} ({})", text::notify_reason(*r))
                    }
                })
                .collect();
            title_list(&lines)
        } else {
            text::notify_conflict_count(reason, matching.len())
        };
        out.push(Message {
            title: text::notify_conflict_title(reason, matching.len()),
            body,
            priority,
            tag: "warning",
        });
    }
    state.conflicts = conflicts;

    let deferred: BTreeSet<(String, Option<String>)> = view
        .tasks
        .iter()
        .filter(|t| t.outcome == "deferred")
        .map(|t| (t.task.clone(), t.item.clone()))
        .collect();
    let new: Vec<(&str, Option<&str>)> = deferred
        .difference(&state.deferred)
        .map(|(task, item)| (task.as_str(), item.as_deref()))
        .collect();
    if events.deferred && !new.is_empty() {
        out.push(Message {
            title: text::notify_deferred_title(new.len()),
            body: if ntfy.include_titles {
                title_list(&titles(&new))
            } else {
                text::notify_deferred_count(new.len())
            },
            priority,
            tag: "zzz",
        });
    }
    state.deferred = deferred;
    out
}

fn failure_messages(
    ntfy: &Ntfy,
    state: &mut State,
    failure: Failure,
    error: Option<&str>,
    count: u32,
) -> Vec<Message> {
    let key = failure.key();
    if !ntfy.events.errors {
        state.failing.remove(key);
        return Vec::new();
    }
    let priority = ntfy.priority.level();
    match error {
        Some(error) if count >= failure.threshold() && !state.failing.contains(key) => {
            state.failing.insert(key.to_owned());
            // Masked before it is cut short, so no half path is left.
            let error = crate::redact::text(error);
            let mut body: String = error.chars().take(MAX_ERROR_CHARS).collect();
            if error.chars().count() > MAX_ERROR_CHARS {
                body.push('…');
            }
            vec![Message {
                title: text::notify_failure(failure),
                body,
                priority: (priority + 1).min(5),
                tag: "rotating_light",
            }]
        }
        None if state.failing.remove(key) => vec![Message {
            title: text::notify_recovered(failure),
            body: text::notify_recovered_body(failure),
            priority,
            tag: "white_check_mark",
        }],
        _ => Vec::new(),
    }
}

fn reminders(
    ntfy: &Ntfy,
    state: &mut State,
    view: &PlanView,
    now: Timestamp,
) -> (Vec<Message>, Option<Timestamp>) {
    let start_of = |start: &str| start.parse::<Timestamp>().ok();
    state
        .reminded
        .retain(|(_, _, start)| start_of(start).is_some_and(|s| s > now));
    if !ntfy.events.block_soon {
        state.reminded.clear();
        return (Vec::new(), None);
    }
    let lead = SignedDuration::from_mins(i64::from(ntfy.events.block_soon_minutes));
    let tz = TimeZone::get(&view.timezone).unwrap_or(TimeZone::UTC);
    let mut out = Vec::new();
    let mut next: Option<Timestamp> = None;
    for block in &view.blocks {
        let Some(start) = start_of(&block.start).filter(|s| *s > now) else {
            continue;
        };
        let at = start.checked_sub(lead).unwrap_or(start);
        if at > now {
            next = Some(next.map_or(at, |n| n.min(at)));
            continue;
        }
        let key = (block.task.clone(), block.item.clone(), block.start.clone());
        if !state.reminded.insert(key) {
            continue;
        }
        let minutes = (start.duration_since(now).as_secs() + 59) / 60;
        let clock = tz.to_datetime(start).strftime("%H:%M").to_string();
        let title = block.title.trim();
        out.push(Message {
            title: if ntfy.include_titles && !title.is_empty() {
                title.to_owned()
            } else {
                text::notify_block_title(block.travel.is_some())
            },
            body: text::notify_block_body(&clock, minutes),
            priority: ntfy.priority.level(),
            tag: "alarm_clock",
        });
    }
    (out, next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use recupero_caldav::test_server::{Reply, TestServer};
    use recupero_config::api::{BlockView, TaskView};
    use recupero_config::{Conflict, NtfyEvents, SecretRef, parse};

    fn ntfy() -> Ntfy {
        Ntfy {
            enabled: true,
            url: "http://ntfy:80".to_owned(),
            topic: "recupero".to_owned(),
            token: None,
            priority: recupero_config::NtfyPriority::Default,
            include_titles: true,
            events: NtfyEvents::default(),
        }
    }

    fn task(uid: &str, title: &str, outcome: &str) -> TaskView {
        TaskView {
            task: uid.to_owned(),
            item: None,
            title: title.to_owned(),
            outcome: outcome.to_owned(),
            overdue: false,
            planned_minutes: 0,
            finish: None,
        }
    }

    fn conflict(uid: &str, reason: ConflictReason) -> Conflict {
        Conflict {
            uid: uid.to_owned(),
            reason,
        }
    }

    fn block(uid: &str, title: &str, start: &str) -> BlockView {
        BlockView {
            task: uid.to_owned(),
            item: None,
            title: title.to_owned(),
            travel: None,
            context: "work".to_owned(),
            start: start.to_owned(),
            end: start.to_owned(),
        }
    }

    fn view(tasks: Vec<TaskView>, conflicts: Vec<Conflict>) -> PlanView {
        PlanView {
            timezone: "Europe/Berlin".to_owned(),
            tasks,
            conflicts,
            ..PlanView::default()
        }
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn a_new_conflict_is_told_once() {
        let mut state = State::default();
        let plan = view(
            vec![task("a", "Tax return", "no_time")],
            vec![conflict("a", ConflictReason::NoTime)],
        );

        let first = plan_messages(&ntfy(), &mut state, &plan);
        let second = plan_messages(&ntfy(), &mut state, &plan);

        assert_eq!(first.len(), 1);
        assert_eq!(first[0].title, "No time for a task");
        assert_eq!(first[0].body, "• Tax return");
        assert_eq!(second, Vec::<Message>::new());
    }

    #[test]
    fn a_conflict_that_returns_is_told_again() {
        let mut state = State::default();
        let with = view(
            vec![task("a", "Tax return", "late")],
            vec![conflict("a", ConflictReason::Late)],
        );
        let without = view(vec![task("a", "Tax return", "scheduled")], vec![]);

        plan_messages(&ntfy(), &mut state, &with);
        plan_messages(&ntfy(), &mut state, &without);
        let again = plan_messages(&ntfy(), &mut state, &with);

        assert_eq!(again.len(), 1);
        assert_eq!(again[0].title, "A task will be late");
    }

    #[test]
    fn new_conflicts_of_a_kind_go_into_one_message() {
        let mut state = State::default();
        let tasks: Vec<TaskView> = (0..7)
            .map(|i| task(&format!("t{i}"), &format!("Task {i}"), "no_time"))
            .collect();
        let conflicts = (0..7)
            .map(|i| conflict(&format!("t{i}"), ConflictReason::NoTime))
            .collect();

        let messages = plan_messages(&ntfy(), &mut state, &view(tasks, conflicts));

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].title, "No time for 7 tasks");
        assert_eq!(messages[0].body.lines().count(), 6);
        assert!(messages[0].body.ends_with("and 2 more"));
    }

    #[test]
    fn switched_off_events_are_not_told_but_remembered() {
        let mut state = State::default();
        let mut config = ntfy();
        config.events.no_time = false;
        let plan = view(
            vec![task("a", "Tax return", "no_time")],
            vec![conflict("a", ConflictReason::NoTime)],
        );

        assert_eq!(
            plan_messages(&config, &mut state, &plan),
            Vec::<Message>::new()
        );
        assert_eq!(
            plan_messages(&ntfy(), &mut state, &plan),
            Vec::<Message>::new()
        );
    }

    #[test]
    fn other_conflicts_are_off_by_default_and_name_their_reason() {
        let mut state = State::default();
        let plan = view(
            vec![task("a", "Call Sam", "scheduled")],
            vec![conflict("a", ConflictReason::PinnedOverlap)],
        );
        assert_eq!(
            plan_messages(&ntfy(), &mut state, &plan),
            Vec::<Message>::new()
        );

        let mut config = ntfy();
        config.events.other_conflicts = true;
        let mut state = State::default();
        let messages = plan_messages(&config, &mut state, &plan);

        assert_eq!(messages[0].title, "A conflict in the plan");
        assert_eq!(
            messages[0].body,
            "• Call Sam (a block moved by hand overlaps a busy time)"
        );
    }

    #[test]
    fn without_titles_only_the_kind_is_told() {
        let mut state = State::default();
        let mut config = ntfy();
        config.include_titles = false;
        config.events.deferred = true;
        let plan = view(
            vec![
                task("a", "Secret", "no_time"),
                task("b", "Private", "deferred"),
            ],
            vec![conflict("a", ConflictReason::NoTime)],
        );

        let messages = plan_messages(&config, &mut state, &plan);

        assert_eq!(messages.len(), 2);
        assert!(
            messages
                .iter()
                .all(|m| !m.body.contains("Secret") && !m.body.contains("Private")),
            "{messages:?}"
        );
        assert_eq!(messages[1].title, "A task put off");
    }

    #[test]
    fn deferred_tasks_are_told_when_switched_on() {
        let mut state = State::default();
        let plan = view(vec![task("b", "Sort photos", "deferred")], vec![]);
        assert_eq!(
            plan_messages(&ntfy(), &mut state, &plan),
            Vec::<Message>::new()
        );

        let mut config = ntfy();
        config.events.deferred = true;
        let mut state = State::default();
        let messages = plan_messages(&config, &mut state, &plan);

        assert_eq!(messages[0].body, "• Sort photos");
        assert_eq!(messages[0].tag, "zzz");
    }

    #[test]
    fn a_read_error_is_told_after_two_failed_checks_and_when_it_is_over() {
        let mut state = State::default();
        let config = ntfy();
        let error = Some("calendar \"work\": HTTP 503");

        let one = failure_messages(&config, &mut state, Failure::Calendars, error, 1);
        let two = failure_messages(&config, &mut state, Failure::Calendars, error, 2);
        let three = failure_messages(&config, &mut state, Failure::Calendars, error, 3);
        let over = failure_messages(&config, &mut state, Failure::Calendars, None, 0);
        let still = failure_messages(&config, &mut state, Failure::Calendars, None, 0);

        assert!(one.is_empty() && three.is_empty() && still.is_empty());
        assert_eq!(two[0].title, "Recupero cannot read the calendars");
        assert_eq!(two[0].body, "calendar \"work\": HTTP 503");
        assert_eq!(two[0].priority, 4);
        assert_eq!(over[0].title, "Calendars can be read again");
    }

    #[test]
    fn a_write_error_is_told_at_once_and_cut_short() {
        let mut state = State::default();
        let long = "x".repeat(1000);

        let messages = failure_messages(&ntfy(), &mut state, Failure::Writing, Some(&long), 1);

        assert_eq!(messages[0].body.chars().count(), MAX_ERROR_CHARS + 1);
    }

    #[test]
    fn errors_switched_off_send_nothing() {
        let mut state = State::default();
        let mut config = ntfy();
        config.events.errors = false;

        let messages = failure_messages(&config, &mut state, Failure::TaskLists, Some("down"), 5);

        assert_eq!(messages, Vec::<Message>::new());
    }

    #[test]
    fn a_block_is_reminded_once_within_the_lead_time() {
        let mut state = State::default();
        let mut config = ntfy();
        config.events.block_soon = true;
        let plan = PlanView {
            timezone: "Europe/Berlin".to_owned(),
            blocks: vec![
                block("a", "Write report", "2026-12-15T13:30:00Z"),
                block("b", "Read mail", "2026-12-15T15:00:00Z"),
            ],
            ..PlanView::default()
        };

        let (early, next) = reminders(&config, &mut state, &plan, ts("2026-12-15T13:00:00Z"));
        let (due, _) = reminders(&config, &mut state, &plan, ts("2026-12-15T13:26:00Z"));
        let (again, _) = reminders(&config, &mut state, &plan, ts("2026-12-15T13:27:00Z"));

        assert_eq!(early, Vec::<Message>::new());
        assert_eq!(next, Some(ts("2026-12-15T13:25:00Z")));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].title, "Write report");
        assert_eq!(due[0].body, "Starts at 14:30, in 4 minutes.");
        assert_eq!(again, Vec::<Message>::new());
    }

    #[test]
    fn reminders_forget_blocks_that_have_started() {
        let mut state = State::default();
        let mut config = ntfy();
        config.events.block_soon = true;
        let plan = PlanView {
            blocks: vec![block("a", "Write report", "2026-12-15T13:30:00Z")],
            ..PlanView::default()
        };

        reminders(&config, &mut state, &plan, ts("2026-12-15T13:28:00Z"));
        reminders(&config, &mut state, &plan, ts("2026-12-15T13:31:00Z"));

        assert!(state.reminded.is_empty());
    }

    #[test]
    fn reminders_are_off_by_default() {
        let mut state = State::default();
        let plan = PlanView {
            blocks: vec![block("a", "Write report", "2026-12-15T13:30:00Z")],
            ..PlanView::default()
        };

        let (messages, next) = reminders(&ntfy(), &mut state, &plan, ts("2026-12-15T13:28:00Z"));

        assert!(messages.is_empty() && next.is_none());
    }

    #[test]
    fn the_payload_is_ntfy_json() {
        let message = Message {
            title: "Größe".to_owned(),
            body: "• a\n• b".to_owned(),
            priority: 3,
            tag: "warning",
        };

        let value: serde_json::Value =
            serde_json::from_str(&payload("recupero", &message)).unwrap();

        assert_eq!(
            value,
            json!({"topic": "recupero", "title": "Größe", "message": "• a\n• b", "priority": 3, "tags": ["warning"]})
        );
        assert_eq!(publish_url("http://ntfy:80/"), "http://ntfy:80/");
        assert_eq!(
            publish_url("https://example.test/ntfy"),
            "https://example.test/ntfy/"
        );
    }

    #[test]
    fn send_posts_to_the_server_with_the_token() {
        let server = TestServer::start(|_| Reply::status(200));
        let agent = recupero_caldav::agent();

        send(&agent, &publish_url(&server.url()), Some("tk_test"), "{}").unwrap();

        let seen = server.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/");
        assert_eq!(seen[0].authorization.as_deref(), Some("Bearer tk_test"));
        assert_eq!(seen[0].body, "{}");
    }

    #[test]
    fn send_reports_a_refusal() {
        let server = TestServer::start(|_| Reply::status(403));
        let agent = recupero_caldav::agent();

        let error = send(&agent, &publish_url(&server.url()), None, "{}").unwrap_err();

        assert_eq!(error, "the server answered HTTP 403");
        assert_eq!(server.seen()[0].authorization, None);
    }

    fn instance(url: &str, token: Option<&str>) -> Instance {
        let token = token.map_or_else(String::new, |t| {
            format!(r#", "token": {{"secret_file": "{t}"}}"#)
        });
        parse(
            format!(
                r#"{{"schema_version": 4, "timezone": "UTC", "notifications": {{"ntfy": {{"enabled": true, "url": "{url}", "topic": "recupero"{token}}}}}}}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    fn wait_for(server: &TestServer, count: usize) -> Vec<recupero_caldav::test_server::Seen> {
        for _ in 0..200 {
            let seen = server.seen();
            if seen.len() >= count {
                return seen;
            }
            thread::sleep(Duration::from_millis(10));
        }
        server.seen()
    }

    #[test]
    fn the_notifier_sends_in_the_background_and_remembers_across_restarts() {
        let server = TestServer::start(|_| Reply::status(200));
        let secrets = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        fs::write(secrets.path().join("ntfy-token"), "tk_file\n").unwrap();
        let config = instance(&server.url(), Some("ntfy-token"));
        let plan = view(
            vec![task("a", "Tax return", "no_time")],
            vec![conflict("a", ConflictReason::NoTime)],
        );

        Notifier::new(secrets.path(), data.path()).planned(&config, Some(&plan), None);
        let seen = wait_for(&server, 1);
        Notifier::new(secrets.path(), data.path()).planned(&config, Some(&plan), None);
        thread::sleep(Duration::from_millis(100));

        assert_eq!(server.seen().len(), 1);
        assert_eq!(seen[0].authorization.as_deref(), Some("Bearer tk_file"));
        let body: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(body["topic"], "recupero");
        assert_eq!(body["message"], "• Tax return");
        assert!(data.path().join(STATE_FILE_NAME).is_file());
    }

    #[test]
    fn the_notifier_does_nothing_when_off() {
        let server = TestServer::start(|_| Reply::status(200));
        let dir = tempfile::tempdir().unwrap();
        let mut config = instance(&server.url(), None);
        config.notifications.ntfy.as_mut().unwrap().enabled = false;
        let mut notifier = Notifier::new(dir.path(), dir.path());

        notifier.planned(
            &config,
            Some(&view(vec![], vec![conflict("a", ConflictReason::NoTime)])),
            None,
        );
        notifier.checked(&config, Failure::Writing, Some("down"));

        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            server.seen(),
            Vec::<recupero_caldav::test_server::Seen>::new()
        );
        assert!(!dir.path().join(STATE_FILE_NAME).exists());
    }

    #[test]
    fn a_missing_token_file_sends_nothing() {
        let server = TestServer::start(|_| Reply::status(200));
        let dir = tempfile::tempdir().unwrap();
        let config = instance(&server.url(), Some("absent"));
        let mut notifier = Notifier::new(dir.path(), dir.path());

        notifier.checked(&config, Failure::Writing, Some("down"));

        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            server.seen(),
            Vec::<recupero_caldav::test_server::Seen>::new()
        );
        assert!(config.secrets().any(|s| s
            == &SecretRef {
                secret_file: "absent".to_owned()
            }));
    }
}
