//! Overlay keys: the bounded popups that own the foreground, and the
//! editors they contain.

use crate::app::shell::effects::Effects;
use crate::app::shell::operations::Preparation;
use crate::app::shell::operations::Staging;
use crate::app::shell::update::session::FindDirection;
use anyhow::Context;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;

use crate::app::composer::Composer;
use crate::app::conversation::Conversation;
use crate::app::dispatches::Dispatches;
use crate::app::dispatches::Settling;
use crate::app::dispatches::SettlingKind;
use crate::app::notice::Notice;
use crate::app::permissions::Permissions;
use crate::app::persistence::Persistence;
use crate::app::screen::Route;
use crate::app::screen::Screen;
use crate::app::shell::overlay::help_scroll_max;
use crate::app::shell::overlay::status_scroll_max;
use crate::app::shell::queue::queue_key;
use crate::app::shell::queue::Queue;
use crate::app::shell::RevertStep;
use crate::history::HistoryAction;
use crate::rewind::FilesChoice;
use crate::rewind::RewindAction;
use crate::service::ClientService;

use crate::app::shell::operations::dispatch_rewind_commit;
use crate::app::shell::operations::esc_clear_should_close;
use crate::app::shell::operations::start_rewind_preview;
use crate::app::shell::operations::target_rewind_model;

/// Keys owned by the native review target picker.
pub(in crate::app::shell) fn review_key(
    screen: &mut Screen,
    conversation: &Conversation,
    notice: &mut Notice,
    service: &mut ClientService,
    effects: &mut Effects,
    key: KeyEvent,
) -> Result<()> {
    let action = {
        let Route::Review(picker) = &mut screen.route else {
            return Ok(());
        };
        picker.handle_key(key)
    };
    match action {
        crate::review::ReviewAction::Cancel => screen.close_overlay(),
        crate::review::ReviewAction::Unhandled | crate::review::ReviewAction::Moved => {}
        crate::review::ReviewAction::Accept => {
            if key.kind != KeyEventKind::Press {
                return Ok(());
            }
            let target = {
                let Route::Review(picker) = &screen.route else {
                    return Ok(());
                };
                picker.target()
            };
            let target = match target {
                Ok(target) => target,
                Err(reason) => {
                    *notice = Notice::error(reason);
                    return Ok(());
                }
            };
            let session = conversation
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
            screen.close_overlay();
            *notice = Notice::info("Starting native review…".to_owned());
            let target_session = session.clone();
            effects.start_review(handle, captured, target, target_session);
        }
    }
    Ok(())
}

/// Handles one key while the history picker owns the foreground.
pub(in crate::app::shell) async fn history_key(
    screen: &mut Screen,
    conversation: &Conversation,
    composer: &mut Composer,
    persistence: &mut Persistence,
    service: &mut ClientService,
    key: KeyEvent,
) -> Result<()> {
    let action = {
        let Route::History(view) = &mut screen.route else {
            return Ok(());
        };
        view.handle_key(key)
    };
    match action {
        HistoryAction::Cancel => screen.close_overlay(),
        HistoryAction::Accept if key.kind == KeyEventKind::Press => {
            let selected = {
                let Route::History(view) = &screen.route else {
                    return Ok(());
                };
                view.selected().map(str::to_owned)
            };
            if let (Some(text), Some(session)) = (selected, conversation.session.clone()) {
                composer.edit_session(service, persistence, &session, |editor| {
                    editor.set_text(text);
                    true
                });
            }
            screen.close_overlay();
        }
        _ => {}
    }
    Ok(())
}

pub(in crate::app::shell) async fn rewind_key(
    screen: &mut Screen,
    dispatches: &mut Dispatches,
    service: &mut ClientService,
    effects: &mut Effects,
    key: KeyEvent,
) -> Result<()> {
    let action = {
        let Route::Rewind(view) = &mut screen.route else {
            return Ok(());
        };
        view.handle_key(key)
    };
    match action {
        RewindAction::Moved => start_rewind_preview(screen, dispatches, service, effects)?,
        RewindAction::Stage => {
            let boundary = {
                let Route::Rewind(view) = &screen.route else {
                    return Ok(());
                };
                view.stageable_boundary()
            };
            let Some(boundary) = boundary else {
                if let Route::Rewind(view) = &mut screen.route {
                    view.set_status(
                        "The file preview must be shown before staging.".to_owned(),
                        None,
                    );
                }
                return Ok(());
            };
            let target_session = {
                let Route::Rewind(view) = &screen.route else {
                    return Ok(());
                };
                view.review().session().clone()
            };
            let rewind_model = target_rewind_model(service, &target_session);
            {
                let Route::Rewind(view) = &mut screen.route else {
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
                if let Route::Rewind(view) = &mut screen.route {
                    view.set_status(
                        "rewind is unavailable on this harness: it reports no staged rewind model"
                            .to_owned(),
                        None,
                    );
                }
                return Ok(());
            }
            let prepared = {
                let Route::Rewind(view) = &mut screen.route else {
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
                let Route::Rewind(view) = &screen.route else {
                    return Ok(());
                };
                let session = view.review().session().clone();
                if let Route::Rewind(view) = &mut screen.route {
                    view.set_status("Staging the selected revert…".to_owned(), None);
                    view.begin_stage();
                }
                let settling_session = session.clone();
                let task =
                    effects.revert(prepared.dispatch(), session, RevertStep::Stage(boundary));
                dispatches.track(
                    task.id(),
                    Settling {
                        session: Some(settling_session),
                        kind: SettlingKind::RewindStage,
                    },
                );
            }
        }
        RewindAction::ScopeToggled => start_rewind_preview(screen, dispatches, service, effects)?,
        RewindAction::Commit => {
            dispatch_rewind_commit(screen, dispatches, service, effects, None)?;
        }
        RewindAction::ForceRetry => {
            // Force, with the files mode the stage was made under:
            // a conversation-only stage retries as conversation-only.
            let (options, owner) = {
                let Route::Rewind(view) = &screen.route else {
                    return Ok(());
                };
                let owner = view.review().session().clone();
                let options = match view.staged_choice().unwrap_or_else(|| view.files_choice()) {
                    FilesChoice::Restore => harness_api::RewindOptions::restoring(true),
                    FilesChoice::ConversationOnly => harness_api::RewindOptions {
                        force: true,
                        files: harness_api::RewindFiles::ConversationOnly,
                    },
                };
                (options, owner)
            };
            if target_rewind_model(service, &owner) != harness_api::RewindModel::ForkCheckpoint {
                if let Route::Rewind(view) = &mut screen.route {
                    view.refuse_with_status(
                        "Forced rewind retry is available only on fork-checkpoint harnesses."
                            .to_owned(),
                    );
                }
                return Ok(());
            }
            dispatch_rewind_commit(screen, dispatches, service, effects, Some(options))?;
        }
        RewindAction::Clear => {
            let session = {
                let Route::Rewind(view) = &screen.route else {
                    return Ok(());
                };
                view.review().session().clone()
            };
            let prepared = service
                .coordinator_mut()
                .prepare_revert_clear_reported(&session)?;
            if let Route::Rewind(view) = &mut screen.route {
                view.begin_clear();
            }
            let settling_session = session.clone();
            let task = effects.revert(prepared.dispatch(), session, RevertStep::Clear);
            dispatches.track(
                task.id(),
                Settling {
                    session: Some(settling_session),
                    kind: SettlingKind::RewindClear,
                },
            );
        }
        RewindAction::Remove => {
            let session = {
                let Route::Rewind(view) = &screen.route else {
                    return Ok(());
                };
                view.review().session().clone()
            };
            let before = {
                let Route::Rewind(view) = &screen.route else {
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
            let confirmed = client_core::PendingHistoryRevert::new(target.clone(), before.clone())
                .confirm(&target);
            let Some((target, before)) = confirmed else {
                if let Route::Rewind(view) = &mut screen.route {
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
            if let Route::Rewind(view) = &mut screen.route {
                view.set_status("Removing the selected turns…".to_owned(), None);
                view.begin_remove();
            }
            let settling_session = session.clone();
            let task = effects.history_revert(handle, target, before, session);
            dispatches.track(
                task.id(),
                Settling {
                    session: Some(settling_session),
                    kind: SettlingKind::RewindRemove,
                },
            );
        }
        RewindAction::Cancel => {
            let staged = {
                let Route::Rewind(view) = &screen.route else {
                    return Ok(());
                };
                view.staged().cloned()
            };
            if staged.is_some() {
                // A clear must not race an in-flight commit; keep
                // the picker (and its stage) open instead.
                let committing = matches!(&screen.route, Route::Rewind(view) if view.committing());
                if committing {
                    if let Route::Rewind(view) = &mut screen.route {
                        let staged = staged.clone();
                        view.set_status("Committing the staged revert…".to_owned(), staged);
                    }
                    return Ok(());
                }
                let session = {
                    let Route::Rewind(view) = &screen.route else {
                        return Ok(());
                    };
                    view.review().session().clone()
                };
                let prepared = service
                    .coordinator_mut()
                    .prepare_revert_clear_reported(&session);
                let close_after = esc_clear_should_close(
                    Staging::Staged,
                    if prepared.is_ok() {
                        Preparation::Prepared
                    } else {
                        Preparation::Unprepared
                    },
                );
                match prepared {
                    Ok(prepared) => {
                        if let Route::Rewind(view) = &mut screen.route {
                            view.begin_clear();
                        }
                        let settling_session = session.clone();
                        let task = effects.revert(prepared.dispatch(), session, RevertStep::Clear);
                        dispatches.track(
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
                        if let Route::Rewind(view) = &mut screen.route {
                            let staged = staged.clone();
                            view.set_status(error.to_string(), staged);
                        }
                        return Ok(());
                    }
                    Err(_) => {}
                }
            }
            screen.close_overlay();
        }
        RewindAction::Unhandled => {}
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "overlay_key takes one explicit borrow per domain; a single borrowed bag would hide which domains it touches"
)]
pub(in crate::app::shell) async fn overlay_key(
    screen: &mut Screen,
    conversation: &mut Conversation,
    composer: &mut Composer,
    persistence: &mut Persistence,
    queue: &mut Queue,
    dispatches: &mut Dispatches,
    permissions: &Permissions,
    notice: &mut Notice,
    service: &mut ClientService,
    effects: &mut Effects,
    key: KeyEvent,
) -> Result<()> {
    let purpose = match &screen.route {
        Route::Export(path) => Some(path.purpose),
        _ => None,
    };
    if let Route::Search(editor) | Route::Export(crate::app::screen::PathEditor { editor, .. }) =
        &mut screen.route
    {
        return match key.code {
            KeyCode::Esc => {
                screen.close_overlay();
                Ok(())
            }
            KeyCode::Enter if purpose.is_some() => {
                let destination = editor.text().to_owned();
                match purpose {
                    Some(crate::app::screen::EditorPurpose::Import) => {
                        import_from(screen, conversation, notice, service, effects, &destination)
                    }
                    _ => export_to(screen, conversation, notice, service, effects, &destination),
                }
            }
            KeyCode::Enter => {
                screen.search = editor.text().to_owned();
                screen.close_overlay();
                super::session::find(screen, conversation, notice, FindDirection::Forward);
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
    if matches!(screen.route, Route::Queue) {
        return queue_key(
            screen,
            conversation,
            queue,
            dispatches,
            notice,
            service,
            effects,
            key,
        );
    }
    if matches!(screen.route, Route::Review(_)) {
        return review_key(screen, conversation, notice, service, effects, key);
    }
    if matches!(screen.route, Route::Usage) {
        if key.code == KeyCode::Esc {
            screen.close_overlay();
        }
        return Ok(());
    }
    if matches!(screen.route, Route::History(_)) {
        return history_key(screen, conversation, composer, persistence, service, key).await;
    }
    if matches!(screen.route, Route::Plan(_)) {
        if key.code == KeyCode::Esc {
            screen.close_overlay();
        }
        return Ok(());
    }
    if matches!(screen.route, Route::Rewind(_)) {
        return rewind_key(screen, dispatches, service, effects, key).await;
    }
    if matches!(screen.route, Route::Help) {
        match key.code {
            KeyCode::Esc => {
                screen.close_overlay();
            }
            KeyCode::Up => screen.help_scroll = screen.help_scroll.saturating_sub(1),
            KeyCode::Down => {
                screen.help_scroll = screen
                    .help_scroll
                    .saturating_add(1)
                    .min(help_scroll_max(conversation, screen));
            }
            KeyCode::PageUp => screen.help_scroll = screen.help_scroll.saturating_sub(10),
            KeyCode::PageDown => {
                screen.help_scroll = screen
                    .help_scroll
                    .saturating_add(10)
                    .min(help_scroll_max(conversation, screen));
            }
            _ => {}
        }
        return Ok(());
    }
    if matches!(screen.route, Route::Status) {
        match key.code {
            KeyCode::Esc => screen.close_overlay(),
            KeyCode::Up => screen.status_scroll = screen.status_scroll.saturating_sub(1),
            KeyCode::Down => {
                screen.status_scroll =
                    screen
                        .status_scroll
                        .saturating_add(1)
                        .min(status_scroll_max(
                            conversation,
                            composer,
                            permissions,
                            screen,
                        ));
            }
            KeyCode::PageUp => screen.status_scroll = screen.status_scroll.saturating_sub(10),
            KeyCode::PageDown => {
                screen.status_scroll =
                    screen
                        .status_scroll
                        .saturating_add(10)
                        .min(status_scroll_max(
                            conversation,
                            composer,
                            permissions,
                            screen,
                        ));
            }
            _ => {}
        }
        return Ok(());
    }
    Ok(())
}

/// Starts a session import from a local document path.
///
/// The runtime reads and parses the document, so no wire type reaches this
/// side. A harness that cannot import gets its reason instead of a dispatch.
fn import_from(
    screen: &mut Screen,
    conversation: &Conversation,
    notice: &mut Notice,
    service: &ClientService,
    effects: &mut Effects,
    path: &str,
) -> Result<()> {
    anyhow::ensure!(!path.trim().is_empty(), "enter a local document path");
    let session = conversation
        .session
        .clone()
        .context("select a session first")?;
    if let Some(reason) = conversation.feature_reason(harness_api::Feature::SessionImport) {
        screen.close_overlay();
        *notice = Notice::info(format!(
            "Import is not available on this harness · {reason}"
        ));
        return Ok(());
    }
    let coordinator = service.coordinator();
    let handle = coordinator
        .servers()
        .handle(session.server())
        .context("the session’s server is detached")?
        .clone();
    let source = std::path::PathBuf::from(path.trim());
    screen.close_overlay();
    *notice = Notice::info("Importing session…".to_owned());
    effects.import_session(handle, source, session);
    Ok(())
}

/// Starts a transcript export to a local destination.
fn export_to(
    screen: &mut Screen,
    conversation: &Conversation,
    notice: &mut Notice,
    service: &ClientService,
    effects: &mut Effects,
    path: &str,
) -> Result<()> {
    anyhow::ensure!(!path.trim().is_empty(), "enter a local export destination");
    let session = conversation
        .session
        .clone()
        .context("select a session first")?;
    let coordinator = service.coordinator();
    let target = coordinator.action_target(&session)?;
    let handle = coordinator
        .servers()
        .handle(session.server())
        .context("the session’s server is detached")?
        .clone();
    let destination = std::path::PathBuf::from(path);
    screen.close_overlay();
    *notice = Notice::info("Exporting transcript…".to_owned());
    effects.export(handle, target, destination, session);
    Ok(())
}
