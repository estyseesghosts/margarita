//! Jobs and side-panel keys: the agent list, the changes pane and F9.
//!
//! Each function updates its domains directly and returns the one shell
//! operation it cannot take itself (open, return, stop, cycle). The router
//! applies that operation, so this leaf never borrows the whole application.

use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;

use crate::app::catalog::Catalog;
use crate::app::changes::Changes;
use crate::app::conversation::Conversation;
use crate::app::screen::Route;
use crate::app::screen::Screen;
use crate::jobs::JobsView;

use super::super::draw::AgentRowData;

/// A shell operation a jobs key asked for, applied by the router.
pub(in crate::app::shell) enum JobsAction {
    ReturnToParent,
    OpenChild,
    OpenChildSession(identity::SessionKey),
    StopChild,
    KillShell(runtime::JobInfo),
    RequestChanges,
    CyclePermissions,
    CycleAgent(isize),
}

/// Keys while the agent list is focused (C3-04). Reports whether the key was
/// consumed and the shell action it asked for.
pub(in crate::app::shell) fn agent_key(
    conversation: &mut Conversation,
    jobs: &mut JobsView,
    catalog: &mut Catalog,
    key: KeyEvent,
) -> Result<(bool, Option<JobsAction>)> {
    let Some(focused) = catalog.agent_focus else {
        return Ok((false, None));
    };
    let rows = super::super::draw::agent_rows(conversation, jobs);
    let count = rows.len();
    if count == 0 {
        catalog.agent_focus = None;
        return Ok((false, None));
    }
    let focused = focused.min(count - 1);
    let action = match key.code {
        KeyCode::Up => {
            catalog.agent_focus = Some(focused.saturating_sub(1));
            None
        }
        KeyCode::Down => {
            catalog.agent_focus = Some((focused + 1).min(count - 1));
            None
        }
        KeyCode::Esc => {
            catalog.agent_focus = None;
            None
        }
        KeyCode::Enter => {
            catalog.agent_focus = None;
            match rows.get(focused) {
                Some(AgentRowData::Main) => Some(JobsAction::ReturnToParent),
                Some(AgentRowData::Child { child_key, .. }) => {
                    Some(JobsAction::OpenChildSession(child_key.clone()))
                }
                _ => None,
            }
        }
        KeyCode::Char('x' | 'X') if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
            if let Some(AgentRowData::Child { job_id, .. }) = rows.get(focused) {
                let job_id = job_id.clone();
                conversation.root_jobs_mut(jobs).select(&job_id);
                Some(JobsAction::StopChild)
            } else {
                None
            }
        }
        _ => {
            catalog.agent_focus = None;
            return Ok((false, None));
        }
    };
    Ok((true, action))
}

/// Handles a key for the jobs overlay, returning the shell action it asked
/// for.
pub(in crate::app::shell) fn jobs_key(
    screen: &mut Screen,
    jobs: &mut JobsView,
    key: KeyEvent,
) -> Option<JobsAction> {
    match key.code {
        KeyCode::Esc if jobs.detail_open() => jobs.set_detail_open(false),
        KeyCode::Esc | KeyCode::F(12) => screen.close_overlay(),
        KeyCode::Enter if !jobs.detail_open() => {
            // Enter opens detail; for a child job detail's Enter opens the child.
            if jobs
                .selected_job()
                .is_some_and(|j| j.kind == "subagent" && j.child_session_id.is_some())
            {
                return Some(JobsAction::OpenChild);
            }
            jobs.set_detail_open(true);
        }
        KeyCode::Enter => {
            if jobs
                .selected_job()
                .is_some_and(|j| j.kind == "subagent" && j.child_session_id.is_some())
            {
                return Some(JobsAction::OpenChild);
            }
        }
        KeyCode::Char('x' | 'X') => {
            let job = jobs.selected_job().cloned();
            return Some(match &job {
                Some(job) if crate::jobs::can_kill_shell(job) => JobsAction::KillShell(job.clone()),
                _ => JobsAction::StopChild,
            });
        }
        KeyCode::Up => jobs.move_selection(-1),
        KeyCode::Down => jobs.move_selection(1),
        KeyCode::PageUp => jobs.scroll_output(-10),
        KeyCode::PageDown => jobs.scroll_output(10),
        _ => {}
    }
    None
}

/// Handles the conversation-side panels that are not the composer: the
/// agent list, the changes pane and the permission/agent cycles. Reports
/// whether the key was consumed and the shell action it asked for.
pub(in crate::app::shell) fn side_panel_key(
    conversation: &mut Conversation,
    jobs: &mut JobsView,
    screen: &mut Screen,
    changes: &mut Changes,
    catalog: &mut Catalog,
    key: KeyEvent,
) -> Result<(bool, Option<JobsAction>)> {
    if catalog.agent_focus.is_some() && matches!(screen.route, Route::Conversation) {
        let (consumed, action) = agent_key(conversation, jobs, catalog, key)?;
        if consumed {
            return Ok((true, action));
        }
    }
    if key.code == KeyCode::F(9) {
        if changes.open {
            changes.close();
            return Ok((true, None));
        }
        return Ok((true, Some(JobsAction::RequestChanges)));
    }
    // Ctrl+Shift+Tab cycles the permission mode where the terminal
    // reports it distinctly (BackTab carrying CONTROL, which the
    // disambiguation flags in main.rs ask supporting terminals to
    // send). Plain Shift+Tab still cycles the agent below; where
    // the encoding cannot tell the two apart nothing changes.
    if matches!(screen.route, Route::Conversation)
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && (key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT)))
    {
        return Ok((true, Some(JobsAction::CyclePermissions)));
    }
    if matches!(screen.route, Route::Conversation)
        && (key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT)))
    {
        let backwards = key.modifiers.contains(KeyModifiers::ALT);
        return Ok((
            true,
            Some(JobsAction::CycleAgent(if backwards { -1 } else { 1 })),
        ));
    }
    if changes.open && key.code == KeyCode::Tab && conversation.transcript_area.width > 0 {
        changes.focused = !changes.focused;
        return Ok((true, None));
    }
    if changes.open && changes.focused {
        match key.code {
            KeyCode::Esc => changes.close(),
            KeyCode::Up => changes.panel.move_file(-1),
            KeyCode::Down => changes.panel.move_file(1),
            KeyCode::PageUp => changes.panel.scroll_hunks(-10),
            KeyCode::PageDown => changes.panel.scroll_hunks(10),
            _ => {}
        }
        return Ok((true, None));
    }
    Ok((false, None))
}
