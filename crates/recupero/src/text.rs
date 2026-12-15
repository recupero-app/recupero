//! Every text Recupero writes for people to read: block titles and
//! descriptions in the calendar, and push notifications. They are English
//! for now; keeping them here is what lets them be translated later.

use recupero_config::ConflictReason;
use recupero_planner::Leg;

use crate::ntfy::Failure;

/// Title of a block whose task has none.
pub const UNTITLED: &str = "Untitled task";

/// Title of a checklist item's block: the to-do's title and the item's
/// text.
#[must_use]
pub fn item_title(task: &str, item: &str) -> String {
    if item.is_empty() {
        task.to_owned()
    } else {
        format!("{task}: {item}")
    }
}

/// Title of a trip to or back from something called `title`.
#[must_use]
pub fn trip_title(leg: Leg, title: Option<&str>) -> String {
    let prefix = match leg {
        Leg::To => "Travel",
        Leg::Back => "Travel back",
    };
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => format!("{prefix}: {title}"),
        None => prefix.to_owned(),
    }
}

/// Description of a trip: where from and where to, as far as known.
#[must_use]
pub fn trip_description(from: Option<&str>, to: Option<&str>) -> Option<String> {
    let lines: Vec<String> = [("From", from), ("To", to)]
        .into_iter()
        .filter_map(|(label, place)| place.map(|p| format!("{label}: {p}")))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// `n` of something: "a task", "3 tasks".
fn tasks(n: usize) -> String {
    if n == 1 {
        "a task".to_owned()
    } else {
        format!("{n} tasks")
    }
}

/// Last line of a list cut short.
#[must_use]
pub fn notify_more(n: usize) -> String {
    format!("and {n} more")
}

/// Title of a notification about new conflicts: of one reason, or of the
/// other reasons (`None`).
#[must_use]
pub fn notify_conflict_title(reason: Option<ConflictReason>, n: usize) -> String {
    match reason {
        Some(ConflictReason::NoTime) => format!("No time for {}", tasks(n)),
        Some(ConflictReason::Late) if n == 1 => "A task will be late".to_owned(),
        Some(ConflictReason::Late) => format!("{n} tasks will be late"),
        _ if n == 1 => "A conflict in the plan".to_owned(),
        _ => format!("{n} conflicts in the plan"),
    }
}

/// Body of a conflict notification without titles.
#[must_use]
pub fn notify_conflict_count(reason: Option<ConflictReason>, n: usize) -> String {
    match reason {
        Some(ConflictReason::NoTime) => {
            format!(
                "Recupero finds no time before the due date of {}.",
                tasks(n)
            )
        }
        Some(ConflictReason::Late) => {
            format!(
                "{} planned to end after the due date.",
                capitalised(&tasks(n))
            )
        }
        _ => "See the plan in the settings for details.".to_owned(),
    }
}

/// What a conflict of `reason` means.
#[must_use]
pub fn notify_reason(reason: ConflictReason) -> &'static str {
    match reason {
        ConflictReason::Late => "ends after its due date",
        ConflictReason::NoTime => "no time before its due date",
        ConflictReason::PinnedOverlap => "a block moved by hand overlaps a busy time",
        ConflictReason::WriteConflict => "a block changed on the server while it was written",
        ConflictReason::TravelOverlap => "a fixed block lies in travel time",
    }
}

/// Title of a notification about tasks put off.
#[must_use]
pub fn notify_deferred_title(n: usize) -> String {
    format!("{} put off", capitalised(&tasks(n)))
}

/// Body of a notification about tasks put off, without titles.
#[must_use]
pub fn notify_deferred_count(n: usize) -> String {
    format!(
        "{} without a due date found no time within the planning horizon.",
        capitalised(&tasks(n))
    )
}

/// Title of a notification that something keeps failing.
#[must_use]
pub fn notify_failure(failure: Failure) -> String {
    match failure {
        Failure::TaskLists => "Recupero cannot read the task lists",
        Failure::Calendars => "Recupero cannot read the calendars",
        Failure::Writing => "Recupero cannot write the blocks",
    }
    .to_owned()
}

/// Title of a notification that it works again.
#[must_use]
pub fn notify_recovered(failure: Failure) -> String {
    match failure {
        Failure::TaskLists => "Task lists can be read again",
        Failure::Calendars => "Calendars can be read again",
        Failure::Writing => "Blocks can be written again",
    }
    .to_owned()
}

/// Body of a notification that it works again.
#[must_use]
pub fn notify_recovered_body(failure: Failure) -> String {
    match failure {
        Failure::TaskLists | Failure::Calendars => "Planning goes on with what was read.",
        Failure::Writing => "The plan is written to the target calendar again.",
    }
    .to_owned()
}

/// Title of a reminder without the block's title.
#[must_use]
pub fn notify_block_title(travel: bool) -> String {
    if travel {
        "Travel starts soon"
    } else {
        "A block starts soon"
    }
    .to_owned()
}

/// Body of a reminder: the start as local time and the minutes until then.
#[must_use]
pub fn notify_block_body(clock: &str, minutes: i64) -> String {
    if minutes == 1 {
        format!("Starts at {clock}, in 1 minute.")
    } else {
        format!("Starts at {clock}, in {minutes} minutes.")
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}
