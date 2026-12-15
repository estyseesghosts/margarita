//! Terminal input routing: one key reaches the route that owns it.
//!
//! The router translates a key or mouse event into exactly one route
//! handler. It owns no presentation state and never looks up a completion's
//! target from the current route.

use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use identity::LocationKey;
use identity::ServerId;
use runtime::SessionActivity;
use std::time::Duration;
use std::time::Instant;
use tokio::task::JoinSet;

use crate::catalog::CatalogKind;
use crate::editor::Editor;
use crate::rewind::RewindMode;
use crate::service::ClientService;
use margarita_transcript::FocusStep;

use super::App;
use super::Completion;
use super::Route;

impl App {
    pub(super) async fn key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        server: ServerId,
        location: &LocationKey,
        key: KeyEvent,
    ) -> Result<()> {
        // Any key other than Esc disarms double-esc draft clearing. The
        // loop's disarm_exit also covers this, but direct key() callers
        // (tests, ctrl_c path) need the same rule here.
        if key.code != KeyCode::Esc {
            self.composer.esc_armed = None;
        }
        let exporting = matches!(self.screen.route, Route::Export(_));
        if let Route::Search(editor) | Route::Export(editor) = &mut self.screen.route {
            return match key.code {
                KeyCode::Esc => {
                    self.screen.close_overlay();
                    Ok(())
                }
                KeyCode::Enter if exporting => {
                    let destination = editor.text().to_owned();
                    self.export_to(service, effects, &destination)
                }
                KeyCode::Enter => {
                    self.screen.search = editor.text().to_owned();
                    self.screen.close_overlay();
                    self.find(false);
                    Ok(())
                }
                KeyCode::Backspace => {
                    editor.backspace();
                    Ok(())
                }
                KeyCode::Delete => {
                    editor.delete();
                    Ok(())
                }
                KeyCode::Left => {
                    editor.move_left();
                    Ok(())
                }
                KeyCode::Right => {
                    editor.move_right();
                    Ok(())
                }
                KeyCode::Home => {
                    editor.home();
                    Ok(())
                }
                KeyCode::End => {
                    editor.end();
                    Ok(())
                }
                KeyCode::Char(ch)
                    if !ch.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
                {
                    editor.insert(ch.encode_utf8(&mut [0; 4]));
                    Ok(())
                }
                _ => Ok(()),
            };
        }
        if matches!(self.screen.route, Route::Question(_)) {
            return self.question_key(service, effects, key);
        }
        if matches!(self.screen.route, Route::Catalog(_)) {
            return self.catalog_key(service, effects, key);
        }
        if matches!(self.screen.route, Route::Permission(_)) {
            return self.permission_key(service, effects, key);
        }
        if matches!(self.screen.route, Route::Requests) {
            return self.requests_key(key);
        }
        if matches!(self.screen.route, Route::Queue) {
            return self.queue_key(service, effects, key);
        }
        if matches!(self.screen.route, Route::Review(_)) {
            return self.review_key(service, effects, key);
        }
        if matches!(self.screen.route, Route::Usage) {
            if key.code == KeyCode::Esc {
                self.screen.close_overlay();
            }
            return Ok(());
        }
        if matches!(self.screen.route, Route::History(_)) {
            return self.history_key(service, key).await;
        }
        if matches!(self.screen.route, Route::Plan(_)) {
            if key.code == KeyCode::Esc {
                self.screen.close_overlay();
            }
            return Ok(());
        }
        if matches!(self.screen.route, Route::Rewind(_)) {
            return self.rewind_key(service, effects, key).await;
        }
        if key.code == KeyCode::F(1) {
            self.screen.open_help();
            return Ok(());
        }
        if matches!(self.screen.route, Route::Help) {
            match key.code {
                KeyCode::Esc => {
                    self.screen.close_overlay();
                }
                KeyCode::Up => self.screen.help_scroll = self.screen.help_scroll.saturating_sub(1),
                KeyCode::Down => {
                    self.screen.help_scroll = self
                        .screen
                        .help_scroll
                        .saturating_add(1)
                        .min(self.help_scroll_max());
                }
                KeyCode::PageUp => {
                    self.screen.help_scroll = self.screen.help_scroll.saturating_sub(10)
                }
                KeyCode::PageDown => {
                    self.screen.help_scroll = self
                        .screen
                        .help_scroll
                        .saturating_add(10)
                        .min(self.help_scroll_max());
                }
                _ => {}
            }
            return Ok(());
        }
        if matches!(self.screen.route, Route::Status) {
            match key.code {
                KeyCode::Esc => self.screen.close_overlay(),
                KeyCode::Up => {
                    self.screen.status_scroll = self.screen.status_scroll.saturating_sub(1)
                }
                KeyCode::Down => {
                    self.screen.status_scroll = self
                        .screen
                        .status_scroll
                        .saturating_add(1)
                        .min(self.status_scroll_max());
                }
                KeyCode::PageUp => {
                    self.screen.status_scroll = self.screen.status_scroll.saturating_sub(10)
                }
                KeyCode::PageDown => {
                    self.screen.status_scroll = self
                        .screen
                        .status_scroll
                        .saturating_add(10)
                        .min(self.status_scroll_max());
                }
                _ => {}
            }
            return Ok(());
        }
        if key.code == KeyCode::F(2) {
            self.conversation.initial = None;
            self.screen.fresh = false;
            let _ = service.coordinator_mut().invalidate_navigation();
            self.screen.route = if matches!(self.screen.route, Route::Overview)
                && self.conversation.session.is_some()
            {
                Route::Conversation
            } else {
                if let Some(session) = &self.conversation.session {
                    self.overview.view.select_session(session);
                }
                Route::Overview
            };
            return Ok(());
        }
        if matches!(self.screen.route, Route::Overview) {
            return self
                .overview_key(service, effects, server, location, key)
                .await;
        }
        if matches!(self.screen.route, Route::Jobs) {
            match key.code {
                KeyCode::Esc if self.jobs.detail_open() => self.jobs.set_detail_open(false),
                KeyCode::Esc | KeyCode::F(12) => self.screen.close_overlay(),
                KeyCode::Enter if !self.jobs.detail_open() => {
                    // Enter opens detail; for a child job detail's Enter opens the child.
                    if self
                        .jobs
                        .selected_job()
                        .is_some_and(|j| j.kind == "subagent" && j.child_session_id.is_some())
                    {
                        self.open_child(service).await?;
                    } else {
                        self.jobs.set_detail_open(true);
                    }
                }
                KeyCode::Enter => {
                    if self
                        .jobs
                        .selected_job()
                        .is_some_and(|j| j.kind == "subagent" && j.child_session_id.is_some())
                    {
                        self.open_child(service).await?;
                    }
                }
                KeyCode::Char('x' | 'X') => {
                    let job = self.jobs.selected_job().cloned();
                    let result = match &job {
                        Some(job) if crate::jobs::can_kill_shell(job) => {
                            self.kill_shell(service, effects, job)
                        }
                        _ => self.stop_selected_child(service, effects),
                    };
                    if let Err(error) = result {
                        self.notice_error(error.to_string());
                    }
                }
                KeyCode::Up => self.jobs.move_selection(-1),
                KeyCode::Down => self.jobs.move_selection(1),
                KeyCode::PageUp => self.jobs.scroll_output(-10),
                KeyCode::PageDown => self.jobs.scroll_output(10),
                _ => {}
            }
            return Ok(());
        }
        if self.catalog.agent_focus.is_some()
            && matches!(self.screen.route, Route::Conversation)
            && self.agent_key(service, effects, key).await?
        {
            return Ok(());
        }
        if key.code == KeyCode::F(9) {
            if self.changes_open {
                self.close_changes();
            } else {
                self.request_changes(service, effects, None)?;
            }
            return Ok(());
        }
        // Ctrl+Shift+Tab cycles the permission mode where the terminal
        // reports it distinctly (BackTab carrying CONTROL, which the
        // disambiguation flags in main.rs ask supporting terminals to
        // send). Plain Shift+Tab still cycles the agent below; where
        // the encoding cannot tell the two apart nothing changes.
        if matches!(self.screen.route, Route::Conversation)
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && (key.code == KeyCode::BackTab
                || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT)))
        {
            self.cycle_permissions(service, effects)?;
            return Ok(());
        }
        if matches!(self.screen.route, Route::Conversation)
            && (key.code == KeyCode::BackTab
                || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT)))
        {
            let backwards = key.modifiers.contains(KeyModifiers::ALT);
            self.cycle_agent(service, effects, if backwards { -1 } else { 1 })?;
            return Ok(());
        }
        if self.changes_open
            && key.code == KeyCode::Tab
            && self.conversation.transcript_area.width > 0
        {
            self.changes_focused = !self.changes_focused;
            return Ok(());
        }
        if self.changes_open && self.changes_focused {
            match key.code {
                KeyCode::Esc => self.close_changes(),
                KeyCode::Up => self.changes.move_file(-1),
                KeyCode::Down => self.changes.move_file(1),
                KeyCode::PageUp => self.changes.scroll_hunks(-10),
                KeyCode::PageDown => self.changes.scroll_hunks(10),
                _ => {}
            }
            return Ok(());
        }
        let modifiers = key.modifiers;
        if self.completion_key(service, key).await {
            return Ok(());
        }
        match key.code {
            KeyCode::Enter if modifiers.contains(KeyModifiers::SHIFT) => {
                self.edit(service, |editor| editor.insert("\n"));
            }
            // Ctrl+J is the LF key most terminals send distinctly on every
            // platform, including where Shift+Enter is indistinguishable.
            KeyCode::Char('j') if modifiers == KeyModifiers::CONTROL => {
                self.edit(service, |editor| editor.insert("\n"));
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
                self.edit(service, |editor| {
                    editor.backspace();
                    editor.insert("\n")
                });
            }
            KeyCode::Enter => self.submit(service, effects, false).await?,
            KeyCode::Char('f') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.screen.base_for_overlay();
                self.screen.route = Route::Search(Editor::with_text(self.screen.search.clone()));
            }
            KeyCode::Char('g' | 'G') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.find(modifiers.contains(KeyModifiers::SHIFT));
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
                        self.edit(service, |editor| {
                            editor.set_text(String::new());
                            true
                        });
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
                self.project();
            }
            KeyCode::Char('o') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.screen.detailed = !self.screen.detailed;
                self.project();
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
                    && !self.agent_rows().is_empty() =>
            {
                self.refresh_jobs();
                self.catalog.agent_focus = Some(0);
            }
            KeyCode::Down if modifiers.is_empty() && !self.browsing_history() => {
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
                self.history(key.code == KeyCode::Up).await?;
            }
            KeyCode::Char('p' | 'n') if modifiers == KeyModifiers::CONTROL => {
                self.history(key.code == KeyCode::Char('p')).await?;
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
                    if self.session_history_error().is_some() {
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
                            effects.spawn(async move {
                                let text = match handle.refresh_session(target).await {
                                    Ok(_) => super::Notice::info(String::new()),
                                    Err(error) => super::Notice::error(error.to_string()),
                                };
                                Completion::Notice {
                                    session: Some(session),
                                    text,
                                }
                            });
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
                self.move_cursor(Editor::home);
            }
            KeyCode::Char('e') if modifiers == KeyModifiers::CONTROL => {
                self.move_cursor(Editor::end);
            }
            KeyCode::Char('k') if modifiers == KeyModifiers::CONTROL => {
                self.edit(service, Editor::kill_to_line_end);
            }
            KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => {
                self.edit(service, Editor::kill_to_line_start);
            }
            KeyCode::Char('w') if modifiers == KeyModifiers::CONTROL => {
                self.edit(service, Editor::delete_word_before);
            }
            KeyCode::Backspace
                if modifiers.contains(KeyModifiers::ALT) || modifiers == KeyModifiers::CONTROL =>
            {
                self.edit(service, Editor::delete_word_before);
            }
            KeyCode::Char('d') if modifiers.contains(KeyModifiers::ALT) => {
                self.edit(service, Editor::delete_word_after);
            }
            KeyCode::Delete if modifiers == KeyModifiers::CONTROL => {
                self.edit(service, Editor::delete_word_after);
            }
            KeyCode::Char('b') if modifiers.contains(KeyModifiers::ALT) => {
                self.move_cursor(Editor::move_word_left);
            }
            KeyCode::Char('f') if modifiers.contains(KeyModifiers::ALT) => {
                self.move_cursor(Editor::move_word_right);
            }
            KeyCode::Left if modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_cursor(Editor::move_word_left);
            }
            KeyCode::Right if modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_cursor(Editor::move_word_right);
            }
            KeyCode::Left => self.move_cursor(Editor::move_left),
            KeyCode::Right => self.move_cursor(Editor::move_right),
            KeyCode::Home => self.move_cursor(Editor::home),
            KeyCode::End => self.move_cursor(Editor::end),
            KeyCode::Backspace => self.edit(service, Editor::backspace),
            KeyCode::Delete => self.edit(service, Editor::delete),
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
                self.edit(service, |editor| editor.insert(ch.encode_utf8(&mut [0; 4])));
            }
            _ => {}
        }
        Ok(())
    }
}
