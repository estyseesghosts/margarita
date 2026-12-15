//! Session-list keys and the conversation/overview switch.

use crate::app::shell::effects::Effects;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use identity::LocationKey;
use identity::ServerId;

use crate::app::dispatches::SettlingKind;
use crate::app::screen::Route;
use crate::catalog::CatalogKind;
use crate::editor::Editor;
use crate::service::ClientService;
use crate::session_overview::OverviewAction;

use super::super::create_baseline_from;
use super::super::App;
use super::super::Completion;
use super::super::NewDraft;
use crate::app::dispatches::Settling;

impl App {
    pub(in crate::app::shell) async fn overview_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        server: ServerId,
        location: &LocationKey,
        key: KeyEvent,
    ) -> Result<()> {
        self.sync_new_location(service);
        if !self.dispatches.creating() {
            let modifiers = key.modifiers;
            match key.code {
                KeyCode::BackTab => {
                    let backwards = modifiers.contains(KeyModifiers::ALT);
                    return self.cycle_new_agent(if backwards { -1 } else { 1 });
                }
                KeyCode::Tab if modifiers.contains(KeyModifiers::SHIFT) => {
                    return self.cycle_new_agent(1);
                }
                KeyCode::Char('p') if modifiers.contains(KeyModifiers::ALT) => {
                    return self.open_new_catalog(CatalogKind::Model);
                }
                KeyCode::Char('e') if modifiers.contains(KeyModifiers::ALT) => {
                    let backwards = modifiers.contains(KeyModifiers::SHIFT);
                    return self.cycle_new_effort(if backwards { -1 } else { 1 });
                }
                _ => {}
            }
        }
        if key.code == KeyCode::Tab {
            self.overview.focused = !self.overview.focused;
            return Ok(());
        }
        if self.dispatches.creating() {
            return Ok(());
        }
        let send_prompt = self.overview.focused
            && key.code == KeyCode::Enter
            && !key.modifiers.contains(KeyModifiers::SHIFT)
            && !self.overview.editor.text().trim().is_empty();
        if key.code == KeyCode::F(7) || send_prompt {
            self.conversation.initial = None;
            let (location, server) = self
                .overview
                .project
                .as_ref()
                .map_or((location, server), |(directory, owner)| (directory, *owner));
            anyhow::ensure!(
                self.catalog.new_snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.server == server && snapshot.status == runtime::ConnectionStatus::Ready
                }),
                "The selected server is not ready"
            );
            let model = self.new_model_for_create(location)?;
            let agent = self.catalog.new_choice.agent.clone();
            let draft = send_prompt.then(|| NewDraft {
                target: (location.clone(), server),
                text: self.overview.editor.text().to_owned(),
                revision: self.overview.revision,
                literal: self.overview.literal,
            });
            let prepared = service
                .coordinator_mut()
                .prepare_create_session(server, location.clone(), model, None)?
                .with_agent(agent);
            let intent = prepared.navigation_intent().clone();
            self.catalog.pending_unknown_create = None;
            // Baseline for an Unknown outcome: sessions already listed
            // at this target are not the one this dispatch may have made.
            self.catalog.create_baseline = Some(create_baseline_from(
                service.snapshot(server).as_deref(),
                location,
            )?);
            self.dispatches.set_creating(true);
            let task = effects.spawn(async move {
                Completion::Created {
                    result: prepared.dispatch().await,
                    intent,
                    draft,
                }
            });
            self.dispatches.track(
                task.id(),
                Settling {
                    session: None,
                    kind: SettlingKind::Creating,
                },
            );
            return Ok(());
        }
        if self.overview.focused {
            match key.code {
                // `← overview`: leave the blank new session for the list.
                KeyCode::Left | KeyCode::Esc | KeyCode::Up
                    if self.screen.fresh && self.overview.editor.text().is_empty() =>
                {
                    self.screen.fresh = false;
                    self.overview.focused = false;
                }
                KeyCode::Esc | KeyCode::Up if !self.screen.fresh => self.overview.focused = false,
                KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                    self.edit_overview(|editor| editor.insert("\n"));
                }
                KeyCode::Backspace => {
                    self.edit_overview(Editor::backspace);
                }
                KeyCode::Delete => {
                    self.edit_overview(Editor::delete);
                }
                KeyCode::Left => {
                    self.overview.editor.move_left();
                }
                KeyCode::Right => {
                    self.overview.editor.move_right();
                }
                KeyCode::Home => {
                    self.overview.editor.home();
                }
                KeyCode::End => {
                    self.overview.editor.end();
                }
                KeyCode::Char(character)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.edit_overview(|editor| editor.insert(character.encode_utf8(&mut [0; 4])));
                }
                _ => {}
            }
        } else if key.code == KeyCode::Esc && self.conversation.session.is_some() {
            self.screen.route = Route::Conversation;
        } else if let KeyCode::Char(character) = key.code {
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                self.overview.focused = true;
                self.edit_overview(|editor| editor.insert(character.encode_utf8(&mut [0; 4])));
            }
        } else {
            match self.overview.view.handle_key(key) {
                OverviewAction::Moved
                    if matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter) =>
                {
                    if self.overview.editor.text().is_empty() {
                        self.overview.project = self
                            .overview
                            .view
                            .selected_location()
                            .map(|(location, server)| (location.clone(), server));
                    }
                }
                OverviewAction::Open(selection) => {
                    self.conversation.initial = None;
                    self.open(service, selection.session().clone()).await?;
                    self.conversation.parent = None;
                    self.conversation.restoring_parent = None;
                }
                _ => {}
            }
        }
        Ok(())
    }
    pub(in crate::app::shell) fn edit_overview(&mut self, edit: impl FnOnce(&mut Editor) -> bool) {
        if edit(&mut self.overview.editor) {
            self.overview.revision = self.overview.revision.wrapping_add(1);
        }
    }

    /// F2 switches between the conversation and the session list.
    pub(in crate::app::shell) fn toggle_overview(&mut self, service: &mut ClientService) {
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
    }
}
