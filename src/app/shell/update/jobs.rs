//! Jobs and side-panel keys: the agent list, the changes pane and F9.

use crate::app::shell::effects::Effects;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;

use crate::app::screen::Route;
use crate::service::ClientService;

use super::super::App;

impl App {
    /// Keys while the agent list is focused (C3-04).
    pub(in crate::app::shell) async fn agent_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<bool> {
        let Some(focused) = self.catalog.agent_focus else {
            return Ok(false);
        };
        let rows = super::super::draw::agent_rows(&self.conversation, &self.jobs);
        let count = rows.len();
        if count == 0 {
            self.catalog.agent_focus = None;
            return Ok(false);
        }
        let focused = focused.min(count - 1);
        match key.code {
            KeyCode::Up => self.catalog.agent_focus = Some(focused.saturating_sub(1)),
            KeyCode::Down => self.catalog.agent_focus = Some((focused + 1).min(count - 1)),
            KeyCode::Esc => self.catalog.agent_focus = None,
            KeyCode::Enter => {
                self.catalog.agent_focus = None;
                match rows.get(focused) {
                    Some(crate::app::draw::AgentRowData::Main) => {
                        self.return_to_parent(service).await?
                    }
                    Some(crate::app::draw::AgentRowData::Child { child_key, .. }) => {
                        let child_key = child_key.clone();
                        self.open_child_session(service, &child_key).await?;
                    }
                    _ => {}
                }
            }
            KeyCode::Char('x' | 'X')
                if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() =>
            {
                if let Some(crate::app::draw::AgentRowData::Child { job_id, .. }) =
                    rows.get(focused)
                {
                    let job_id = job_id.clone();
                    self.conversation
                        .root_jobs_mut(&mut self.jobs)
                        .select(&job_id);
                    self.stop_selected_child(service, effects)?;
                }
            }
            _ => {
                self.catalog.agent_focus = None;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Handles a key for the jobs overlay.
    pub(in crate::app::shell) async fn jobs_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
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
        Ok(())
    }

    /// Handles the conversation-side panels that are not the composer:
    /// the agent list, the changes pane and the permission/agent cycles.
    /// Returns whether the key was consumed.
    pub(in crate::app::shell) async fn side_panel_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<bool> {
        if self.catalog.agent_focus.is_some()
            && matches!(self.screen.route, Route::Conversation)
            && self.agent_key(service, effects, key).await?
        {
            return Ok(true);
        }
        if key.code == KeyCode::F(9) {
            if self.changes.open {
                self.changes.close();
            } else {
                self.request_changes(service, effects, None)?;
            }
            return Ok(true);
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
            return Ok(true);
        }
        if matches!(self.screen.route, Route::Conversation)
            && (key.code == KeyCode::BackTab
                || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT)))
        {
            let backwards = key.modifiers.contains(KeyModifiers::ALT);
            self.cycle_agent(service, effects, if backwards { -1 } else { 1 })?;
            return Ok(true);
        }
        if self.changes.open
            && key.code == KeyCode::Tab
            && self.conversation.transcript_area.width > 0
        {
            self.changes.focused = !self.changes.focused;
            return Ok(true);
        }
        if self.changes.open && self.changes.focused {
            match key.code {
                KeyCode::Esc => self.changes.close(),
                KeyCode::Up => self.changes.panel.move_file(-1),
                KeyCode::Down => self.changes.panel.move_file(1),
                KeyCode::PageUp => self.changes.panel.scroll_hunks(-10),
                KeyCode::PageDown => self.changes.panel.scroll_hunks(10),
                _ => {}
            }
            return Ok(true);
        }
        Ok(false)
    }
}
