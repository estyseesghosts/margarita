//! Composer keys: editing, submission, steering, history and the
//! conversation-wide shortcuts that act on the draft.

use std::time::Duration;
use std::time::Instant;

use crate::app::shell::effects::Effects;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use margarita_transcript::FocusStep;
use runtime::SessionActivity;

use crate::app::changes::Changes;
use crate::app::composer::Composer;
use crate::app::conversation::Conversation;
use crate::app::dispatches::Dispatches;
use crate::app::overview::Overview;
use crate::app::persistence::Persistence;
use crate::app::screen::Route;
use crate::app::screen::Screen;
use crate::catalog::CatalogKind;
use crate::editor::Editor;
use crate::rewind::RewindMode;
use crate::service::ClientService;

use super::super::paste_placeholder;
use super::super::App;
use super::super::PASTE_COLLAPSE_CHARS;

pub(in crate::app::shell) async fn completion_key(
    composer: &mut Composer,
    conversation: &Conversation,
    persistence: &mut Persistence,
    service: &mut ClientService,
    key: KeyEvent,
) -> bool {
    let items = composer.completion_items(conversation);
    if items.is_empty() {
        composer.completion_index = 0;
        return false;
    }
    let selectable: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.selectable)
        .map(|(index, _)| index)
        .collect();
    let count = items.len();
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Up | KeyCode::Down => {
            if selectable.is_empty() {
                return true;
            }
            let position = selectable
                .iter()
                .position(|index| *index >= composer.completion_index.min(count - 1))
                .unwrap_or(0);
            let next = if key.code == KeyCode::Up {
                selectable[(position + selectable.len() - 1) % selectable.len()]
            } else {
                selectable[(position + 1) % selectable.len()]
            };
            // Up from index 0 wraps via the position math above; when
            // the current row is the status row, Down lands on the
            // first selectable row.
            composer.completion_index = next;
        }
        KeyCode::Esc => {
            composer.completion_dismissed = conversation
                .session
                .as_ref()
                .and_then(|session| composer.drafts.get(session))
                .map(|draft| draft.editor.text().to_owned());
        }
        KeyCode::Tab | KeyCode::Enter if plain => {
            let Some(item) = selectable
                .iter()
                .find_map(|index| {
                    items
                        .get(*index)
                        .filter(|_| *index >= composer.completion_index || selectable.len() == 1)
                })
                .or_else(|| {
                    items
                        .get(composer.completion_index.min(count - 1))
                        .filter(|item| item.selectable)
                })
            else {
                return true;
            };
            let insert = item.insert.clone();
            let caret = item.cursor;
            composer.completion_index = 0;
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                |editor| {
                    *editor = Editor::new();
                    editor.insert(&insert);
                    editor.set_cursor(caret);
                    true
                },
            );
        }
        _ => return false,
    }
    true
}

pub(in crate::app::shell) fn request_mention_files(
    conversation: &Conversation,
    composer: &mut Composer,
    service: &ClientService,
    effects: &mut Effects,
) {
    let Some(session) = conversation.session.clone() else {
        return;
    };
    let Some(draft) = composer.drafts.get(&session) else {
        return;
    };
    let Some(mention) =
        client_core::file_reference::active_mention(draft.editor.text(), draft.editor.cursor())
    else {
        return;
    };
    if !conversation.file_search_supported() {
        return;
    }
    if mention.path.is_empty() || mention.path == composer.mention_files.1 {
        return;
    }
    let Some(directory) = conversation
        .summary()
        .map(|summary| summary.location.clone())
    else {
        return;
    };
    let Some(handle) = service
        .coordinator()
        .servers()
        .handle(session.server())
        .cloned()
    else {
        return;
    };
    composer.mention_files.1 = mention.path.clone();
    if let Some(previous) = composer.mention_lookup.take() {
        previous.abort();
    }
    composer.mention_error = None;
    let query = mention.path;
    let spawned = effects.mention_files(handle, directory, query, session.clone());
    composer.mention_lookup = Some(spawned);
}

// Pasted text lands in whichever domain owns the focused surface.
#[allow(clippy::too_many_arguments)]
pub(in crate::app::shell) async fn paste(
    screen: &mut Screen,
    changes: &mut Changes,
    composer: &mut Composer,
    persistence: &mut Persistence,
    overview: &mut Overview,
    dispatches: &Dispatches,
    conversation: &Conversation,
    service: &mut ClientService,
    text: &str,
) {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text: String = text
        .chars()
        .filter(|&ch| !ch.is_control() || ch == '\n' || ch == '\t')
        .collect();
    match &mut screen.route {
        Route::Search(editor) | Route::Export(editor) => {
            editor.insert(&text.replace(['\n', '\t'], " "));
        }
        Route::Catalog(picker) => picker.insert_query(&text),
        Route::History(view) => view.insert_query(&text),
        Route::Conversation if !changes.focused => {
            let chars = text.chars().count();
            if chars > PASTE_COLLAPSE_CHARS {
                let session = conversation.session.clone();
                if let Some(session) = session {
                    let placeholder = {
                        let draft = composer.drafts.entry(session.clone()).or_default();
                        let number = draft.next_paste.max(1);
                        draft.next_paste = number.saturating_add(1);
                        draft.pastes.insert(number, text.clone());
                        paste_placeholder(number, chars)
                    };
                    composer.edit_session(service, persistence, &session, |editor| {
                        editor.insert(&placeholder)
                    });
                    return;
                }
            }
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                |editor| editor.insert(&text),
            );
        }
        Route::Overview if !dispatches.creating() => {
            overview.focused = true;
            overview.edit(|editor| editor.insert(&text));
        }
        Route::Question(question) => {
            question.insert_text(&text);
        }
        _ => {}
    }
}

impl App {
    /// Handles a key for the conversation: the composer first, then
    /// transcript navigation.
    pub(in crate::app::shell) async fn composer_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        let modifiers = key.modifiers;
        if completion_key(
            &mut self.composer,
            &self.conversation,
            &mut self.persistence,
            service,
            key,
        )
        .await
        {
            return Ok(());
        }
        match key.code {
            KeyCode::Enter if modifiers.contains(KeyModifiers::SHIFT) => {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    |editor| editor.insert("\n"),
                );
            }
            // Ctrl+J is the LF key most terminals send distinctly on every
            // platform, including where Shift+Enter is indistinguishable.
            KeyCode::Char('j') if modifiers == KeyModifiers::CONTROL => {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    |editor| editor.insert("\n"),
                );
            }
            // An empty prompt gives Enter to the selected item. Space is
            // never swallowed: it is the first character of a prompt.
            KeyCode::Enter
                if modifiers.is_empty()
                    && self
                        .composer
                        .draft_is_empty(self.conversation.session.as_ref())
                    && self.conversation.transcript.toggle_focused() => {}
            // Reference keymap `composer.steer`: F6, Ctrl+Enter and Alt+Enter.
            // An empty composer steers the next queued prompt instead.
            KeyCode::Enter if modifiers.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) => {
                self.steer(service, effects).await?;
            }
            KeyCode::F(6) => self.steer(service, effects).await?,
            // A backslash right before plain Enter turns into a newline:
            // the fallback that works in every terminal.
            KeyCode::Enter
                if modifiers.is_empty()
                    && self
                        .composer
                        .draft_ends_with_backslash(self.conversation.session.as_ref()) =>
            {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    |editor| {
                        editor.backspace();
                        editor.insert("\n")
                    },
                );
            }
            KeyCode::Enter => self.submit(service, effects, false).await?,
            KeyCode::Char('f') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.screen.base_for_overlay();
                self.screen.route = Route::Search(Editor::with_text(self.screen.search.clone()));
            }
            KeyCode::Char('g' | 'G') if modifiers.contains(KeyModifiers::CONTROL) => {
                super::session::find(
                    &self.screen,
                    &mut self.conversation,
                    &mut self.notice,
                    modifiers.contains(KeyModifiers::SHIFT),
                );
            }
            KeyCode::Esc if key.kind == KeyEventKind::Press && modifiers.is_empty() => {
                // A working session, root or child, is stopped first. The
                // child stays in view; an idle child returns to its parent.
                if self
                    .session_activity()
                    .is_some_and(SessionActivity::is_working)
                {
                    if let Some(session) = self.conversation.session.clone() {
                        if self.conversation.parent.is_some() {
                            Self::stop_viewed_child(service, effects, session)?;
                        } else {
                            self.interrupt(service, effects, session)?;
                        }
                    }
                } else if self.conversation.parent.is_some() {
                    self.return_to_parent(service).await?;
                } else if !self
                    .composer
                    .draft_is_empty(self.conversation.session.as_ref())
                {
                    // Double Esc clears the draft; the first press only arms.
                    let armed = self
                        .composer
                        .esc_armed
                        .is_some_and(|at| at.elapsed() <= Duration::from_millis(800));
                    if armed {
                        self.composer.esc_armed = None;
                        self.composer.edit(
                            self.conversation.session.as_ref(),
                            service,
                            &mut self.persistence,
                            |editor| {
                                editor.set_text(String::new());
                                true
                            },
                        );
                    } else {
                        self.composer.esc_armed = Some(Instant::now());
                        self.notice_info("Esc again to clear the draft");
                    }
                } else {
                    // Double Esc while idle opens the rewind picker,
                    // matching the native TUI. The first press only arms;
                    // a working session never reaches this branch, so
                    // Esc Esc there interrupts twice and opens nothing.
                    let armed = self
                        .composer
                        .esc_armed
                        .is_some_and(|at| at.elapsed() <= Duration::from_millis(800));
                    if armed {
                        self.composer.esc_armed = None;
                        self.open_rewind(service, effects, RewindMode::Staged)?;
                    } else {
                        self.composer.esc_armed = Some(Instant::now());
                        self.notice_info("Esc again to open rewind");
                    }
                }
            }
            KeyCode::Left
                if modifiers.is_empty()
                    && self
                        .conversation
                        .session
                        .as_ref()
                        .and_then(|session| self.composer.drafts.get(session))
                        .is_none_or(|draft| draft.editor.text().is_empty()) =>
            {
                if let Some(session) = &self.conversation.session {
                    self.overview.view.select_session(session);
                }
                self.screen.route = Route::Overview;
            }
            KeyCode::F(3) => {
                self.screen.detailed = !self.screen.detailed;
                self.conversation.project(self.screen.detailed);
            }
            KeyCode::Char('o') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.screen.detailed = !self.screen.detailed;
                self.conversation.project(self.screen.detailed);
            }
            KeyCode::Char('p') if modifiers.contains(KeyModifiers::ALT) => {
                self.open_catalog(CatalogKind::Model)?;
            }
            KeyCode::Char('e') if modifiers.contains(KeyModifiers::ALT) => {
                let backwards = modifiers.contains(KeyModifiers::SHIFT);
                self.cycle_effort(service, if backwards { -1 } else { 1 })?;
            }
            // Plain Up/Down first move within a multi-line draft; only at
            // the first/last visual row do they walk history.
            KeyCode::Up | KeyCode::Down
                if modifiers.is_empty()
                    && !self
                        .composer
                        .draft_is_empty(self.conversation.session.as_ref())
                    && self
                        .conversation
                        .session
                        .as_ref()
                        .and_then(|session| self.composer.drafts.get_mut(session))
                        .is_some_and(|draft| {
                            draft.editor.move_vertical(
                                key.code == KeyCode::Down,
                                self.composer.composer_width.max(1),
                            )
                        }) => {}
            // Reference keymap: Ctrl+Up/Down select transcript items; plain
            // Up/Down and Ctrl+P/N walk prompt history.
            KeyCode::Up | KeyCode::Down if modifiers.contains(KeyModifiers::CONTROL) => {
                let area = self.conversation.transcript_area;
                let step = if key.code == KeyCode::Up {
                    FocusStep::Previous
                } else {
                    FocusStep::Next
                };
                self.conversation
                    .transcript
                    .move_focus(step, area.width, area.height);
            }
            // ↓ on an empty draft focuses the agent list (C3-04), replacing
            // the old ↓ jobs panel. ↓ browsing history forwards history.
            KeyCode::Down
                if modifiers.is_empty()
                    && self
                        .composer
                        .draft_is_empty(self.conversation.session.as_ref())
                    && !super::super::draw::agent_rows(&self.conversation).is_empty() =>
            {
                self.refresh_jobs();
                self.catalog.agent_focus = Some(0);
            }
            KeyCode::Down
                if modifiers.is_empty()
                    && !self
                        .composer
                        .browsing_history(self.conversation.session.as_ref()) =>
            {
                self.refresh_jobs();
            }
            // Reference `recallQueuedUp`: Up on an empty composer edits the
            // newest queued prompt, and walks history when nothing is queued.
            KeyCode::Up
                if modifiers.is_empty()
                    && self
                        .composer
                        .draft_is_empty(self.conversation.session.as_ref())
                    && self.recall_newest_queued(service, effects)? => {}
            KeyCode::Up | KeyCode::Down if modifiers.is_empty() => {
                super::session::history(
                    &mut self.composer,
                    &mut self.conversation,
                    &mut self.persistence,
                    key.code == KeyCode::Up,
                );
            }
            KeyCode::Char('p' | 'n') if modifiers == KeyModifiers::CONTROL => {
                super::session::history(
                    &mut self.composer,
                    &mut self.conversation,
                    &mut self.persistence,
                    key.code == KeyCode::Char('p'),
                );
            }
            KeyCode::F(8) => self.conversation.transcript.toggle_top(),
            KeyCode::F(10) => self.open_catalog(CatalogKind::Model)?,
            KeyCode::F(11) => self.open_catalog(CatalogKind::Agent)?,
            KeyCode::Char('?')
                if modifiers.is_empty()
                    && self
                        .composer
                        .draft_is_empty(self.conversation.session.as_ref()) =>
            {
                self.screen.open_help();
            }
            KeyCode::Char('b') if modifiers == KeyModifiers::CONTROL => {
                self.background_tools(service, effects)?;
            }
            KeyCode::F(12) if modifiers.contains(KeyModifiers::SHIFT) => {
                self.background_tools(service, effects)?;
            }
            KeyCode::F(12) => self.open_jobs(),
            KeyCode::F(4)
                if self.conversation.session.as_ref().is_none_or(|session| {
                    !self.permissions.interaction_pending.contains(session)
                }) =>
            {
                // The picker lists the requests of the displayed session's
                // tree, including dismissed ones. Other trees stay out.
                self.open_requests();
            }
            KeyCode::PageUp if modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(session) = self.conversation.session.clone() {
                    if self.conversation.session_history_error().is_some() {
                        // A failed tail load has no older-page cursor to
                        // walk: this same key retries the history tail.
                        let handle = service
                            .coordinator()
                            .servers()
                            .handle(session.server())
                            .cloned();
                        let target = handle
                            .as_ref()
                            .and_then(|handle| handle.action_target(&session));
                        if handle.is_none() || target.is_none() {
                            self.notice_error(
                                "History retry unavailable \u{b7} could not resolve the current session target",
                            );
                        }
                        if let (Some(handle), Some(target)) = (handle, target) {
                            effects.refresh_session(handle, target, session);
                        }
                    } else {
                        // The shared guarded path, not a bare load: one
                        // page at a time, registered for failure.
                        self.load_older_now(service, effects)?;
                    }
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let area = self.conversation.transcript_area;
                let page = i64::from(area.height.saturating_sub(1).max(1));
                let rows = if key.code == KeyCode::PageUp {
                    page
                } else {
                    -page
                };
                self.conversation.selection = None;
                self.conversation
                    .transcript
                    .scroll(rows, area.width, area.height);
                self.maybe_load_older(service, effects)?;
            }
            KeyCode::End if modifiers.contains(KeyModifiers::CONTROL) => {
                self.conversation.transcript.jump_to_tail()
            }
            KeyCode::Char('a') if modifiers == KeyModifiers::CONTROL => {
                self.composer
                    .move_cursor(self.conversation.session.as_ref(), Editor::home);
            }
            KeyCode::Char('e') if modifiers == KeyModifiers::CONTROL => {
                self.composer
                    .move_cursor(self.conversation.session.as_ref(), Editor::end);
            }
            KeyCode::Char('k') if modifiers == KeyModifiers::CONTROL => {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    Editor::kill_to_line_end,
                );
            }
            KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    Editor::kill_to_line_start,
                );
            }
            KeyCode::Char('w') if modifiers == KeyModifiers::CONTROL => {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    Editor::delete_word_before,
                );
            }
            KeyCode::Backspace
                if modifiers.contains(KeyModifiers::ALT) || modifiers == KeyModifiers::CONTROL =>
            {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    Editor::delete_word_before,
                );
            }
            KeyCode::Char('d') if modifiers.contains(KeyModifiers::ALT) => {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    Editor::delete_word_after,
                );
            }
            KeyCode::Delete if modifiers == KeyModifiers::CONTROL => {
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    Editor::delete_word_after,
                );
            }
            KeyCode::Char('b') if modifiers.contains(KeyModifiers::ALT) => {
                self.composer
                    .move_cursor(self.conversation.session.as_ref(), Editor::move_word_left);
            }
            KeyCode::Char('f') if modifiers.contains(KeyModifiers::ALT) => {
                self.composer
                    .move_cursor(self.conversation.session.as_ref(), Editor::move_word_right);
            }
            KeyCode::Left if modifiers.contains(KeyModifiers::CONTROL) => {
                self.composer
                    .move_cursor(self.conversation.session.as_ref(), Editor::move_word_left);
            }
            KeyCode::Right if modifiers.contains(KeyModifiers::CONTROL) => {
                self.composer
                    .move_cursor(self.conversation.session.as_ref(), Editor::move_word_right);
            }
            KeyCode::Left => self
                .composer
                .move_cursor(self.conversation.session.as_ref(), Editor::move_left),
            KeyCode::Right => self
                .composer
                .move_cursor(self.conversation.session.as_ref(), Editor::move_right),
            KeyCode::Home => self
                .composer
                .move_cursor(self.conversation.session.as_ref(), Editor::home),
            KeyCode::End => self
                .composer
                .move_cursor(self.conversation.session.as_ref(), Editor::end),
            KeyCode::Backspace => self.composer.edit(
                self.conversation.session.as_ref(),
                service,
                &mut self.persistence,
                Editor::backspace,
            ),
            KeyCode::Delete => self.composer.edit(
                self.conversation.session.as_ref(),
                service,
                &mut self.persistence,
                Editor::delete,
            ),
            KeyCode::Char('[' | ']')
                if modifiers.is_empty()
                    && self
                        .conversation
                        .session
                        .as_ref()
                        .and_then(|session| self.composer.drafts.get(session))
                        .is_none_or(|draft| draft.editor.text().is_empty()) =>
            {
                self.conversation
                    .transcript
                    .page_children(if key.code == KeyCode::Char('[') {
                        -1
                    } else {
                        1
                    });
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !modifiers.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
            {
                self.conversation.transcript.clear_focus();
                self.composer.edit(
                    self.conversation.session.as_ref(),
                    service,
                    &mut self.persistence,
                    |editor| editor.insert(ch.encode_utf8(&mut [0; 4])),
                );
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
impl App {
    /// Test shim for pasting text, used by the app test modules.
    pub(in crate::app::shell) async fn paste(&mut self, service: &mut ClientService, text: &str) {
        paste(
            &mut self.screen,
            &mut self.changes,
            &mut self.composer,
            &mut self.persistence,
            &mut self.overview,
            &self.dispatches,
            &self.conversation,
            service,
            text,
        )
        .await
    }

    /// Test shim for the mention lookup, used by the app test modules.
    pub(in crate::app::shell) fn request_mention_files(
        &mut self,
        service: &ClientService,
        effects: &mut Effects,
    ) {
        request_mention_files(&self.conversation, &mut self.composer, service, effects);
    }
}
