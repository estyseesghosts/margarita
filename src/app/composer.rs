//! The composer: the draft editor and the deferred model/agent choice
//! that apply to the next message.
//!
//! Every field here is about one thing: what the reader is about to send.
//! The draft map is keyed by session because a background session keeps
//! its text while another is displayed; the pending maps are keyed the
//! same way so a choice made in one session can never apply to another.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::time::Instant;

use harness_api::ModelRef;
use identity::SessionKey;
use ratatui::layout::Position;

use super::persistence::Persistence;
use super::Draft;
use crate::editor::Editor;
use crate::service::ClientService;

/// The draft editor and the next-message choice for every session.
pub(crate) struct Composer {
    pub(super) drafts: BTreeMap<SessionKey, Draft>,
    /// Model or variant choices that apply with the session's next message,
    /// so a stray keypress never changes a turn already under way.
    pub(super) pending_models: BTreeMap<SessionKey, ModelRef>,
    /// Sessions whose pending model choice changed and is not yet
    /// persisted. Flushed from the event loop like draft saves.
    pub(super) pending_model_saves: BTreeSet<SessionKey>,
    /// Sessions with a pending-model write already in flight. A second
    /// flush for such a session waits, so writes cannot land out of order.
    pub(super) pending_model_save_inflight: BTreeSet<SessionKey>,
    /// Sessions whose persisted pending model was already scheduled
    /// for a load this process.
    pub(super) pending_model_loads: BTreeSet<SessionKey>,
    /// Highlighted slash-command candidate, and the draft text the list was
    /// dismissed for (Esc) so it stays closed until the text changes.
    pub(super) completion_index: usize,
    pub(super) completion_dismissed: Option<String>,
    /// Where the prompt cursor is painted this frame.
    pub(super) soft_cursor: Option<Position>,
    /// The composer input width recorded each frame, for visual-row caret
    /// movement between logical lines.
    pub(super) composer_width: usize,
    /// Server files matching the `@reference` being typed: the query they
    /// answer, the query last asked for, and the entries.
    pub(super) mention_files: (String, String, Vec<harness_api::FsEntry>),
    /// The in-flight debounced mention lookup, aborted by the next query.
    pub(super) mention_lookup: Option<tokio::task::AbortHandle>,
    /// The last failed mention lookup: (query, message).
    pub(super) mention_error: Option<(String, String)>,
    /// When the first Esc armed draft-clearing; a second within 800 ms clears.
    pub(super) esc_armed: Option<Instant>,
}

impl Composer {
    /// Whether the open draft ends with a backslash before the caret,
    /// which Enter reads as "insert a newline" rather than send.
    pub(super) fn draft_ends_with_backslash(&self, session: Option<&SessionKey>) -> bool {
        session
            .and_then(|session| self.drafts.get(session))
            .is_some_and(|draft| {
                let text = draft.editor.text();
                let cursor = draft.editor.cursor();
                cursor > 0 && text[..cursor].ends_with('\\')
            })
    }

    /// Whether the open draft is empty, or no session is open.
    pub(super) fn draft_is_empty(&self, session: Option<&SessionKey>) -> bool {
        session
            .and_then(|session| self.drafts.get(session))
            .is_none_or(|draft| draft.editor.text().is_empty())
    }

    pub(super) fn new() -> Self {
        Self {
            drafts: BTreeMap::new(),
            pending_models: BTreeMap::new(),
            pending_model_saves: BTreeSet::new(),
            pending_model_save_inflight: BTreeSet::new(),
            pending_model_loads: BTreeSet::new(),
            completion_index: 0,
            completion_dismissed: None,
            soft_cursor: None,
            composer_width: 0,
            mention_files: (String::new(), String::new(), Vec::new()),
            mention_lookup: None,
            mention_error: None,
            esc_armed: None,
        }
    }

    /// Parks one model choice for the next message and returns the notice
    /// that describes it.
    pub(super) fn defer_model(
        &mut self,
        snapshot: &runtime::ServerSnapshot,
        session: SessionKey,
        model: ModelRef,
    ) -> super::notice::Notice {
        let current = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == session)
            .and_then(|summary| summary.model.as_ref());
        if current == Some(&model) {
            self.pending_models.remove(&session);
            self.pending_model_saves.insert(session);
            super::notice::Notice::info("Model unchanged".to_owned())
        } else {
            self.pending_model_saves.insert(session.clone());
            self.pending_models.insert(session, model);
            super::notice::Notice::info("Applies to your next message".to_owned())
        }
    }
    /// Edits the open session's draft, recording the edit with the service
    /// and scheduling its save.
    pub(super) fn edit(
        &mut self,
        session: Option<&SessionKey>,
        service: &mut ClientService,
        persistence: &mut Persistence,
        edit: impl FnOnce(&mut Editor) -> bool,
    ) {
        let Some(session) = session.cloned() else {
            return;
        };
        self.edit_session(service, persistence, &session, edit);
    }

    /// Edits one session's draft: bumps its revision, tells the service, and
    /// schedules the save. A draft that became empty drops its paste bodies.
    pub(super) fn edit_session(
        &mut self,
        service: &mut ClientService,
        persistence: &mut Persistence,
        session: &SessionKey,
        edit: impl FnOnce(&mut Editor) -> bool,
    ) {
        let emptied = if let Some(draft) = self.drafts.get_mut(session) {
            if edit(&mut draft.editor) {
                draft.history = None;
                draft.revision = draft.revision.wrapping_add(1);
                service.coordinator_mut().drafts_mut().edited(session);
                draft.editor.text().is_empty()
            } else {
                return;
            }
        } else {
            return;
        };
        if emptied {
            if let Some(draft) = self.drafts.get_mut(session) {
                draft.pastes.clear();
                draft.next_paste = 1;
            }
        }
        persistence.schedule(session.clone());
    }

    /// Moves the cursor in the open session's draft.
    pub(super) fn move_cursor(
        &mut self,
        session: Option<&SessionKey>,
        action: impl FnOnce(&mut Editor) -> bool,
    ) {
        if let Some(draft) = session.and_then(|session| self.drafts.get_mut(session)) {
            action(&mut draft.editor);
        }
    }
}
