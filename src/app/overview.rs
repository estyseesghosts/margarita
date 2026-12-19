//! The session list view: its group/selection state, the prompt editor,
//! and the captured project the list was read for.
//!
//! The revision and literal flags describe the editor text at the time it was
//! submitted, so a listing that lands later can tell whether the reader has
//! typed since.

use identity::LocationKey;

use crate::editor::Editor;
use identity::ServerId;

use crate::session_overview::SessionOverviewView;

/// The session-overview screen.
pub(crate) struct Overview {
    pub(super) view: SessionOverviewView,
    pub(super) editor: Editor,
    pub(super) revision: u64,
    pub(super) literal: bool,
    pub(super) project: Option<(LocationKey, ServerId)>,
    /// The launch directory, used when no project is selected.
    pub(super) working_directory: String,
    pub(super) focused: bool,
    /// Whether the bottom input edits the session search instead of the
    /// new-session draft.
    pub(super) searching: bool,
    /// The session search query, kept when search closes.
    pub(super) search: Editor,
}

impl Overview {
    /// Edits the new-session draft, bumping its revision when it changed.
    pub(super) fn edit(&mut self, edit: impl FnOnce(&mut Editor) -> bool) {
        if edit(&mut self.editor) {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(super) fn new(focused: bool) -> Self {
        Self {
            view: SessionOverviewView::new(),
            editor: Editor::new(),
            revision: 0,
            literal: false,
            project: None,
            working_directory: String::new(),
            focused,
            searching: false,
            search: Editor::new(),
        }
    }
}
