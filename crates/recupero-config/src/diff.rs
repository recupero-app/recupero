use crate::instance::{Account, Calendar, Instance, TaskSource};

/// Ids of the entries of one list that differ between two configurations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

impl Changes {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// What a reload has to act on: only the entries that differ.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per section of the configuration"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigDiff {
    pub timezone_changed: bool,
    pub sync_changed: bool,
    pub planning_changed: bool,
    pub writing_changed: bool,
    pub notifications_changed: bool,
    pub accounts: Changes,
    pub task_sources: Changes,
    pub calendars: Changes,
}

impl ConfigDiff {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.timezone_changed
            && !self.sync_changed
            && !self.planning_changed
            && !self.writing_changed
            && !self.notifications_changed
            && self.accounts.is_empty()
            && self.task_sources.is_empty()
            && self.calendars.is_empty()
    }
}

trait Entry: PartialEq {
    fn id(&self) -> &str;
}

impl Entry for Account {
    fn id(&self) -> &str {
        Account::id(self).as_str()
    }
}

impl Entry for TaskSource {
    fn id(&self) -> &str {
        self.id.as_str()
    }
}

impl Entry for Calendar {
    fn id(&self) -> &str {
        self.id.as_str()
    }
}

fn changes<T: Entry>(old: &[T], new: &[T]) -> Changes {
    let mut out = Changes::default();
    for entry in new {
        match old.iter().find(|o| o.id() == entry.id()) {
            None => out.added.push(entry.id().to_owned()),
            Some(previous) if previous != entry => out.changed.push(entry.id().to_owned()),
            Some(_) => {}
        }
    }
    for entry in old {
        if !new.iter().any(|n| n.id() == entry.id()) {
            out.removed.push(entry.id().to_owned());
        }
    }
    out
}

/// Compares the active configuration (`None` on first load) with a new one.
#[must_use]
pub fn diff(old: Option<&Instance>, new: &Instance) -> ConfigDiff {
    let Some(old) = old else {
        return ConfigDiff {
            timezone_changed: true,
            sync_changed: true,
            planning_changed: true,
            writing_changed: true,
            notifications_changed: true,
            accounts: changes(&[], &new.accounts),
            task_sources: changes(&[], &new.task_sources),
            calendars: changes(&[], &new.calendars),
        };
    };
    ConfigDiff {
        timezone_changed: old.timezone != new.timezone,
        sync_changed: old.sync != new.sync,
        planning_changed: old.planning != new.planning,
        writing_changed: old.writing != new.writing,
        notifications_changed: old.notifications != new.notifications,
        accounts: changes(&old.accounts, &new.accounts),
        task_sources: changes(&old.task_sources, &new.task_sources),
        calendars: changes(&old.calendars, &new.calendars),
    }
}
