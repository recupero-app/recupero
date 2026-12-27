use jiff::{SignedDuration, Timestamp, civil};

use crate::controls::Controls;

/// A to-do read from a task list (an iCalendar `VTODO`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// `UID`: stable identity of the task across changes.
    pub uid: String,
    /// Path of the calendar object on the server.
    pub href: String,
    /// `ETag` of the calendar object, if the server sent one.
    pub etag: Option<String>,
    /// `SUMMARY`.
    pub summary: Option<String>,
    /// `DESCRIPTION`. It may hold a checklist, see [`Task::checklist`].
    pub description: Option<String>,
    /// `LOCATION`, trimmed: where the task is done, for an errand say.
    pub location: Option<String>,
    /// `GEO` (`lat;lon`), trimmed, as written.
    pub geo: Option<String>,
    /// `RELATED-TO` with `RELTYPE=PARENT` (the default): the `UID` of the
    /// task this one is a subtask of.
    pub parent: Option<String>,
    /// `DUE`: by when the task must be done.
    pub due: Option<DateValue>,
    /// `DTSTART`: when work on the task can start.
    pub start: Option<DateValue>,
    /// For a repeating to-do (`RRULE` or `RDATE`), which of its runs the
    /// object stands for, by its start and due date: some apps complete a
    /// run by moving both on and keeping the `UID`.
    pub run: Option<String>,
    /// `PRIORITY` from 1 (highest) to 9 (lowest). `0`, which means
    /// "undefined", and invalid values become `None`.
    pub priority: Option<u8>,
    /// `STATUS`. A missing status counts as [`TaskStatus::NeedsAction`].
    pub status: TaskStatus,
    /// `COMPLETED`: when the task was done.
    pub completed: Option<Timestamp>,
    /// `PERCENT-COMPLETE`.
    pub percent_complete: Option<u8>,
    /// How long the task takes after the task app, see [`Estimate`].
    /// `X-RECUPERO-ESTIMATE` beats it: see [`Task::own_estimate`].
    pub estimate: Option<Estimate>,
    /// `CATEGORIES`: from all such properties, trimmed, without empty ones
    /// and without repeats that differ only in case (the first spelling
    /// wins), in order.
    pub categories: Vec<String>,
    /// `COLOR` (RFC 7986) as a CSS3 color name, lower case; a hex value,
    /// which some apps write, as the nearest name (see
    /// [`css_color`](crate::css_color)).
    pub color: Option<String>,
    /// The color of the task list the to-do is in (its `calendar-color`,
    /// see [`Collection::color`](crate::Collection::color)). Not part of
    /// the to-do: [`parse_task`](crate::parse_task) leaves it `None` for
    /// whoever reads the list to fill in.
    pub list_color: Option<String>,
    /// Recupero's `X-RECUPERO-*` controls, see [`Controls`].
    pub controls: Controls,
}

impl Task {
    /// Whether the task still needs doing: not completed and not cancelled.
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.status, TaskStatus::NeedsAction | TaskStatus::InProcess)
            && self.completed.is_none()
    }

    /// The color of the task's blocks: its own, else its list's.
    #[must_use]
    pub fn block_color(&self) -> Option<&str> {
        self.color.as_deref().or(self.list_color.as_deref())
    }

    /// The estimate that applies: `X-RECUPERO-ESTIMATE` if it is set, else
    /// the task app's ([`Task::estimate`]).
    #[must_use]
    pub fn own_estimate(&self) -> Option<Estimate> {
        self.controls
            .estimate
            .map(|duration| Estimate {
                duration,
                source: EstimateSource::Recupero,
            })
            .or(self.estimate)
    }
}

/// A date or date-time value as iCalendar knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateValue {
    /// A whole day (`VALUE=DATE`), in whatever time zone the user is in.
    Date(civil::Date),
    /// A local time without a time zone ("floating"). It means the same
    /// wall-clock time in whatever time zone the user is in.
    Floating(civil::DateTime),
    /// A fixed point in time: a UTC value or one with a known `TZID`.
    Instant(Timestamp),
}

/// `STATUS` of a to-do (RFC 5545, 3.8.1.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskStatus {
    #[default]
    NeedsAction,
    InProcess,
    Completed,
    Cancelled,
}

/// How long a task takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Estimate {
    pub duration: SignedDuration,
    pub source: EstimateSource,
}

/// Where an [`Estimate`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateSource {
    /// `X-RECUPERO-ESTIMATE`: set in recupero's task area. Beats the
    /// task app's estimate.
    Recupero,
    /// `X-ESTIMATED-DURATION`: an explicit effort estimate. Preferred,
    /// because it means exactly that.
    EstimatedDuration,
    /// `DURATION`: RFC 5545 defines it as the span from `DTSTART` to the
    /// end of the task. Used when there is no explicit estimate.
    Duration,
}

/// One item of a Markdown checklist in a task's `DESCRIPTION`, as task apps
/// such as `OpenTasks` write them: `- [ ] text`, `- [x] text`, also with `*`
/// or no bullet and with `[X]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistItem {
    /// The text after the box, trimmed.
    pub text: String,
    pub done: bool,
}

impl Task {
    /// The checklist items in the description, in order.
    #[must_use]
    pub fn checklist(&self) -> Vec<ChecklistItem> {
        self.description
            .as_deref()
            .map_or_else(Vec::new, |d| d.lines().filter_map(checklist_item).collect())
    }
}

fn checklist_item(line: &str) -> Option<ChecklistItem> {
    let line = line.trim_start();
    let line = match line.strip_prefix(['-', '*']) {
        Some(rest) if rest.starts_with([' ', '\t']) => rest.trim_start(),
        Some(_) => return None,
        None => line,
    };
    let rest = line.strip_prefix('[')?;
    let (mark, rest) = rest.split_at_checked(1)?;
    let rest = rest.strip_prefix(']')?;
    let done = match mark {
        " " => false,
        "x" | "X" => true,
        _ => return None,
    };
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    Some(ChecklistItem {
        text: rest.trim().to_owned(),
        done,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(description: &str) -> Vec<(String, bool)> {
        let task = Task {
            uid: "t".into(),
            href: "/t.ics".into(),
            etag: None,
            summary: None,
            description: Some(description.into()),
            location: None,
            geo: None,
            parent: None,
            due: None,
            start: None,
            priority: None,
            status: TaskStatus::NeedsAction,
            completed: None,
            percent_complete: None,
            estimate: None,
            categories: Vec::new(),
            color: None,
            run: None,
            list_color: None,
            controls: Controls::default(),
        };
        task.checklist()
            .into_iter()
            .map(|i| (i.text, i.done))
            .collect()
    }

    #[test]
    fn reads_checklists_in_every_form() {
        let got = items(
            "Notes first\n- [ ] Receipts\n- [x] Form A\n  * [X] Form B\n[ ] Sign\r\n\t- [ ]  Send  \n",
        );
        let want = [
            ("Receipts", false),
            ("Form A", true),
            ("Form B", true),
            ("Sign", false),
            ("Send", false),
        ];
        assert_eq!(
            got,
            want.map(|(t, d)| (t.to_owned(), d)).to_vec(),
            "{got:?}"
        );
    }

    #[test]
    fn ignores_what_is_no_checklist_item() {
        for line in [
            "-[ ] no space after the bullet",
            "- [y] other mark",
            "- [] empty box",
            "+ [ ] other bullet",
            "[x]glued",
            "Text - [ ] in the middle",
            "- plain list item",
        ] {
            assert_eq!(items(line), [], "{line}");
        }
    }
}
