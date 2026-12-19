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

use super::super::draw::AgentRowData;

/// A shell operation a jobs key asked for, applied by the router.
pub(in crate::app::shell) enum JobsAction {
    ReturnToParent,
    OpenChild,
    OpenChildSession(identity::SessionKey),
    StopChild,
    KillShell(runtime::JobInfo),
    /// Read one shell's authoritative record for its detail view.
    ReadShell(runtime::JobInfo),
    RequestChanges,
    CyclePermissions {
        half: super::super::operations::PolicyHalf,
    },
    CycleAgent(isize),
}

/// Keys while the agent list is focused (C3-04). Reports whether the key was
/// consumed and the shell action it asked for.
pub(in crate::app::shell) fn agent_key(
    conversation: &mut Conversation,
    catalog: &mut Catalog,
    key: KeyEvent,
) -> Result<(bool, Option<JobsAction>)> {
    let Some(focused) = catalog.agent_focus else {
        return Ok((false, None));
    };
    let rows = super::super::draw::agent_rows(conversation);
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
                conversation.root_jobs_mut().select(&job_id);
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
    conversation: &mut Conversation,
    key: KeyEvent,
) -> Option<JobsAction> {
    let jobs = &mut conversation.jobs;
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
            // A shell's detail asks the server for its authoritative record;
            // the tail alone cannot say whether the process ended.
            let selected = jobs.selected_job().cloned();
            jobs.set_detail_open(true);
            if let Some(job) = selected.filter(|job| job.kind == "shell" && job.shell_id.is_some())
            {
                return Some(JobsAction::ReadShell(job));
            }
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
    screen: &mut Screen,
    changes: &mut Changes,
    catalog: &mut Catalog,
    key: KeyEvent,
) -> Result<(bool, Option<JobsAction>)> {
    if catalog.agent_focus.is_some() && matches!(screen.route, Route::Conversation) {
        let (consumed, action) = agent_key(conversation, catalog, key)?;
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
    // Alt+M, and Ctrl+Shift+Tab where the terminal reports it
    // distinctly (BackTab carrying CONTROL, which the disambiguation
    // flags in main.rs ask supporting terminals to send), cycle the
    // permission mode. Plain Shift+Tab still cycles the agent below;
    // where the encoding cannot tell the two apart nothing changes.
    if matches!(screen.route, Route::Conversation)
        && ((key.code == KeyCode::Char('m') && key.modifiers.contains(KeyModifiers::ALT))
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && (key.code == KeyCode::BackTab
                    || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT)))))
    {
        // Alt+Shift+M is the sandbox twin of Alt+M; the terminal-only
        // Ctrl+Shift+Tab spelling keeps cycling the single reported mode.
        let half = if key.code == KeyCode::Char('m') && key.modifiers.contains(KeyModifiers::SHIFT)
        {
            super::super::operations::PolicyHalf::Sandbox
        } else {
            super::super::operations::PolicyHalf::Approval
        };
        return Ok((true, Some(JobsAction::CyclePermissions { half })));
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
#[cfg(test)]
mod tests {
    use super::side_panel_key;
    use super::JobsAction;
    use crate::app::catalog::Catalog;
    use crate::app::changes::Changes;
    use crate::app::conversation::Conversation;
    use crate::app::screen::Route;
    use crate::app::screen::Screen;
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> (bool, Option<JobsAction>) {
        let mut conversation = Conversation::new();
        let mut screen = Screen::new(false);
        screen.route = Route::Conversation;
        let mut changes = Changes::new();
        let mut catalog = Catalog::new();
        side_panel_key(
            &mut conversation,
            &mut screen,
            &mut changes,
            &mut catalog,
            KeyEvent::new(code, modifiers),
        )
        .expect("the key is handled")
    }

    #[test]
    fn alt_m_cycles_permissions_but_plain_m_does_not() {
        let (consumed, action) = key(KeyCode::Char('m'), KeyModifiers::ALT);
        assert!(consumed);
        assert!(matches!(
            action,
            Some(JobsAction::CyclePermissions {
                half: crate::app::shell::operations::PolicyHalf::Approval
            })
        ));
        let (consumed, action) = key(KeyCode::Char('m'), KeyModifiers::NONE);
        assert!(!consumed);
        assert!(action.is_none());
        let (consumed, action) = key(KeyCode::Char('m'), KeyModifiers::ALT | KeyModifiers::SHIFT);
        assert!(consumed);
        assert!(matches!(
            action,
            Some(JobsAction::CyclePermissions {
                half: crate::app::shell::operations::PolicyHalf::Sandbox
            })
        ));
    }
}
