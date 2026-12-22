//! Terminal input routing: one key reaches the route that owns it.
//!
//! The router translates a key or mouse event into exactly one route
//! handler. It owns no presentation state and never looks up a completion's
//! target from the current route.

use crate::app::shell::effects::Effects;
use crate::app::shell::operations::Steering;
use crate::app::shell::update::session::Page;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use identity::LocationKey;
use identity::ServerId;

use crate::rewind::RewindMode;
use crate::service::ClientService;

use super::App;
use super::Route;

impl App {
    pub(super) async fn key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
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
        if matches!(self.screen.route, Route::Search(_) | Route::Export(_)) {
            return super::update::overlay::overlay_key(
                &mut self.screen,
                &mut self.conversation,
                &mut self.composer,
                &mut self.persistence,
                &mut self.queue,
                &mut self.dispatches,
                &self.permissions,
                &mut self.notice,
                service,
                effects,
                key,
            )
            .await;
        }
        if matches!(self.screen.route, Route::Question(_)) {
            return super::update::permissions::question_key(
                &mut self.screen,
                &mut self.permissions,
                &self.conversation,
                &mut self.dispatches,
                &mut self.notice,
                service,
                effects,
                key,
            );
        }
        if matches!(self.screen.route, Route::Catalog(_)) {
            return super::update::permissions::catalog_key(
                &mut self.screen,
                &mut self.catalog,
                &mut self.composer,
                &mut self.notice,
                &self.conversation,
                service,
                effects,
                key,
            );
        }
        if matches!(self.screen.route, Route::Permission(_)) {
            return super::update::permissions::permission_key(
                &mut self.screen,
                &mut self.permissions,
                &self.conversation,
                &mut self.dispatches,
                service,
                effects,
                key,
            );
        }
        if matches!(self.screen.route, Route::Requests) {
            return super::update::permissions::requests_key(
                &mut self.screen,
                &mut self.permissions,
                &self.conversation,
                key,
            );
        }
        if matches!(self.screen.route, Route::Mcp) {
            return self.mcp_key(service, effects, key).await;
        }
        if matches!(self.screen.route, Route::Skills) {
            return self.skills_key(service, effects, key).await;
        }
        if matches!(
            self.screen.route,
            Route::Queue
                | Route::Review(_)
                | Route::Usage
                | Route::History(_)
                | Route::Plan(_)
                | Route::Rewind(_)
        ) {
            return super::update::overlay::overlay_key(
                &mut self.screen,
                &mut self.conversation,
                &mut self.composer,
                &mut self.persistence,
                &mut self.queue,
                &mut self.dispatches,
                &self.permissions,
                &mut self.notice,
                service,
                effects,
                key,
            )
            .await;
        }
        if key.code == KeyCode::F(1) {
            self.screen.open_help();
            return Ok(());
        }
        if matches!(self.screen.route, Route::Help | Route::Status) {
            return super::update::overlay::overlay_key(
                &mut self.screen,
                &mut self.conversation,
                &mut self.composer,
                &mut self.persistence,
                &mut self.queue,
                &mut self.dispatches,
                &self.permissions,
                &mut self.notice,
                service,
                effects,
                key,
            )
            .await;
        }
        if key.code == KeyCode::F(2) {
            super::update::overview::toggle_overview(
                &mut self.screen,
                &mut self.conversation,
                &mut self.overview,
                service,
            );
            return Ok(());
        }
        if matches!(self.screen.route, Route::Overview) {
            return match super::update::overview::overview_key(
                &mut self.overview,
                &mut self.conversation,
                &mut self.screen,
                &mut self.catalog,
                &mut self.dispatches,
                service,
                effects,
                server,
                location,
                key,
            )
            .await?
            {
                super::update::overview::OverviewOutcome::Handled => Ok(()),
                super::update::overview::OverviewOutcome::Open(session) => {
                    self.open_with_effects(service, effects, session)?;
                    self.conversation.parent = None;
                    self.conversation.restoring_parent = None;
                    Ok(())
                }
            };
        }
        if matches!(self.screen.route, Route::Jobs) {
            if let Some(action) =
                super::update::jobs::jobs_key(&mut self.screen, &mut self.conversation, key)
            {
                self.apply_jobs_action(service, effects, action)?;
            }
            return Ok(());
        }
        let (consumed, action) = super::update::jobs::side_panel_key(
            &mut self.conversation,
            &mut self.screen,
            &mut self.changes,
            &mut self.catalog,
            key,
        )?;
        if let Some(action) = action {
            self.apply_jobs_action(service, effects, action)?;
        }
        if consumed {
            return Ok(());
        }
        let action = super::update::composer::composer_key(
            &mut self.composer,
            &mut self.conversation,
            &mut self.screen,
            &self.permissions,
            &mut self.notice,
            &mut self.persistence,
            service,
            effects,
            key,
        )
        .await?;
        match action {
            None => Ok(()),
            Some(action) => self.apply_composer_action(action, service, effects).await,
        }
    }

    /// Applies the shell operation a jobs key asked for.
    fn apply_jobs_action(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        action: super::update::jobs::JobsAction,
    ) -> Result<()> {
        use super::update::jobs::JobsAction;
        match action {
            JobsAction::ReturnToParent => self.return_to_parent_with_effects(service, effects)?,
            JobsAction::OpenChild => self.open_child_with_effects(service, effects)?,
            JobsAction::OpenChildSession(child) => {
                self.open_child_session_with_effects(service, effects, &child)?;
            }
            JobsAction::StopChild => self.stop_selected_child(service, effects)?,
            JobsAction::KillShell(job) => {
                if let Err(error) = self.kill_shell(service, effects, &job) {
                    self.notice_error(error.to_string());
                }
            }
            JobsAction::ReadShell(job) => {
                if let Err(error) = self.read_shell(service, effects, &job) {
                    self.notice_error(error.to_string());
                }
            }
            JobsAction::RequestChanges => self.request_changes(service, effects, None)?,
            JobsAction::CyclePermissions { half } => {
                self.cycle_permissions(service, effects, half)?;
            }
            JobsAction::CycleAgent(delta) => self.cycle_agent(service, effects, delta)?,
        }
        Ok(())
    }
}

impl App {
    /// Runs the shell operation a composer key chose.
    async fn apply_composer_action(
        &mut self,
        action: super::update::composer::ComposerAction,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        use super::update::composer::ComposerAction;
        match action {
            ComposerAction::Steer => self.steer(service, effects).await?,
            ComposerAction::Submit => self.submit(service, effects, Steering::Queue).await?,
            ComposerAction::Interrupt => {
                if let Some(session) = self.conversation.session.clone() {
                    if self.conversation.parent.is_some() {
                        Self::stop_viewed_child(service, effects, &session)?;
                    } else {
                        self.interrupt(service, effects, session)?;
                    }
                }
            }
            ComposerAction::ReturnToParent => {
                self.return_to_parent_with_effects(service, effects)?;
            }
            ComposerAction::OpenRewind => {
                self.open_rewind(service, effects, RewindMode::Staged)?;
            }
            ComposerAction::OpenOverview => {
                if let Some(session) = &self.conversation.session {
                    self.overview.view.select_session(session);
                }
                self.screen.route = Route::Overview;
            }
            ComposerAction::OpenCatalog(kind) => self.open_catalog(kind)?,
            ComposerAction::CycleEffort(delta) => self.cycle_effort(service, delta)?,
            ComposerAction::RecallNewestQueued => {
                if !self.recall_newest_queued(service, effects)? {
                    super::update::session::history(
                        &mut self.composer,
                        &mut self.conversation,
                        &mut self.persistence,
                        Page::Older,
                    );
                }
            }
            ComposerAction::FocusAgents => {
                self.refresh_jobs();
                self.catalog.agent_focus = Some(0);
            }
            ComposerAction::RefreshJobs => self.refresh_jobs(),
            ComposerAction::OpenJobs => self.open_jobs(service, effects),
            ComposerAction::OpenRequests => self.open_requests(),
            ComposerAction::BackgroundTools => self.background_tools(service, effects)?,
            ComposerAction::LoadOlder => self.load_older_now(service, effects)?,
            ComposerAction::MaybeLoadOlder => self.maybe_load_older(service, effects)?,
        }
        Ok(())
    }
}
