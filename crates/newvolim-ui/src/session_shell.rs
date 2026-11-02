//! Leptos-free state machine for the viewer shell.
//!
//! Reactive adapters may project this state into signals, but feature implementations cannot
//! mutate those signals directly. Keeping the transition here makes shell ownership testable in
//! native builds and prevents feature code from growing a second presentation authority.

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionShellState {
    pub panel_open: bool,
    pub layout_revision: u32,
    pub origin_entry: String,
    pub status: String,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub busy: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionShellCommand {
    TogglePanel,
    LayoutChanged,
    OriginEntryChanged(String),
    ErrorChanged(Option<String>),
    StatusChanged(String),
    NoticeChanged(Option<String>),
    BusyChanged(bool),
}

impl SessionShellState {
    pub fn apply(&mut self, command: SessionShellCommand) {
        match command {
            SessionShellCommand::TogglePanel => self.panel_open = !self.panel_open,
            SessionShellCommand::LayoutChanged => {
                self.layout_revision = self.layout_revision.wrapping_add(1)
            }
            SessionShellCommand::OriginEntryChanged(value) => self.origin_entry = value,
            SessionShellCommand::ErrorChanged(value) => self.error = value,
            SessionShellCommand::StatusChanged(value) => self.status = value,
            SessionShellCommand::NoticeChanged(value) => self.notice = value,
            SessionShellCommand::BusyChanged(value) => self.busy = value,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_commands_have_one_deterministic_owner() {
        let mut state = SessionShellState {
            panel_open: true,
            layout_revision: u32::MAX,
            origin_entry: String::new(),
            status: String::new(),
            error: Some("old".into()),
            notice: None,
            busy: false,
        };
        state.apply(SessionShellCommand::TogglePanel);
        state.apply(SessionShellCommand::LayoutChanged);
        state.apply(SessionShellCommand::StatusChanged("ready".into()));
        state.apply(SessionShellCommand::ErrorChanged(None));
        state.apply(SessionShellCommand::BusyChanged(true));
        assert_eq!(state.panel_open, false);
        assert_eq!(state.layout_revision, 0);
        assert_eq!(state.status, "ready");
        assert_eq!(state.error, None);
        assert!(state.busy);
    }
}
