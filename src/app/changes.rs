//! The changes pane: the panel contents, whether it is open, and whether
//! it owns the keyboard.
//!
//! Open and focused are separate on purpose: the pane can stay painted while
//! the conversation keeps focus, and closing it must clear both together so a
//! hidden pane can never keep swallowing keys.

use crate::changes::ChangesPanel;

/// The changes reviewer's presence on screen.
pub(crate) struct Changes {
    pub(super) panel: ChangesPanel,
    pub(super) open: bool,
    pub(super) focused: bool,
}

impl Changes {
    pub(super) fn new() -> Self {
        Self {
            panel: ChangesPanel::new(),
            open: false,
            focused: false,
        }
    }

    /// Closes the pane and returns focus to the conversation.
    pub(super) fn close(&mut self) {
        self.panel.close();
        self.open = false;
        self.focused = false;
    }
}
