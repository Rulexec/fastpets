//! The pure half of the logs window (plan 12): the [`LogSource`] seam
//! the bin implements, and the window's view model — which service is
//! selected, when the sidebar must reload, and which service a refresh
//! marks read. No AppKit here, so every rule below is a unit test.
//!
//! Rules the model pins:
//!
//! - A fresh service list reloads the sidebar only when the ids or the
//!   dots changed. A reload without a change would drop the table's
//!   selection for nothing.
//! - The selection follows the same id across reloads; a selected id
//!   that left the list (Clear, or a restart) becomes no selection.
//! - A refresh marks the selected service read only while the window is
//!   visible. A hidden window leaves everything unread.

use std::io;

use fastpets_logs::{LogLine, LogService};
use fastpets_protocol::LogLevel;

/// Where the logs window gets its data. The bin implements this over
/// `fastpets_logs::ServiceLogStore`; every method is synchronous and
/// short, and all of them are called on the main thread.
pub trait LogSource: Send + Sync {
    /// Every known service with its unread dot, alphabetical by id.
    fn services(&self) -> Vec<LogService>;
    /// The newest stored entries of one service, oldest first.
    fn lines(&self, service: &str) -> Vec<LogLine>;
    /// Mark a service read (its dot clears).
    fn mark_read(&self, service: &str);
    /// Delete the logs of a service. The service leaves the list until
    /// it logs again.
    fn clear(&self, service: &str) -> io::Result<()>;
    /// `true` once per store change since the last call.
    fn take_changed(&self) -> bool;
}

/// What [`LogViewModel::apply_services`] decided about the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarRefresh {
    /// Same ids, same dots: leave the table alone (keeps its selection).
    Unchanged,
    /// The list changed: reload the table.
    Reload,
}

/// The window's selection state over the service list.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LogViewModel {
    services: Vec<LogService>,
    selected: Option<String>,
}

/// The pane's text when nothing is selected.
pub const NO_SELECTION_TEXT: &str = "Select a service";
/// The pane's text when the selected service has no logs.
pub const NO_LOGS_TEXT: &str = "No logs";

impl LogViewModel {
    /// Take a fresh service list. Returns [`SidebarRefresh::Reload`] when
    /// the ids or the dots changed. The selection stays on the same id;
    /// a selected id that is gone becomes `None`.
    pub fn apply_services(&mut self, new: Vec<LogService>) -> SidebarRefresh {
        let changed = new != self.services;
        self.services = new;
        if let Some(selected) = &self.selected
            && !self.services.iter().any(|service| &service.id == selected)
        {
            self.selected = None;
        }
        if changed {
            SidebarRefresh::Reload
        } else {
            SidebarRefresh::Unchanged
        }
    }

    /// Select a service by id (`None` = no selection). An id that is not
    /// in the list is ignored (stays as it was).
    pub fn select(&mut self, id: Option<&str>) {
        match id {
            Some(id) => {
                if self.id_index(id).is_some() {
                    self.selected = Some(id.to_owned());
                }
            }
            None => self.selected = None,
        }
    }

    /// The selected service id.
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// The current service list.
    pub fn services(&self) -> &[LogService] {
        &self.services
    }

    /// The list index of the selected service.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected.as_deref().and_then(|id| self.id_index(id))
    }

    /// The service id at a list index.
    pub fn id_at(&self, index: usize) -> Option<&str> {
        self.services.get(index).map(|service| service.id.as_str())
    }

    /// The service a refresh must mark read: the selected one, but only
    /// while the window is visible.
    pub fn needs_mark_read(&self, visible: bool) -> Option<&str> {
        visible.then_some(self.selected()).flatten()
    }

    /// Whether the **Clear** button does anything.
    pub fn clear_enabled(&self) -> bool {
        self.selected.is_some()
    }

    /// The pane's empty-state text: nothing selected, or a selected
    /// service without logs.
    pub fn empty_text(&self) -> &'static str {
        if self.selected.is_some() {
            NO_LOGS_TEXT
        } else {
            NO_SELECTION_TEXT
        }
    }

    fn id_index(&self, id: &str) -> Option<usize> {
        self.services.iter().position(|service| service.id == id)
    }
}

/// One line of the text pane: the rendered text (it ends with a line
/// break) and the level, so the view can color the line by level without
/// parsing the text back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneRow {
    pub text: String,
    pub level: LogLevel,
}

/// The text pane's rows for a service: `<stamp> <LEVEL> <message>` per
/// entry, oldest first, each ending with a line break; continuation
/// lines stay inside the message. The caller supplies the time stamp
/// format (`stamp` turns the entry's epoch milliseconds into text), so
/// this stays pure and the AppKit side supplies local time.
pub fn pane_rows(lines: &[LogLine], stamp: impl Fn(u64) -> String) -> Vec<PaneRow> {
    lines
        .iter()
        .map(|line| PaneRow {
            text: format!(
                "{} {} {}\n",
                stamp(line.ts_ms),
                line.level.file_token(),
                line.text
            ),
            level: line.level,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastpets_protocol::{LogLevel, UnreadKind};

    fn service(id: &str, unread: Option<UnreadKind>) -> LogService {
        LogService {
            id: id.to_owned(),
            unread,
        }
    }

    fn line(ts_ms: u64, level: LogLevel, text: &str) -> LogLine {
        LogLine {
            ts_ms,
            level,
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_changed_list_reloads_and_an_identical_one_does_not() {
        let mut model = LogViewModel::default();
        assert_eq!(
            model.apply_services(vec![
                service("b", None),
                service("a", Some(UnreadKind::Warn))
            ]),
            SidebarRefresh::Reload,
            "the first list is a change"
        );
        // Same ids, same dots: no reload.
        assert_eq!(
            model.apply_services(vec![
                service("b", None),
                service("a", Some(UnreadKind::Warn))
            ]),
            SidebarRefresh::Unchanged
        );
        // A new dot, a new id, a removed id: each is a change.
        assert_eq!(
            model.apply_services(vec![
                service("b", Some(UnreadKind::Plain)),
                service("a", Some(UnreadKind::Warn))
            ]),
            SidebarRefresh::Reload
        );
        assert_eq!(
            model.apply_services(vec![service("a", Some(UnreadKind::Warn))]),
            SidebarRefresh::Reload
        );
        assert_eq!(
            model.apply_services(vec![
                service("a", Some(UnreadKind::Warn)),
                service("c", Some(UnreadKind::Error)),
            ]),
            SidebarRefresh::Reload
        );
        assert_eq!(
            model.apply_services(Vec::new()),
            SidebarRefresh::Reload,
            "an emptied list is a change"
        );
    }

    #[test]
    fn selection_follows_the_id_and_drops_a_gone_one() {
        let mut model = LogViewModel::default();
        model.apply_services(vec![service("a", None), service("b", None)]);
        model.select(Some("b"));
        assert_eq!(model.selected(), Some("b"));
        assert_eq!(model.selected_index(), Some(1));
        // A reload that reorders the list keeps the id, moves the index.
        model.apply_services(vec![service("b", None), service("a", None)]);
        assert_eq!(model.selected(), Some("b"));
        assert_eq!(model.selected_index(), Some(0));
        // Clear removes the service: the selection goes with it.
        model.apply_services(vec![service("a", None)]);
        assert_eq!(model.selected(), None);
        assert_eq!(model.selected_index(), None);
        // An unknown id never becomes the selection; None clears it.
        model.select(Some("nope"));
        assert_eq!(model.selected(), None);
        model.select(Some("a"));
        assert_eq!(model.selected(), Some("a"));
        model.select(None);
        assert_eq!(model.selected(), None);
    }

    #[test]
    fn mark_read_only_while_visible_and_only_for_a_selection() {
        let mut model = LogViewModel::default();
        assert_eq!(model.needs_mark_read(true), None, "nothing to read yet");
        model.apply_services(vec![service("a", Some(UnreadKind::Warn))]);
        model.select(Some("a"));
        // A hidden window never marks a service read.
        assert_eq!(model.needs_mark_read(false), None);
        assert_eq!(model.needs_mark_read(true), Some("a"));
        // Without a selection: nothing to mark.
        model.select(None);
        assert_eq!(model.needs_mark_read(true), None);
    }

    #[test]
    fn clear_button_and_empty_state_follow_the_selection() {
        let mut model = LogViewModel::default();
        assert!(!model.clear_enabled());
        assert_eq!(model.empty_text(), NO_SELECTION_TEXT);
        model.apply_services(vec![service("a", None)]);
        assert!(
            !model.clear_enabled(),
            "a list without a selection does not enable Clear"
        );
        model.select(Some("a"));
        assert!(model.clear_enabled());
        assert_eq!(model.empty_text(), NO_LOGS_TEXT);
    }

    #[test]
    fn id_at_bounds() {
        let mut model = LogViewModel::default();
        model.apply_services(vec![service("a", None), service("b", None)]);
        assert_eq!(model.id_at(0), Some("a"));
        assert_eq!(model.id_at(1), Some("b"));
        assert_eq!(model.id_at(2), None);
    }

    fn row(text: &str, level: LogLevel) -> PaneRow {
        PaneRow {
            text: text.to_owned(),
            level,
        }
    }

    #[test]
    fn pane_rows_carry_a_stamp_the_padded_level_and_the_message() {
        let stamp = |ts_ms: u64| format!("<{ts_ms}>");
        // A multi-line message stays one pane row (its newlines stay),
        // and EVERY row ends with a line break — without it the pane
        // would run all entries together on one line.
        let lines = vec![
            line(1_000, LogLevel::Info, "started"),
            line(2_000, LogLevel::Error, "boom\n    at main.rs:42"),
            line(3_000, LogLevel::Warn, "careful"),
        ];
        assert_eq!(
            pane_rows(&lines, stamp),
            vec![
                row("<1000> INFO  started\n", LogLevel::Info),
                row("<2000> ERROR boom\n    at main.rs:42\n", LogLevel::Error),
                row("<3000> WARN  careful\n", LogLevel::Warn),
            ]
        );
        assert!(pane_rows(&[], stamp).is_empty());
    }

    #[test]
    fn a_level_named_in_a_message_does_not_change_the_row_level() {
        // The level comes from the entry, never from the text: a message
        // that quotes another level keeps its own color.
        let lines = vec![line(1, LogLevel::Debug, "saw ERROR and went on")];
        let rows = pane_rows(&lines, |_| String::new());
        assert_eq!(rows[0].level, LogLevel::Debug);
    }
}
