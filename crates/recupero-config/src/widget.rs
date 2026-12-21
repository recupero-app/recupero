//! The summary for dashboard widgets (`GET /api/widget` of recupero-web),
//! made from the worker's status and plan. It is read-only and flat enough
//! for a generic JSON widget, such as Homepage's `customapi`: times are
//! RFC 3339 (UTC), durations whole seconds.

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::api::{BlockView, PlanView};
use crate::shown_version;

/// The part of the worker's status the summary needs; everything else is
/// left unread, so that a newer worker's status still reads.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StatusPart {
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub worker: Option<WorkerPart>,
    #[serde(default)]
    pub config: Option<ConfigPart>,
    #[serde(default)]
    pub sync: Option<SyncPart>,
    #[serde(default)]
    pub plan: Option<PlanPart>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorkerPart {
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConfigPart {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub missing_secrets: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SyncPart {
    #[serde(default)]
    pub last_sync_at: Option<String>,
    #[serde(default)]
    pub open_task_count: Option<u32>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PlanPart {
    #[serde(default)]
    pub scheduled_task_count: Option<u32>,
    #[serde(default)]
    pub conflict_count: Option<u32>,
    #[serde(default)]
    pub deferred_task_count: Option<u32>,
    #[serde(default)]
    pub overdue_task_count: Option<u32>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub writes: Option<WritesPart>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WritesPart {
    #[serde(default)]
    pub error: Option<String>,
}

/// What a widget shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Widget {
    /// `ok`; `attention` when the configuration, a secret, reading or
    /// writing has a problem (the status page tells which); `starting`
    /// while the worker has not reported yet.
    pub state: String,
    /// The worker's version.
    pub version: Option<String>,
    /// When the worker last confirmed its status.
    pub updated_at: Option<String>,
    /// When the shown plan was made.
    pub planned_at: Option<String>,
    /// When the task lists and calendars were last read.
    pub last_sync_at: Option<String>,
    /// The block that runs now or starts next.
    pub next_block: Option<WidgetBlock>,
    pub today: Today,
    pub open_tasks: Option<u32>,
    pub scheduled_tasks: Option<u32>,
    pub deferred_tasks: Option<u32>,
    pub overdue_tasks: Option<u32>,
    pub conflicts: Option<u32>,
}

/// The blocks of the current day, in the configuration's time zone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Today {
    /// Blocks for tasks that lie (partly) in today; travel not counted.
    pub block_count: u32,
    /// Their time within today.
    pub planned_seconds: i64,
    /// Of that, the time still ahead.
    pub remaining_seconds: i64,
    /// Every block of today, travel included, by start.
    pub blocks: Vec<WidgetBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetBlock {
    /// Title of the task; `null` when titles are not shown.
    pub title: Option<String>,
    pub start: String,
    pub end: String,
    /// `to` or `back` for travel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel: Option<String>,
}

/// A block of the plan with its times read.
struct Timed<'a> {
    view: &'a BlockView,
    start: Timestamp,
    end: Timestamp,
}

fn timed(view: &BlockView) -> Option<Timed<'_>> {
    Some(Timed {
        view,
        start: view.start.parse().ok()?,
        end: view.end.parse().ok()?,
    })
}

fn rfc3339(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `text`, if it is a valid time, normalised to RFC 3339 (UTC).
fn time(text: Option<&str>) -> Option<String> {
    text?.parse().ok().map(rfc3339)
}

impl Timed<'_> {
    fn shown(&self, titles: bool) -> WidgetBlock {
        WidgetBlock {
            title: titles.then(|| self.view.title.clone()),
            start: rfc3339(self.start),
            end: rfc3339(self.end),
            travel: self.view.travel.clone(),
        }
    }
}

/// Start and end of the day of `now` in `tz`.
fn day_of(now: Timestamp, tz: &TimeZone) -> Option<(Timestamp, Timestamp)> {
    let date = tz.to_datetime(now).date();
    let start = tz.to_timestamp(date.to_datetime(Time::midnight())).ok()?;
    let end = tz
        .to_timestamp(date.tomorrow().ok()?.to_datetime(Time::midnight()))
        .ok()?;
    Some((start, end))
}

/// Seconds of `[start, end)` that lie within `[from, to)`.
fn overlap(start: Timestamp, end: Timestamp, from: Timestamp, to: Timestamp) -> i64 {
    let (a, b) = (start.max(from), end.min(to));
    if b > a { (b - a).as_secs() } else { 0 }
}

/// The summary at `now` from the worker's status and plan, either of which
/// may be unknown yet. Without `titles`, no task title is given.
#[must_use]
pub fn summarize(
    status: Option<&StatusPart>,
    plan: Option<&PlanView>,
    now: Timestamp,
    titles: bool,
) -> Widget {
    let mut blocks: Vec<Timed<'_>> =
        plan.map_or_default(|p| p.blocks.iter().filter_map(timed).collect());
    blocks.sort_by_key(|b| (b.start, b.end));

    let next_block = blocks.iter().find(|b| b.end > now).map(|b| b.shown(titles));

    let tz = plan
        .and_then(|p| TimeZone::get(&p.timezone).ok())
        .unwrap_or(TimeZone::UTC);
    let mut today = Today::default();
    if let Some((from, to)) = day_of(now, &tz) {
        for block in blocks.iter().filter(|b| b.start < to && b.end > from) {
            today.blocks.push(block.shown(titles));
            if block.view.travel.is_none() {
                today.block_count += 1;
                today.planned_seconds += overlap(block.start, block.end, from, to);
                today.remaining_seconds += overlap(block.start, block.end, now.max(from), to);
            }
        }
    }

    let config = status.and_then(|s| s.config.as_ref());
    let sync = status.and_then(|s| s.sync.as_ref());
    let plan_status = status.and_then(|s| s.plan.as_ref());
    let attention = config
        .is_some_and(|c| c.state.as_deref() != Some("ok") || !c.missing_secrets.is_empty())
        || sync.is_some_and(|s| s.error.is_some())
        || plan_status.is_some_and(|p| {
            p.error.is_some() || p.writes.as_ref().is_some_and(|w| w.error.is_some())
        })
        || plan.is_some_and(|p| !p.errors.is_empty());
    let state = match (status, attention) {
        (None, _) => "starting",
        (Some(_), true) => "attention",
        (Some(_), false) => "ok",
    };

    Widget {
        state: state.to_owned(),
        version: status
            .and_then(|s| s.worker.as_ref()?.version.as_deref())
            .and_then(shown_version)
            .map(str::to_owned),
        updated_at: time(status.and_then(|s| s.updated_at.as_deref())),
        planned_at: time(plan.map(|p| p.planned_at.as_str())),
        last_sync_at: time(sync.and_then(|s| s.last_sync_at.as_deref())),
        next_block,
        today,
        open_tasks: sync.and_then(|s| s.open_task_count),
        scheduled_tasks: plan_status.and_then(|p| p.scheduled_task_count),
        deferred_tasks: plan_status.and_then(|p| p.deferred_task_count),
        overdue_tasks: plan_status.and_then(|p| p.overdue_task_count),
        conflicts: plan_status.and_then(|p| p.conflict_count),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(title: &str, start: &str, end: &str, travel: Option<&str>) -> BlockView {
        BlockView {
            task: format!("uid-{title}"),
            item: None,
            travel: travel.map(str::to_owned),
            title: title.to_owned(),
            context: String::new(),
            start: start.to_owned(),
            end: end.to_owned(),
        }
    }

    fn plan(blocks: Vec<BlockView>) -> PlanView {
        PlanView {
            planned_at: "2026-12-15T07:00:00Z".to_owned(),
            horizon_end: "2026-12-29T00:00:00Z".to_owned(),
            timezone: "Europe/Berlin".to_owned(),
            blocks,
            ..PlanView::default()
        }
    }

    fn status(json: &str) -> StatusPart {
        serde_json::from_str(json).unwrap()
    }

    const STATUS: &str = r#"{
        "schema_version": 2,
        "updated_at": "2026-12-15T09:59:00Z",
        "worker": { "version": "0.2.0", "started_at": "2026-12-15T06:00:00Z" },
        "config": { "state": "ok", "missing_secrets": [] },
        "sync": { "last_sync_at": "2026-12-15T09:58:00Z", "open_task_count": 12,
                  "task_count": 20, "sources": [], "some_new_field": 1 },
        "plan": { "planned_at": "2026-12-15T07:00:00Z", "scheduled_task_count": 9,
                  "conflict_count": 1, "deferred_task_count": 2,
                  "overdue_task_count": 0, "calendars": [], "conflicts": [] }
    }"#;

    fn now() -> Timestamp {
        "2026-12-15T10:00:00Z".parse().unwrap()
    }

    #[test]
    fn sums_up_today_in_the_configured_time_zone() {
        // Arrange: 10:00 UTC is 11:00 in Berlin; the day there runs from
        // 2026-12-14T23:00Z to 2026-12-15T23:00Z.
        let plan = plan(vec![
            block("late", "2026-12-15T22:30:00Z", "2026-12-15T23:30:00Z", None),
            block("done", "2026-12-15T08:00:00Z", "2026-12-15T09:00:00Z", None),
            block(
                "way",
                "2026-12-15T09:45:00Z",
                "2026-12-15T10:15:00Z",
                Some("to"),
            ),
            block("now", "2026-12-15T09:30:00Z", "2026-12-15T10:30:00Z", None),
            block(
                "tomorrow",
                "2026-12-16T08:00:00Z",
                "2026-12-16T09:00:00Z",
                None,
            ),
        ]);

        // Act
        let widget = summarize(Some(&status(STATUS)), Some(&plan), now(), true);

        // Assert
        let today = &widget.today;
        assert_eq!(today.block_count, 3);
        assert_eq!(today.planned_seconds, 3600 + 3600 + 1800);
        assert_eq!(today.remaining_seconds, 1800 + 1800);
        let titles: Vec<_> = today.blocks.iter().map(|b| b.title.as_deref()).collect();
        assert_eq!(
            titles,
            [Some("done"), Some("now"), Some("way"), Some("late")]
        );
        assert_eq!(today.blocks[2].travel.as_deref(), Some("to"));
        let next = widget.next_block.unwrap();
        assert_eq!(next.title.as_deref(), Some("now"));
        assert_eq!(next.start, "2026-12-15T09:30:00Z");
    }

    #[test]
    fn takes_the_counts_from_the_status_and_ignores_unknown_fields() {
        // Act
        let widget = summarize(Some(&status(STATUS)), Some(&plan(vec![])), now(), true);

        // Assert
        assert_eq!(widget.state, "ok");
        assert_eq!(widget.version.as_deref(), Some("0.2.0"));
        assert_eq!(widget.open_tasks, Some(12));
        assert_eq!(widget.scheduled_tasks, Some(9));
        assert_eq!(widget.deferred_tasks, Some(2));
        assert_eq!(widget.overdue_tasks, Some(0));
        assert_eq!(widget.conflicts, Some(1));
        assert_eq!(widget.last_sync_at.as_deref(), Some("2026-12-15T09:58:00Z"));
        assert_eq!(widget.planned_at.as_deref(), Some("2026-12-15T07:00:00Z"));
        assert_eq!(widget.next_block, None);
    }

    #[test]
    fn leaves_out_titles_when_asked() {
        // Arrange
        let plan = plan(vec![block(
            "private",
            "2026-12-15T11:00:00Z",
            "2026-12-15T12:00:00Z",
            None,
        )]);

        // Act
        let widget = summarize(None, Some(&plan), now(), false);

        // Assert
        let json = serde_json::to_string(&widget).unwrap();
        assert!(!json.contains("private"), "{json}");
        assert_eq!(widget.next_block.unwrap().title, None);
    }

    #[test]
    fn reports_starting_without_a_status_and_attention_on_problems() {
        // Act
        let starting = summarize(None, None, now(), true);
        let with_error = status(&STATUS.replace(
            r#""open_task_count": 12"#,
            r#""open_task_count": 12, "error": "source s1: HTTP 401""#,
        ));
        let missing = status(&STATUS.replace(
            r#""missing_secrets": []"#,
            r#""missing_secrets": ["caldav"]"#,
        ));
        let invalid = status(&STATUS.replace(r#""state": "ok""#, r#""state": "invalid""#));

        // Assert
        assert_eq!(starting.state, "starting");
        assert_eq!(starting.today, Today::default());
        for status in [with_error, missing, invalid] {
            assert_eq!(
                summarize(Some(&status), None, now(), true).state,
                "attention"
            );
        }
    }

    #[test]
    fn skips_blocks_with_unreadable_times() {
        // Arrange
        let plan = plan(vec![block("broken", "soon", "later", None)]);

        // Act
        let widget = summarize(None, Some(&plan), now(), true);

        // Assert
        assert_eq!(widget.next_block, None);
        assert_eq!(widget.today.blocks, []);
    }
}
