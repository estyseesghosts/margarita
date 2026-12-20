//! The completion dispatcher: one family owns each reply.
//!
//! The family is decided from the completion itself, then the whole value is
//! handed to that family's leaf. No family looks up another's pending state.

use crate::service::ClientService;

use super::super::App;
use super::super::Completion;

/// The family a completion belongs to.
enum Family {
    Prompt,
    Queue,
    Interaction,
    Session,
    Command,
    Manage,
}

impl Family {
    fn of(completion: &Completion) -> Self {
        match completion {
            Completion::Prompt { .. }
            | Completion::Created { .. }
            | Completion::NewLocationRead { .. }
            | Completion::DraftSaved { .. }
            | Completion::PendingModelSaved { .. }
            | Completion::PendingModelLoaded { .. }
            | Completion::Opened { .. }
            | Completion::OlderLoaded { .. }
            | Completion::MentionFiles { .. } => Self::Prompt,
            Completion::Queue { .. }
            | Completion::Mutation { .. }
            | Completion::Imported { .. }
            | Completion::Interrupt { .. } => Self::Queue,
            Completion::Interaction { .. }
            | Completion::FormGet { .. }
            | Completion::PermissionRules { .. }
            | Completion::PermissionPolicy { .. }
            | Completion::PermissionCycle { .. }
            | Completion::PermissionSet { .. } => Self::Interaction,
            Completion::Revert { .. }
            | Completion::RewindPreview { .. }
            | Completion::HistoryRevert { .. }
            | Completion::AgentSwitch { .. }
            | Completion::MarkViewed { .. } => Self::Session,
            Completion::Command { .. }
            | Completion::Plan { .. }
            | Completion::UsageLimits { .. }
            | Completion::Compaction { .. }
            | Completion::Diff { .. }
            | Completion::GoalChange { .. }
            | Completion::SessionAction { .. }
            | Completion::SideQuestion { .. }
            | Completion::SessionStats { .. }
            | Completion::VcsRead { .. }
            | Completion::ShellInventory { .. }
            | Completion::ShellRecord { .. }
            | Completion::Notice { .. } => Self::Command,
            Completion::McpMutation { .. }
            | Completion::McpResources { .. }
            | Completion::SkillFile { .. }
            | Completion::SkillActivated { .. }
            | Completion::SkillConfigured { .. } => Self::Manage,
        }
    }
}

impl App {
    pub(in crate::app::shell) async fn complete(
        &mut self,
        service: &mut ClientService,
        completion: Completion,
    ) {
        match Family::of(&completion) {
            Family::Prompt => self.complete_prompt(service, completion).await,
            Family::Queue => self.complete_queue(service, completion).await,
            Family::Interaction => self.complete_interaction(service, completion).await,
            Family::Session => self.complete_session(service, completion).await,
            Family::Command => self.complete_command(service, completion).await,
            Family::Manage => self.complete_manage(completion),
        }
    }

    /// Settles MCP and skill management replies in the overlay that asked.
    fn complete_manage(&mut self, completion: Completion) {
        match completion {
            Completion::McpMutation {
                session,
                action,
                result,
            } => self.complete_mcp_mutation(&session, &action, result),
            Completion::McpResources {
                session,
                server,
                result,
            } => self.complete_mcp_resources(&session, &server, result),
            Completion::SkillFile {
                session,
                read,
                result,
            } => self.complete_skill_file(&session, &read, result),
            Completion::SkillActivated {
                session,
                name,
                result,
            } => self.complete_skill_activation(&session, &name, result),
            Completion::SkillConfigured {
                session,
                action,
                outcome,
            } => self.complete_skill_config(&session, &action, outcome),
            _ => {}
        }
    }
}
