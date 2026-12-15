//! Permission and interaction keys: requests, forms, catalogs and the
//! permission-mode cycle.

use crate::app::shell::effects::Effects;
use anyhow::Context;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;

use crate::app::dispatches::SettlingKind;
use crate::app::screen::Route;
use crate::app::shell::PermissionScreen;
use crate::catalog::CatalogChoice;
use crate::catalog::PickerAction;
use crate::catalog::PickerScope;
use crate::question::QuestionAction;
use crate::question::QuestionView;
use crate::service::ClientService;

use super::super::App;
use super::super::Completion;
use crate::app::dispatches::Settling;
use crate::app::shell::operations::switch_notice;
use identity::SessionKey;

impl App {
    pub(in crate::app::shell) fn question_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        let Route::Question(question) = &mut self.screen.route else {
            return Ok(());
        };
        let action = question.handle_key(key);
        let request_key = crate::requests::question_key(question);
        let session_view = question.session_view().cloned();
        let location_view = question.location_view().cloned();
        match action {
            QuestionAction::DismissRequested => {
                let Route::Question(question) =
                    std::mem::replace(&mut self.screen.route, Route::Conversation)
                else {
                    return Ok(());
                };
                self.permissions
                    .requests
                    .stash_question(request_key, *question);
                // Dismissing closes the overlay like Esc on a permission:
                // leaving the overlay base set would keep overlay_active
                // true over the conversation and gate the mouse.
                self.screen.close_overlay();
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
                if self.permissions.interaction_pending.contains(&session) {
                    return Ok(());
                }
                let displayed = Self::ownership_anchor(
                    self.conversation
                        .snapshot
                        .as_ref()
                        .map_or(&[], |snapshot| &snapshot.sessions),
                    &session,
                );
                if let Some(form) = &session_view {
                    let prepared = service
                        .coordinator_mut()
                        .prepare_form_cancel(&displayed, form)?;
                    self.permissions.interaction_pending.insert(session.clone());
                    self.screen.close_overlay();
                    self.permissions.requests.close();
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.dispatches.track(
                        task.id(),
                        Settling {
                            session: Some(guard_session),
                            kind: SettlingKind::Interaction,
                        },
                    );
                } else if let Some(form) = &location_view {
                    let prepared = service
                        .coordinator_mut()
                        .prepare_location_form_cancel(form)?;
                    self.permissions.interaction_pending.insert(session.clone());
                    self.screen.close_overlay();
                    self.permissions.requests.close();
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.dispatches.track(
                        task.id(),
                        Settling {
                            session: Some(guard_session),
                            kind: SettlingKind::Interaction,
                        },
                    );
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
                if self.permissions.interaction_pending.contains(&session) {
                    return Ok(());
                }
                let displayed = Self::ownership_anchor(
                    self.conversation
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
                            !current.stale
                                && current.target == form.target
                                && current.form == form.form
                        })
                        .context("the question has changed or expired")?;
                    let prepared = service
                        .coordinator_mut()
                        .prepare_form_reply(&displayed, captured, answer)?;
                    self.permissions.interaction_pending.insert(session.clone());
                    self.notice_info("Submitting answer…");
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.dispatches.track(
                        task.id(),
                        Settling {
                            session: Some(guard_session),
                            kind: SettlingKind::Interaction,
                        },
                    );
                } else if let Some(form) = &location_view {
                    let prepared = service
                        .coordinator_mut()
                        .prepare_location_form_reply(form, answer)?;
                    self.permissions.interaction_pending.insert(session.clone());
                    self.notice_info("Submitting answer…");
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.dispatches.track(
                        task.id(),
                        Settling {
                            session: Some(guard_session),
                            kind: SettlingKind::Interaction,
                        },
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub(in crate::app::shell) fn permission_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        if key.code == KeyCode::Esc {
            let Route::Permission(permission) = &self.screen.route else {
                return Ok(());
            };
            let key = crate::requests::permission_key(&permission.view);
            self.screen.close_overlay();
            self.permissions.requests.dismiss_key(key);
            return Ok(());
        }
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return Ok(());
        }
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        if self.permissions.interaction_pending.contains(&session) {
            return Ok(());
        }
        let Route::Permission(permission) = &mut self.screen.route else {
            return Ok(());
        };
        let page = 10usize;
        match key.code {
            KeyCode::Up => {
                permission.selected = permission.selected.saturating_sub(1);
                return Ok(());
            }
            KeyCode::Down => {
                if !permission.choices.is_empty() {
                    permission.selected =
                        (permission.selected + 1).min(permission.choices.len() - 1);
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
        if !self.conversation.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.permissions.iter().any(|current| {
                !current.stale && current.target == view.target && current.request == view.request
            })
        }) {
            self.screen.close_overlay();
            anyhow::bail!("Permission request changed");
        }
        let anchor = Self::ownership_anchor(
            self.conversation
                .snapshot
                .as_ref()
                .map_or(&[], |snapshot| &snapshot.sessions),
            view.target.session(),
        );
        let prepared = service
            .coordinator_mut()
            .prepare_permission_reply(&anchor, &view, reply)?;
        self.permissions.interaction_pending.insert(session.clone());
        self.screen.close_overlay();
        self.permissions.requests.close();
        let guard_session = session.clone();
        let task = effects.spawn(async move {
            Completion::Interaction {
                session,
                result: prepared.dispatch().await,
            }
        });
        self.dispatches.track(
            task.id(),
            Settling {
                session: Some(guard_session),
                kind: SettlingKind::Interaction,
            },
        );
        Ok(())
    }
    /// Keys owned by the request picker.
    pub(in crate::app::shell) fn requests_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc | KeyCode::F(4) => {
                self.permissions.requests.close();
                self.screen.close_overlay();
            }
            KeyCode::Up => self
                .permissions
                .requests
                .move_selection(self.conversation.session.as_ref(), -1),
            KeyCode::Down => self
                .permissions
                .requests
                .move_selection(self.conversation.session.as_ref(), 1),
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(selected) = self
                    .permissions
                    .requests
                    .selected_request(self.conversation.session.as_ref())
                    .map(|row| row.key.clone())
                {
                    self.open_request(&selected);
                }
            }
            _ => {}
        }
        Ok(())
    }
    /// Opens the request picker's selected row in the editor matching its
    /// kind. A dismissed question keeps the edits it had when it was put away.
    pub(in crate::app::shell) fn open_request(&mut self, key: &crate::requests::RequestKey) {
        self.permissions.requests.open_key(key);
        let permission = self.permissions.requests.permission(key).cloned();
        let form = self.permissions.requests.form(key).cloned();
        let location = self.permissions.requests.location_form(key).cloned();
        if let Some(permission) = permission {
            self.screen.base_for_overlay();
            self.screen.route = Route::Permission(Box::new(PermissionScreen::new(permission)));
        } else if let Some(form) = form {
            self.screen.base_for_overlay();
            let question = self
                .permissions
                .requests
                .take_question(key)
                .unwrap_or_else(|| QuestionView::new(form));
            self.screen.route = Route::Question(Box::new(question));
        } else if let Some(location) = location {
            self.screen.base_for_overlay();
            let question = self
                .permissions
                .requests
                .take_question(key)
                .unwrap_or_else(|| QuestionView::for_location(location));
            self.screen.route = Route::Question(Box::new(question));
        }
    }

    /// Keys owned by the request picker.
    pub(in crate::app::shell) fn catalog_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        let Route::Catalog(picker) = &mut self.screen.route else {
            return Ok(());
        };
        if let PickerScope::New(_) = picker.scope() {
            match picker.handle_key(key) {
                PickerAction::Cancel => self.screen.close_overlay(),
                PickerAction::Accept if key.kind == KeyEventKind::Press => {
                    let picker = std::mem::replace(&mut self.screen.route, Route::Overview);
                    if let Route::Catalog(picker) = picker {
                        self.choose_new(&picker)?;
                    }
                    self.screen.close_overlay();
                }
                _ => {}
            }
            return Ok(());
        }
        match picker.handle_key(key) {
            PickerAction::Cancel => self.screen.close_overlay(),
            PickerAction::Accept if key.kind == KeyEventKind::Press => {
                let PickerScope::Session(session) = picker.scope().clone() else {
                    return Ok(());
                };
                let snapshot = service
                    .snapshot(session.server())
                    .context("waiting for the server snapshot")?;
                let current = self
                    .conversation
                    .session
                    .as_ref()
                    .context("select a session first")?;
                let choice = picker
                    .selected_if_current(&snapshot, Some(current))
                    .context("the selected catalog entry is unavailable")?;
                match choice {
                    CatalogChoice::Model(model) => self.defer_model(&snapshot, session, model),
                    CatalogChoice::Agent { id, name: _ } => {
                        let action = service
                            .coordinator_mut()
                            .prepare_switch_agent(&session, id)?;
                        effects.spawn(async move {
                            Completion::Notice {
                                session: Some(session),
                                text: switch_notice(action.dispatch().await),
                            }
                        });
                    }
                }
                self.screen.close_overlay();
            }
            _ => {}
        }
        Ok(())
    }

    /// Handles a key for the permission and interaction routes.
    pub(in crate::app::shell) async fn permissions_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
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
        Ok(())
    }
}
