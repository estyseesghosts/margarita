//! Composer keys: editing, submission, steering, history and the
//! conversation-wide shortcuts that act on the draft.

use crate::app::shell::update::session::FindDirection;
use crate::app::shell::update::session::Page;
use crate::editor::VerticalStep;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use crate::app::shell::effects::Effects;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use harness_api::PromptFileAttachment;
use identity::SessionKey;
use margarita_transcript::FocusStep;
use runtime::SessionActivity;

use crate::app::changes::Changes;
use crate::app::composer::Composer;
use crate::app::conversation::Conversation;
use crate::app::dispatches::Dispatches;
use crate::app::notice::Notice;
use crate::app::overview::Overview;
use crate::app::permissions::Permissions;
use crate::app::persistence::Persistence;
use crate::app::screen::Route;
use crate::app::screen::Screen;
use crate::catalog::CatalogKind;
use crate::draft_store;
use crate::editor::Editor;
use crate::service::ClientService;

use super::super::operations::target_prompt_policy;
use super::super::paste_placeholder;
#[cfg(test)]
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
    let search = conversation.file_search_supported();
    let list = conversation.file_list_supported();
    if !search && !list {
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
    // A harness that lists directories gets an authoritative listing of the
    // directory being typed in; one that only searches keeps the fuzzy search.
    let spawned = if list {
        let path = crate::completion::mention_directory(&query).to_owned();
        effects.list_files(handle, directory, path, query, session.clone())
    } else {
        effects.mention_files(handle, directory, query, session.clone())
    };
    composer.mention_lookup = Some(spawned);
}

// Pasted text lands in whichever domain owns the focused surface.
#[expect(
    clippy::too_many_arguments,
    reason = "composer steps take one separate borrow per App field, so callers can split borrows across them"
)]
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
        Route::Search(editor) | Route::Export(crate::app::screen::PathEditor { editor, .. }) => {
            editor.insert(&text.replace(['\n', '\t'], " "));
        }
        Route::Catalog(picker) => picker.insert_query(&text),
        Route::History(view) => view.insert_query(&text),
        Route::Conversation if !changes.focused => {
            insert_pasted_text(composer, conversation, persistence, service, &text);
        }
        Route::Overview if !dispatches.creating() => {
            if overview.searching {
                overview.search.insert(&text.replace(['\n', '\t'], " "));
                let query = overview.search.text().to_owned();
                overview.view.set_search(&query);
            } else {
                overview.focused = true;
                overview.edit(|editor| editor.insert(&text));
            }
        }
        Route::Question(question) => {
            question.insert_text(&text);
        }
        _ => {}
    }
}

/// Inserts pasted text into the open draft, collapsing a very large paste
/// into a placeholder that submits with its full text.
fn insert_pasted_text(
    composer: &mut Composer,
    conversation: &Conversation,
    persistence: &mut Persistence,
    service: &mut ClientService,
    text: &str,
) {
    let chars = text.chars().count();
    if chars > PASTE_COLLAPSE_CHARS {
        let Some(session) = conversation.session.clone() else {
            return;
        };
        let placeholder = {
            let draft = composer.drafts.entry(session.clone()).or_default();
            let number = draft.next_paste.max(1);
            draft.next_paste = number.saturating_add(1);
            draft.pastes.insert(number, text.to_owned());
            paste_placeholder(number, chars)
        };
        composer.edit_session(service, persistence, &session, |editor| {
            editor.insert(&placeholder)
        });
        return;
    }
    composer.edit(
        conversation.session.as_ref(),
        service,
        persistence,
        |editor| editor.insert(text),
    );
}

/// Reads the clipboard for Ctrl+V and Alt+V and pastes it.
fn paste_clipboard(
    composer: &mut Composer,
    conversation: &Conversation,
    notice: &mut Notice,
    persistence: &mut Persistence,
    service: &mut ClientService,
) {
    paste_clipboard_content(
        composer,
        conversation,
        notice,
        persistence,
        service,
        crate::clipboard::read(),
    );
}

/// The testable half of the clipboard paste: file references and images
/// become draft attachments, anything else becomes text.
///
/// A refused attachment reports the admission error and pastes nothing; a
/// file is never silently downgraded to its path text. An unreadable
/// clipboard reports an error instead of pretending something was pasted.
fn paste_clipboard_content(
    composer: &mut Composer,
    conversation: &Conversation,
    notice: &mut Notice,
    persistence: &mut Persistence,
    service: &mut ClientService,
    content: crate::clipboard::ClipboardContent,
) {
    let Some(session) = conversation.session.clone() else {
        return;
    };
    let mut files = content.files;
    if files.is_empty() {
        if let Some(path) = content
            .text
            .as_deref()
            .and_then(crate::clipboard::existing_file)
        {
            files.push(path);
        }
    }
    if !files.is_empty() {
        attach_files(composer, notice, persistence, service, &session, &files);
        return;
    }
    if let Some(image) = content.image {
        attach_image(composer, notice, persistence, service, &session, &image);
        return;
    }
    match content.text {
        Some(text) => insert_pasted_text(composer, conversation, persistence, service, &text),
        None => notice.set_error("The clipboard holds nothing this build can read"),
    }
}

/// Admits clipboard files against the target harness's policy and parks
/// them on the draft, scheduling its save.
fn attach_files(
    composer: &mut Composer,
    notice: &mut Notice,
    persistence: &mut Persistence,
    service: &ClientService,
    session: &SessionKey,
    files: &[PathBuf],
) {
    let queued: Vec<PromptFileAttachment> = files
        .iter()
        .map(|path| PromptFileAttachment {
            uri: path.to_string_lossy().into_owned(),
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            ..PromptFileAttachment::default()
        })
        .collect();
    admit_into_draft(composer, notice, persistence, service, session, &queued);
}

/// Admits a clipboard image as a PNG attachment on the draft. The bytes are
/// already a real PNG, so admission sniffs them like any other payload.
fn attach_image(
    composer: &mut Composer,
    notice: &mut Notice,
    persistence: &mut Persistence,
    service: &ClientService,
    session: &SessionKey,
    png: &[u8],
) {
    let queued = [PromptFileAttachment {
        uri: format!("data:image/png;base64,{}", crate::base64::encode(png)),
        name: Some("clipboard.png".to_owned()),
        ..PromptFileAttachment::default()
    }];
    admit_into_draft(composer, notice, persistence, service, session, &queued);
}

/// Admits prepared file references and parks them on the draft, scheduling
/// its save.
fn admit_into_draft(
    composer: &mut Composer,
    notice: &mut Notice,
    persistence: &mut Persistence,
    service: &ClientService,
    session: &SessionKey,
    queued: &[PromptFileAttachment],
) {
    match draft_store::admit(queued, target_prompt_policy(service, session)) {
        Ok(admission) => {
            let summary = admission.summary();
            let draft = composer.drafts.entry(session.clone()).or_default();
            draft
                .attachments
                .extend(admission.attachments().iter().cloned());
            persistence.schedule(session.clone());
            notice.set_info(format!("Attached {summary}"));
        }
        Err(refusal) => notice.set_error(refusal.to_string()),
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

    /// Test shim for the clipboard paste, used by the app test modules.
    pub(in crate::app::shell) fn paste_clipboard_content(
        &mut self,
        service: &mut ClientService,
        content: crate::clipboard::ClipboardContent,
    ) {
        paste_clipboard_content(
            &mut self.composer,
            &self.conversation,
            &mut self.notice,
            &mut self.persistence,
            service,
            content,
        );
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

#[expect(
    clippy::too_many_arguments,
    reason = "composer steps take one separate borrow per App field, so callers can split borrows across them"
)]
pub(in crate::app::shell) async fn composer_key(
    composer: &mut Composer,
    conversation: &mut Conversation,
    screen: &mut Screen,
    permissions: &Permissions,
    notice: &mut Notice,
    persistence: &mut Persistence,
    service: &mut ClientService,
    effects: &mut Effects,
    key: KeyEvent,
) -> Result<Option<ComposerAction>> {
    let modifiers = key.modifiers;
    if completion_key(composer, conversation, persistence, service, key).await {
        return Ok(None);
    }
    match key.code {
        KeyCode::Enter if modifiers.contains(KeyModifiers::SHIFT) => {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                |editor| editor.insert("\n"),
            );
        }
        // The terminal's own paste gesture arrives as Event::Paste;
        // Ctrl+V and Alt+V read the desktop clipboard when the terminal
        // forwards them as keys instead.
        KeyCode::Char('v')
            if modifiers == KeyModifiers::CONTROL || modifiers == KeyModifiers::ALT =>
        {
            paste_clipboard(composer, conversation, notice, persistence, service);
        }
        // Ctrl+J is the LF key most terminals send distinctly on every
        // platform, including where Shift+Enter is indistinguishable.
        KeyCode::Char('j') if modifiers == KeyModifiers::CONTROL => {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                |editor| editor.insert("\n"),
            );
        }
        // An empty prompt gives Enter to the selected item. Space is
        // never swallowed: it is the first character of a prompt.
        KeyCode::Enter
            if modifiers.is_empty()
                && composer.draft_is_empty(conversation.session.as_ref())
                && conversation.transcript.toggle_focused() => {}
        // Reference keymap `composer.steer`: F6, Ctrl+Enter and Alt+Enter.
        // An empty composer steers the next queued prompt instead.
        KeyCode::Enter if modifiers.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) => {
            return Ok(Some(ComposerAction::Steer));
        }
        KeyCode::F(6) => return Ok(Some(ComposerAction::Steer)),
        // A backslash right before plain Enter turns into a newline:
        // the fallback that works in every terminal.
        KeyCode::Enter
            if modifiers.is_empty()
                && composer.draft_ends_with_backslash(conversation.session.as_ref()) =>
        {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                |editor| {
                    editor.backspace();
                    editor.insert("\n")
                },
            );
        }
        KeyCode::Enter => return Ok(Some(ComposerAction::Submit)),
        KeyCode::Char('f') if modifiers.contains(KeyModifiers::CONTROL) => {
            screen.base_for_overlay();
            screen.route = Route::Search(Editor::with_text(screen.search.clone()));
        }
        KeyCode::Char('g' | 'G') if modifiers.contains(KeyModifiers::CONTROL) => {
            super::session::find(
                screen,
                conversation,
                notice,
                if modifiers.contains(KeyModifiers::SHIFT) {
                    FindDirection::Backward
                } else {
                    FindDirection::Forward
                },
            );
        }
        KeyCode::Esc if key.kind == KeyEventKind::Press && modifiers.is_empty() => {
            // A working session, root or child, is stopped first. The
            // child stays in view; an idle child returns to its parent.
            if conversation
                .activity()
                .is_some_and(SessionActivity::is_working)
            {
                return Ok(Some(ComposerAction::Interrupt));
            } else if conversation.parent.is_some() {
                return Ok(Some(ComposerAction::ReturnToParent));
            } else if !composer.draft_is_empty(conversation.session.as_ref()) {
                // Double Esc clears the draft; the first press only arms.
                let armed = composer
                    .esc_armed
                    .is_some_and(|at| at.elapsed() <= Duration::from_millis(800));
                if armed {
                    composer.esc_armed = None;
                    composer.edit(
                        conversation.session.as_ref(),
                        service,
                        persistence,
                        |editor| {
                            editor.set_text(String::new());
                            true
                        },
                    );
                } else {
                    composer.esc_armed = Some(Instant::now());
                    notice.set_info("Esc again to clear the draft");
                }
            } else {
                // Double Esc while idle opens the rewind picker,
                // matching the native TUI. The first press only arms;
                // a working session never reaches this branch, so
                // Esc Esc there interrupts twice and opens nothing.
                let armed = composer
                    .esc_armed
                    .is_some_and(|at| at.elapsed() <= Duration::from_millis(800));
                if armed {
                    composer.esc_armed = None;
                    return Ok(Some(ComposerAction::OpenRewind));
                }
                composer.esc_armed = Some(Instant::now());
                notice.set_info("Esc again to open rewind");
            }
        }
        KeyCode::Left
            if modifiers.is_empty()
                && conversation
                    .session
                    .as_ref()
                    .and_then(|session| composer.drafts.get(session))
                    .is_none_or(|draft| draft.editor.text().is_empty()) =>
        {
            return Ok(Some(ComposerAction::OpenOverview));
        }
        KeyCode::F(3) => {
            screen.detailed = !screen.detailed;
            conversation.project(screen.detailed);
        }
        KeyCode::Char('o') if modifiers.contains(KeyModifiers::CONTROL) => {
            screen.detailed = !screen.detailed;
            conversation.project(screen.detailed);
        }
        KeyCode::Char('p') if modifiers.contains(KeyModifiers::ALT) => {
            return Ok(Some(ComposerAction::OpenCatalog(CatalogKind::Model)));
        }
        KeyCode::Char('e') if modifiers.contains(KeyModifiers::ALT) => {
            let backwards = modifiers.contains(KeyModifiers::SHIFT);
            return Ok(Some(ComposerAction::CycleEffort(if backwards {
                -1
            } else {
                1
            })));
        }
        // Plain Up/Down first move within a multi-line draft; only at
        // the first/last visual row do they walk history.
        KeyCode::Up | KeyCode::Down
            if modifiers.is_empty()
                && !composer.draft_is_empty(conversation.session.as_ref())
                && conversation
                    .session
                    .as_ref()
                    .and_then(|session| composer.drafts.get_mut(session))
                    .is_some_and(|draft| {
                        draft.editor.move_vertical(
                            if key.code == KeyCode::Down {
                                VerticalStep::Down
                            } else {
                                VerticalStep::Up
                            },
                            composer.composer_width.max(1),
                        )
                    }) => {}
        // Reference keymap: Ctrl+Up/Down select transcript items; plain
        // Up/Down and Ctrl+P/N walk prompt history.
        KeyCode::Up | KeyCode::Down if modifiers.contains(KeyModifiers::CONTROL) => {
            let area = conversation.transcript_area;
            let step = if key.code == KeyCode::Up {
                FocusStep::Previous
            } else {
                FocusStep::Next
            };
            conversation
                .transcript
                .move_focus(step, area.width, area.height);
        }
        // ↓ on an empty draft focuses the agent list (C3-04), replacing
        // the old ↓ jobs panel. ↓ browsing history forwards history.
        KeyCode::Down
            if modifiers.is_empty()
                && composer.draft_is_empty(conversation.session.as_ref())
                && !super::super::draw::agent_rows(conversation).is_empty() =>
        {
            return Ok(Some(ComposerAction::FocusAgents));
        }
        KeyCode::Down
            if modifiers.is_empty()
                && !composer.browsing_history(conversation.session.as_ref()) =>
        {
            return Ok(Some(ComposerAction::RefreshJobs));
        }
        // Reference `recallQueuedUp`: Up on an empty composer edits the
        // newest queued prompt, and walks history when nothing is queued.
        KeyCode::Up
            if modifiers.is_empty() && composer.draft_is_empty(conversation.session.as_ref()) =>
        {
            return Ok(Some(ComposerAction::RecallNewestQueued));
        }
        KeyCode::Up | KeyCode::Down if modifiers.is_empty() => {
            super::session::history(
                composer,
                conversation,
                persistence,
                if key.code == KeyCode::Up {
                    Page::Older
                } else {
                    Page::Newest
                },
            );
        }
        KeyCode::Char('p' | 'n') if modifiers == KeyModifiers::CONTROL => {
            super::session::history(
                composer,
                conversation,
                persistence,
                if key.code == KeyCode::Char('p') {
                    Page::Older
                } else {
                    Page::Newest
                },
            );
        }
        KeyCode::F(8) => conversation.transcript.toggle_top(),
        KeyCode::F(10) => return Ok(Some(ComposerAction::OpenCatalog(CatalogKind::Model))),
        KeyCode::F(11) => return Ok(Some(ComposerAction::OpenCatalog(CatalogKind::Agent))),
        KeyCode::Char('?')
            if modifiers.is_empty() && composer.draft_is_empty(conversation.session.as_ref()) =>
        {
            screen.open_help();
        }
        KeyCode::Char('b') if modifiers == KeyModifiers::CONTROL => {
            return Ok(Some(ComposerAction::BackgroundTools));
        }
        KeyCode::F(12) if modifiers.contains(KeyModifiers::SHIFT) => {
            return Ok(Some(ComposerAction::BackgroundTools));
        }
        KeyCode::F(12) => return Ok(Some(ComposerAction::OpenJobs)),
        KeyCode::F(4)
            if conversation
                .session
                .as_ref()
                .is_none_or(|session| !permissions.interaction_pending.contains(session)) =>
        {
            // The picker lists the requests of the displayed session's
            // tree, including dismissed ones. Other trees stay out.
            return Ok(Some(ComposerAction::OpenRequests));
        }
        KeyCode::PageUp if modifiers.contains(KeyModifiers::CONTROL) => {
            if let Some(session) = conversation.session.clone() {
                if conversation.session_history_error().is_some() {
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
                        notice.set_error(
                                "History retry unavailable \u{b7} could not resolve the current session target",
                            );
                    }
                    if let (Some(handle), Some(target)) = (handle, target) {
                        effects.refresh_session(handle, target, session);
                    }
                } else {
                    // The shared guarded path, not a bare load: one
                    // page at a time, registered for failure.
                    return Ok(Some(ComposerAction::LoadOlder));
                }
            }
        }
        KeyCode::PageUp | KeyCode::PageDown => {
            let area = conversation.transcript_area;
            let page = i64::from(area.height.saturating_sub(1).max(1));
            let rows = if key.code == KeyCode::PageUp {
                page
            } else {
                -page
            };
            conversation.selection = None;
            conversation
                .transcript
                .scroll(rows, area.width, area.height);
            return Ok(Some(ComposerAction::MaybeLoadOlder));
        }
        KeyCode::End if modifiers.contains(KeyModifiers::CONTROL) => {
            conversation.transcript.jump_to_tail()
        }
        KeyCode::Char('a') if modifiers == KeyModifiers::CONTROL => {
            composer.move_cursor(conversation.session.as_ref(), Editor::home);
        }
        KeyCode::Char('e') if modifiers == KeyModifiers::CONTROL => {
            composer.move_cursor(conversation.session.as_ref(), Editor::end);
        }
        KeyCode::Char('k') if modifiers == KeyModifiers::CONTROL => {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                Editor::kill_to_line_end,
            );
        }
        KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                Editor::kill_to_line_start,
            );
        }
        KeyCode::Char('w') if modifiers == KeyModifiers::CONTROL => {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                Editor::delete_word_before,
            );
        }
        KeyCode::Backspace
            if modifiers.contains(KeyModifiers::ALT) || modifiers == KeyModifiers::CONTROL =>
        {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                Editor::delete_word_before,
            );
        }
        KeyCode::Char('d') if modifiers.contains(KeyModifiers::ALT) => {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                Editor::delete_word_after,
            );
        }
        KeyCode::Delete if modifiers == KeyModifiers::CONTROL => {
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                Editor::delete_word_after,
            );
        }
        KeyCode::Char('b') if modifiers.contains(KeyModifiers::ALT) => {
            composer.move_cursor(conversation.session.as_ref(), Editor::move_word_left);
        }
        KeyCode::Char('f') if modifiers.contains(KeyModifiers::ALT) => {
            composer.move_cursor(conversation.session.as_ref(), Editor::move_word_right);
        }
        KeyCode::Left if modifiers.contains(KeyModifiers::CONTROL) => {
            composer.move_cursor(conversation.session.as_ref(), Editor::move_word_left);
        }
        KeyCode::Right if modifiers.contains(KeyModifiers::CONTROL) => {
            composer.move_cursor(conversation.session.as_ref(), Editor::move_word_right);
        }
        KeyCode::Left => composer.move_cursor(conversation.session.as_ref(), Editor::move_left),
        KeyCode::Right => composer.move_cursor(conversation.session.as_ref(), Editor::move_right),
        KeyCode::Home => composer.move_cursor(conversation.session.as_ref(), Editor::home),
        KeyCode::End => composer.move_cursor(conversation.session.as_ref(), Editor::end),
        KeyCode::Backspace => composer.edit(
            conversation.session.as_ref(),
            service,
            persistence,
            Editor::backspace,
        ),
        KeyCode::Delete => composer.edit(
            conversation.session.as_ref(),
            service,
            persistence,
            Editor::delete,
        ),
        KeyCode::Char('[' | ']')
            if modifiers.is_empty()
                && conversation
                    .session
                    .as_ref()
                    .and_then(|session| composer.drafts.get(session))
                    .is_none_or(|draft| draft.editor.text().is_empty()) =>
        {
            conversation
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
            // Enhanced terminals report Shift+letter as the lowercase
            // character plus SHIFT; legacy terminals send the uppercase
            // character already. Uppercasing only lowercase characters
            // under Shift keeps both paths, Caps Lock and Shift+punctuation
            // unchanged.
            let inserted = if modifiers.contains(KeyModifiers::SHIFT) {
                ch.to_uppercase().collect::<String>()
            } else {
                ch.to_string()
            };
            conversation.transcript.clear_focus();
            composer.edit(
                conversation.session.as_ref(),
                service,
                persistence,
                |editor| editor.insert(&inserted),
            );
        }
        _ => {}
    }
    Ok(None)
}

/// A shell operation a composer key chose. The leaf decides the key
/// transition; the router in the shell runs the operation, because each
/// one reaches the whole app (a prompt dispatch, a session switch, a job
/// refresh) rather than the domains a key handler holds.
pub(in crate::app::shell) enum ComposerAction {
    Steer,
    Submit,
    Interrupt,
    ReturnToParent,
    OpenRewind,
    OpenOverview,
    OpenCatalog(CatalogKind),
    CycleEffort(isize),
    /// Ask the queue to recall its newest prompt; on refusal the
    /// router falls back to prompt history, as the key guard did.
    RecallNewestQueued,
    FocusAgents,
    RefreshJobs,
    OpenJobs,
    OpenRequests,
    BackgroundTools,
    LoadOlder,
    MaybeLoadOlder,
}
