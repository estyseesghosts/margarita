//! Permission and interaction keys: requests, forms, catalogs and the
//! permission-mode cycle.

use crate::app::shell::effects::Effects;
use anyhow::Context;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;

use crate::app::catalog::Catalog;
use crate::app::composer::Composer;
use crate::app::conversation::Conversation;
use crate::app::dispatches::Dispatches;
use crate::app::notice::Notice;
use crate::app::permissions::Permissions;
use crate::app::screen::Route;
use crate::app::screen::Screen;
use crate::app::shell::PermissionScreen;
use crate::catalog::CatalogChoice;
use crate::catalog::PickerAction;
use crate::catalog::PickerScope;
use crate::question::QuestionAction;
use crate::question::QuestionView;
use crate::service::ClientService;

use identity::SessionKey;

// Eight explicit domains beat one borrowed bag; the router passes each.
#[expect(
    clippy::too_many_arguments,
    reason = "permission steps take one separate borrow per App field, so callers can split borrows across them"
)]
pub(in crate::app::shell) fn question_key(
    screen: &mut Screen,
    permissions: &mut Permissions,
    conversation: &Conversation,
    dispatches: &mut Dispatches,
    notice: &mut Notice,
    service: &mut ClientService,
    effects: &mut Effects,
    key: KeyEvent,
) -> Result<()> {
    let Route::Question(question) = &mut screen.route else {
        return Ok(());
    };
    let action = question.handle_key(key);
    let form_key = question.form_key();
    let request_key = crate::requests::question_key(question);
    let session_view = question.session_view().cloned();
    let location_view = question.location_view().cloned();
    match action {
        QuestionAction::DismissRequested => {
            let Route::Question(question) =
                std::mem::replace(&mut screen.route, Route::Conversation)
            else {
                return Ok(());
            };
            permissions.requests.stash_question(request_key, *question);
            // Dismissing closes the overlay like Esc on a permission:
            // leaving the overlay base set would keep overlay_active
            // true over the conversation and gate the mouse.
            screen.close_overlay();
        }
        QuestionAction::CancelRequested if key.kind == KeyEventKind::Press => {
            // Guard on the form's own session, not the displayed
            // one: a sibling form can be presented over another
            // session while its first dispatch is still in flight.
            let session = session_view
                .as_ref()
                .map(|view| view.target.session().clone())
                .or_else(|| {
                    location_view.as_ref().map(|view| {
                        SessionKey::new(view.target.server(), view.form.session_id.clone())
                    })
                })
                .context("select a session first")?;
            if permissions.interaction_pending.contains(&session) {
                return Ok(());
            }
            let displayed = super::super::operations::ownership_anchor(
                conversation
                    .snapshot
                    .as_ref()
                    .map_or(&[], |snapshot| &snapshot.sessions),
                &session,
            );
            if let Some(form) = &session_view {
                let prepared = service
                    .coordinator_mut()
                    .prepare_form_cancel(&displayed, form)?;
                permissions.interaction_pending.insert(session.clone());
                screen.close_overlay();
                permissions.requests.close();
                let task = effects.interaction(
                    prepared.dispatch(),
                    session.clone(),
                    form_key.clone(),
                );
                dispatches.track_interaction(task.id(), session);
            } else if let Some(form) = &location_view {
                let prepared = service
                    .coordinator_mut()
                    .prepare_location_form_cancel(form)?;
                permissions.interaction_pending.insert(session.clone());
                screen.close_overlay();
                permissions.requests.close();
                let task = effects.interaction(prepared.dispatch(), session.clone(), None);
                dispatches.track_interaction(task.id(), session);
            }
        }
        QuestionAction::SubmitRequested if key.kind == KeyEventKind::Press => {
            // Guard on the form's own session, not the displayed
            // one: a sibling form can be presented over another
            // session while its first dispatch is still in flight.
            let session = session_view
                .as_ref()
                .map(|view| view.target.session().clone())
                .or_else(|| {
                    location_view.as_ref().map(|view| {
                        SessionKey::new(view.target.server(), view.form.session_id.clone())
                    })
                })
                .context("select a session first")?;
            if permissions.interaction_pending.contains(&session) {
                return Ok(());
            }
            let displayed = super::super::operations::ownership_anchor(
                conversation
                    .snapshot
                    .as_ref()
                    .map_or(&[], |snapshot| &snapshot.sessions),
                &session,
            );
            let answer = question.validated_answer()?;
            if let Some(form) = &session_view {
                let snapshot = service
                    .snapshot(session.server())
                    .context("waiting for the server")?;
                let captured = snapshot
                    .forms
                    .iter()
                    .find(|current| {
                        !current.stale && current.target == form.target && current.form == form.form
                    })
                    .context("the question has changed or expired")?;
                let prepared = service
                    .coordinator_mut()
                    .prepare_form_reply(&displayed, captured, answer)?;
                permissions.interaction_pending.insert(session.clone());
                *notice = Notice::info("Submitting answer…".to_owned());
                let task = effects.interaction(
                    prepared.dispatch(),
                    session.clone(),
                    form_key.clone(),
                );
                dispatches.track_interaction(task.id(), session);
            } else if let Some(form) = &location_view {
                let prepared = service
                    .coordinator_mut()
                    .prepare_location_form_reply(form, answer)?;
                permissions.interaction_pending.insert(session.clone());
                *notice = Notice::info("Submitting answer…".to_owned());
                let task = effects.interaction(prepared.dispatch(), session.clone(), None);
                dispatches.track_interaction(task.id(), session);
            }
        }
        _ => {}
    }
    Ok(())
}
pub(in crate::app::shell) fn permission_key(
    screen: &mut Screen,
    permissions: &mut Permissions,
    conversation: &Conversation,
    dispatches: &mut Dispatches,
    service: &mut ClientService,
    effects: &mut Effects,
    key: KeyEvent,
) -> Result<()> {
    if key.code == KeyCode::Esc {
        let Route::Permission(permission) = &screen.route else {
            return Ok(());
        };
        let key = crate::requests::permission_key(&permission.view);
        screen.close_overlay();
        permissions.requests.dismiss_key(key);
        return Ok(());
    }
    if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
        return Ok(());
    }
    let Route::Permission(permission) = &mut screen.route else {
        return Ok(());
    };
    // Guard on the permission's own session, not the displayed one: a
    // sibling's permission can be presented over another session.
    let session = permission.view.target.session().clone();
    if permissions.interaction_pending.contains(&session) {
        return Ok(());
    }
    let page = 10usize;
    match key.code {
        KeyCode::Up => {
            permission.selected = permission.selected.saturating_sub(1);
            return Ok(());
        }
        KeyCode::Down => {
            if !permission.choices.is_empty() {
                permission.selected = (permission.selected + 1).min(permission.choices.len() - 1);
            }
            return Ok(());
        }
        KeyCode::PageUp => {
            permission.scroll = permission.scroll.saturating_sub(page);
            return Ok(());
        }
        KeyCode::PageDown => {
            permission.scroll = permission.scroll.saturating_add(page);
            return Ok(());
        }
        _ => {}
    }
    let reply = match key.code {
        KeyCode::Enter => permission
            .choices
            .get(permission.selected)
            .map(|choice| choice.reply),
        KeyCode::Char(ch) if ('1'..='3').contains(&ch) => permission
            .choices
            .get((ch as u32 - u32::from('1')) as usize)
            .map(|choice| choice.reply),
        KeyCode::Char(ch) => permission
            .choices
            .iter()
            .find(|choice| choice.key == ch)
            .map(|choice| choice.reply),
        _ => None,
    };
    let Some(reply) = reply else {
        return Ok(());
    };
    let view = permission.view.clone();
    if !conversation.snapshot.as_ref().is_some_and(|snapshot| {
        snapshot.permissions.iter().any(|current| {
            !current.stale && current.target == view.target && current.request == view.request
        })
    }) {
        screen.close_overlay();
        anyhow::bail!("Permission request changed");
    }
    let anchor = super::super::operations::ownership_anchor(
        conversation
            .snapshot
            .as_ref()
            .map_or(&[], |snapshot| &snapshot.sessions),
        view.target.session(),
    );
    let prepared = service
        .coordinator_mut()
        .prepare_permission_reply(&anchor, &view, reply)?;
    permissions.interaction_pending.insert(session.clone());
    screen.close_overlay();
    permissions.requests.close();
    let task = effects.interaction(prepared.dispatch(), session.clone(), None);
    dispatches.track_interaction(task.id(), session);
    Ok(())
}
/// Keys owned by the request picker.
pub(in crate::app::shell) fn requests_key(
    screen: &mut Screen,
    permissions: &mut Permissions,
    conversation: &Conversation,
    key: KeyEvent,
) -> Result<()> {
    match key.code {
        KeyCode::Esc | KeyCode::F(4) => {
            permissions.requests.close();
            screen.close_overlay();
        }
        KeyCode::Up => permissions
            .requests
            .move_selection(conversation.session.as_ref(), -1),
        KeyCode::Down => permissions
            .requests
            .move_selection(conversation.session.as_ref(), 1),
        KeyCode::Enter | KeyCode::Char(' ') => {
            if let Some(selected) = permissions
                .requests
                .selected_request(conversation.session.as_ref())
                .map(|row| row.key.clone())
            {
                open_request(screen, permissions, &selected);
            }
        }
        _ => {}
    }
    Ok(())
}
/// Opens the request picker's selected row in the editor matching its
/// kind. A dismissed question keeps the edits it had when it was put away.
pub(in crate::app::shell) fn open_request(
    screen: &mut Screen,
    permissions: &mut Permissions,
    key: &crate::requests::RequestKey,
) {
    permissions.requests.open_key(key);
    let permission = permissions.requests.permission(key).cloned();
    let form = permissions.requests.form(key).cloned();
    let location = permissions.requests.location_form(key).cloned();
    if let Some(permission) = permission {
        screen.base_for_overlay();
        screen.route = Route::Permission(Box::new(PermissionScreen::new(permission)));
    } else if let Some(form) = form {
        screen.base_for_overlay();
        let question = permissions
            .requests
            .take_question(key)
            .unwrap_or_else(|| QuestionView::new(form));
        screen.route = Route::Question(Box::new(question));
    } else if let Some(location) = location {
        screen.base_for_overlay();
        let question = permissions
            .requests
            .take_question(key)
            .unwrap_or_else(|| QuestionView::for_location(location));
        screen.route = Route::Question(Box::new(question));
    }
}

/// Keys owned by the request picker.
#[expect(
    clippy::too_many_arguments,
    reason = "permission steps take one separate borrow per App field, so callers can split borrows across them"
)]
pub(in crate::app::shell) fn catalog_key(
    screen: &mut Screen,
    catalog: &mut Catalog,
    composer: &mut Composer,
    notice: &mut Notice,
    conversation: &Conversation,
    service: &mut ClientService,
    effects: &mut Effects,
    key: KeyEvent,
) -> Result<()> {
    let Route::Catalog(picker) = &mut screen.route else {
        return Ok(());
    };
    if let PickerScope::New(_) = picker.scope() {
        match picker.handle_key(key) {
            PickerAction::Cancel => screen.close_overlay(),
            PickerAction::Accept if key.kind == KeyEventKind::Press => {
                let picker = std::mem::replace(&mut screen.route, Route::Overview);
                if let Route::Catalog(picker) = picker {
                    catalog.choose_new(&picker)?;
                }
                screen.close_overlay();
            }
            _ => {}
        }
        return Ok(());
    }
    match picker.handle_key(key) {
        PickerAction::Cancel => screen.close_overlay(),
        PickerAction::Accept if key.kind == KeyEventKind::Press => {
            let PickerScope::Session(session) = picker.scope().clone() else {
                return Ok(());
            };
            let snapshot = service
                .snapshot(session.server())
                .context("waiting for the server snapshot")?;
            let current = conversation
                .session
                .as_ref()
                .context("select a session first")?;
            let choice = picker
                .selected_if_current(&snapshot, Some(current))
                .context("the selected catalog entry is unavailable")?;
            match choice {
                CatalogChoice::Model(model) => {
                    *notice = composer.defer_model(&snapshot, session, model);
                }
                CatalogChoice::Agent { id, name: _ } => {
                    let action = service
                        .coordinator_mut()
                        .prepare_switch_agent(&session, id)?;
                    effects.switch_agent(action, session);
                }
            }
            screen.close_overlay();
        }
        _ => {}
    }
    Ok(())
}
