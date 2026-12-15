//! Overlay keys: the bounded popups that own the foreground, and the
//! editors they contain.

use crate::app::shell::effects::Effects;
use anyhow::Context;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;

use crate::app::dispatches::Settling;
use crate::app::dispatches::SettlingKind;
use crate::app::notice::Notice;
use crate::app::screen::Route;
use crate::app::shell::RevertStep;
use crate::history::HistoryAction;
use crate::rewind::FilesChoice;
use crate::rewind::RewindAction;
use crate::service::ClientService;
use runtime::CommandOutcome;

use super::super::App;
use super::super::Completion;
use crate::app::shell::operations::esc_clear_should_close;
use crate::app::shell::operations::target_rewind_model;

impl App {
    /// Keys owned by the native review target picker.
    pub(in crate::app::shell) fn review_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        let action = {
            let Route::Review(picker) = &mut self.screen.route else {
                return Ok(());
            };
            picker.handle_key(key)
        };
        match action {
            crate::review::ReviewAction::Cancel => self.screen.close_overlay(),
            crate::review::ReviewAction::Unhandled | crate::review::ReviewAction::Moved => {}
            crate::review::ReviewAction::Accept => {
                if key.kind != KeyEventKind::Press {
                    return Ok(());
                }
                let target = {
                    let Route::Review(picker) = &self.screen.route else {
                        return Ok(());
                    };
                    picker.target()
                };
                let target = match target {
                    Ok(target) => target,
                    Err(reason) => {
                        self.notice_error(reason);
                        return Ok(());
                    }
                };
                let session = self
                    .conversation
                    .session
                    .clone()
                    .context("select a session first")?;
                let snapshot = service
                    .snapshot(session.server())
                    .context("waiting for the server snapshot")?;
                anyhow::ensure!(
                    snapshot.status == runtime::ConnectionStatus::Ready,
                    "the harness is not connected"
                );
                let captured = snapshot
                    .active
                    .as_ref()
                    .filter(|active| active.key == session)
                    .map(|active| active.target.clone())
                    .context("the session is not the loaded conversation")?;
                let handle = service
                    .coordinator()
                    .servers()
                    .handle(session.server())
                    .cloned()
                    .context("the harness is not attached")?;
                self.screen.close_overlay();
                self.notice_info("Starting native review…");
                let target_session = session.clone();
                effects.spawn(async move {
                    let text = match handle.start_confirmed_review(captured, target).await {
                        Ok(CommandOutcome::Succeeded) => Notice::info("Review started".to_owned()),
                        Ok(
                            CommandOutcome::Rejected { reason }
                            | CommandOutcome::NotAdmitted { reason }
                            | CommandOutcome::LocalOverload { reason }
                            | CommandOutcome::Stale { reason },
                        ) => Notice::error(format!("Review not started · {reason}")),
                        Ok(CommandOutcome::Unknown { reason }) => {
                            Notice::error(format!("Review start unknown · {reason}"))
                        }
                        Ok(_) => Notice::error("Review start not confirmed".to_owned()),
                        Err(error) => Notice::error(format!("Review failed · {error}")),
                    };
                    Completion::Notice {
                        session: Some(target_session),
                        text,
                    }
                });
            }
        }
        Ok(())
    }

    /// Opens the bounded usage popup over the current conversation and reads
    /// the account's own usage windows without changing anything.
    /// Handles one key while the history picker owns the foreground.
    pub(in crate::app::shell) async fn history_key(
        &mut self,
        service: &mut ClientService,
        key: KeyEvent,
    ) -> Result<()> {
        let action = {
            let Route::History(view) = &mut self.screen.route else {
                return Ok(());
            };
            view.handle_key(key)
        };
        match action {
            HistoryAction::Cancel => self.screen.close_overlay(),
            HistoryAction::Accept if key.kind == KeyEventKind::Press => {
                let selected = {
                    let Route::History(view) = &self.screen.route else {
                        return Ok(());
                    };
                    view.selected().map(str::to_owned)
                };
                if let (Some(text), Some(session)) = (selected, self.conversation.session.clone()) {
                    self.edit_session(service, &session, |editor| {
                        editor.set_text(text);
                        true
                    });
                }
                self.screen.close_overlay();
            }
            _ => {}
        }
        Ok(())
    }

    /// Opens the staged rewind or turn-removal picker at the loaded history.
    ///
    /// The two modes are different operations with different gates.
    /// Staged rewind needs `Feature::Rewind` and a reported rewind
    /// model that goes through the backend stage (staged files or
    /// fork checkpoint); turn removal needs `Feature::HistoryRevert`
    /// and the reported history-revert model. No harness offers turn
    /// removal through rewind alone, and help hides `/revert` on
    /// exactly that rule. A harness that reports no rewind model
    /// opens neither picker, and the refusal names the missing gate.
    /// Handles one key while the rewind/revert picker owns the foreground.
    pub(in crate::app::shell) async fn rewind_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        let action = {
            let Route::Rewind(view) = &mut self.screen.route else {
                return Ok(());
            };
            view.handle_key(key)
        };
        match action {
            RewindAction::Moved => self.start_rewind_preview(service, effects)?,
            RewindAction::Stage => {
                let boundary = {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    view.stageable_boundary()
                };
                let Some(boundary) = boundary else {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        view.set_status(
                            "The file preview must be shown before staging.".to_owned(),
                            None,
                        );
                    }
                    return Ok(());
                };
                let target_session = {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    view.review().session().clone()
                };
                let rewind_model = target_rewind_model(service, &target_session);
                {
                    let Route::Rewind(view) = &mut self.screen.route else {
                        return Ok(());
                    };
                    if view.files_choice() == FilesChoice::ConversationOnly
                        && rewind_model != harness_api::RewindModel::ForkCheckpoint
                    {
                        view.refuse_with_status(
                            "Conversation-only rewind is available only on fork-checkpoint harnesses."
                                .to_owned(),
                        );
                        return Ok(());
                    }
                }
                if !client_core::RewindRoute::from_model(rewind_model).uses_backend_stage() {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        view.set_status(
                            "rewind is unavailable on this harness: it reports no staged rewind model"
                                .to_owned(),
                            None,
                        );
                    }
                    return Ok(());
                }
                let prepared = {
                    let Route::Rewind(view) = &mut self.screen.route else {
                        return Ok(());
                    };
                    let options = match view.files_choice() {
                        FilesChoice::Restore => harness_api::RewindOptions::default(),
                        FilesChoice::ConversationOnly => {
                            harness_api::RewindOptions::conversation_only()
                        }
                    };
                    match service.coordinator_mut().prepare_revert_stage_with_options(
                        view.review(),
                        boundary.clone(),
                        rewind_model,
                        options,
                    ) {
                        Some(Ok(prepared)) => Some(prepared),
                        Some(Err(error)) => {
                            view.set_status(error.to_string(), None);
                            None
                        }
                        None => {
                            view.set_status(
                                "The selection changed after its preview.".to_owned(),
                                None,
                            );
                            None
                        }
                    }
                };
                if let Some(prepared) = prepared {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    let session = view.review().session().clone();
                    if let Route::Rewind(view) = &mut self.screen.route {
                        view.set_status("Staging the selected revert…".to_owned(), None);
                        view.begin_stage();
                    }
                    let settling_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Revert {
                            session,
                            step: RevertStep::Stage(boundary),
                            result: prepared.dispatch().await,
                        }
                    });
                    self.dispatches.track(
                        task.id(),
                        Settling {
                            session: Some(settling_session),
                            kind: SettlingKind::RewindStage,
                        },
                    );
                }
            }
            RewindAction::ScopeToggled => self.start_rewind_preview(service, effects)?,
            RewindAction::Commit => {
                self.dispatch_rewind_commit(service, effects, None)?;
            }
            RewindAction::ForceRetry => {
                // Force, with the files mode the stage was made under:
                // a conversation-only stage retries as conversation-only.
                let (options, owner) = {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    let owner = view.review().session().clone();
                    let options = match view.staged_choice().unwrap_or_else(|| view.files_choice())
                    {
                        FilesChoice::Restore => harness_api::RewindOptions::restoring(true),
                        FilesChoice::ConversationOnly => harness_api::RewindOptions {
                            force: true,
                            files: harness_api::RewindFiles::ConversationOnly,
                        },
                    };
                    (options, owner)
                };
                if target_rewind_model(service, &owner) != harness_api::RewindModel::ForkCheckpoint
                {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        view.refuse_with_status(
                            "Forced rewind retry is available only on fork-checkpoint harnesses."
                                .to_owned(),
                        );
                    }
                    return Ok(());
                }
                self.dispatch_rewind_commit(service, effects, Some(options))?;
            }
            RewindAction::Clear => {
                let session = {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    view.review().session().clone()
                };
                let prepared = service
                    .coordinator_mut()
                    .prepare_revert_clear_reported(&session)?;
                if let Route::Rewind(view) = &mut self.screen.route {
                    view.begin_clear();
                }
                let settling_session = session.clone();
                let task = effects.spawn(async move {
                    Completion::Revert {
                        session,
                        step: RevertStep::Clear,
                        result: prepared.dispatch().await,
                    }
                });
                self.dispatches.track(
                    task.id(),
                    Settling {
                        session: Some(settling_session),
                        kind: SettlingKind::RewindClear,
                    },
                );
            }
            RewindAction::Remove => {
                let session = {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    view.review().session().clone()
                };
                let before = {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    view.review()
                        .selected()
                        .map(|boundary| boundary.message.clone())
                };
                let Some(before) = before else {
                    return Ok(());
                };
                let target = service.coordinator().action_target(&session)?;
                let confirmed =
                    client_core::PendingHistoryRevert::new(target.clone(), before.clone())
                        .confirm(&target);
                let Some((target, before)) = confirmed else {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        view.set_status(
                            "The conversation changed; nothing was removed.".to_owned(),
                            None,
                        );
                    }
                    return Ok(());
                };
                let handle = service
                    .coordinator()
                    .servers()
                    .handle(session.server())
                    .context("the session’s server is detached")?
                    .clone();
                if let Route::Rewind(view) = &mut self.screen.route {
                    view.set_status("Removing the selected turns…".to_owned(), None);
                    view.begin_remove();
                }
                let settling_session = session.clone();
                let task = effects.spawn(async move {
                    let result = handle
                        .revert_history(target, before)
                        .await
                        .map_err(|error| error.to_string());
                    Completion::HistoryRevert { session, result }
                });
                self.dispatches.track(
                    task.id(),
                    Settling {
                        session: Some(settling_session),
                        kind: SettlingKind::RewindRemove,
                    },
                );
            }
            RewindAction::Cancel => {
                let staged = {
                    let Route::Rewind(view) = &self.screen.route else {
                        return Ok(());
                    };
                    view.staged().cloned()
                };
                if staged.is_some() {
                    // A clear must not race an in-flight commit; keep
                    // the picker (and its stage) open instead.
                    let committing =
                        matches!(&self.screen.route, Route::Rewind(view) if view.committing());
                    if committing {
                        if let Route::Rewind(view) = &mut self.screen.route {
                            let staged = staged.clone();
                            view.set_status("Committing the staged revert…".to_owned(), staged);
                        }
                        return Ok(());
                    }
                    let session = {
                        let Route::Rewind(view) = &self.screen.route else {
                            return Ok(());
                        };
                        view.review().session().clone()
                    };
                    let prepared = service
                        .coordinator_mut()
                        .prepare_revert_clear_reported(&session);
                    let close_after = esc_clear_should_close(true, prepared.is_ok());
                    match prepared {
                        Ok(prepared) => {
                            if let Route::Rewind(view) = &mut self.screen.route {
                                view.begin_clear();
                            }
                            let settling_session = session.clone();
                            let task = effects.spawn(async move {
                                Completion::Revert {
                                    session,
                                    step: RevertStep::Clear,
                                    result: prepared.dispatch().await,
                                }
                            });
                            self.dispatches.track(
                                task.id(),
                                Settling {
                                    session: Some(settling_session),
                                    kind: SettlingKind::RewindClear,
                                },
                            );
                        }
                        Err(error) if !close_after => {
                            // Preparation failed: keep the picker (and the
                            // staged revert) open and say why, instead of
                            // closing over a live stage with no notice.
                            if let Route::Rewind(view) = &mut self.screen.route {
                                let staged = staged.clone();
                                view.set_status(error.to_string(), staged);
                            }
                            return Ok(());
                        }
                        Err(_) => {}
                    }
                }
                self.screen.close_overlay();
            }
            RewindAction::Unhandled => {}
        }
        Ok(())
    }

    /// Handles a key for the bounded overlay routes: their editors,
    /// the popups they delegate to, and the help/status scrolls.
    pub(in crate::app::shell) async fn overlay_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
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
                    super::session::find(
                        &self.screen,
                        &mut self.conversation,
                        &mut self.notice,
                        false,
                    );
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
        Ok(())
    }
}
