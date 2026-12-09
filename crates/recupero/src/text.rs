//! Every text Recupero writes for people to read into a calendar: block
//! titles and descriptions. They are English for now; keeping them here
//! is what lets them be translated later.

use recupero_planner::Leg;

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
