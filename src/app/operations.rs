//! Typed OpenCode operations and asynchronous completion reconciliation.

use std::path::PathBuf;

use anyhow::Context;

use anyhow::Result;
use client_core::ComposerIntent;
use client_core::LocalInvocation;
use client_core::OperationOutcome;
use client_core::SessionMutation;
use client_core::{CommandCatalog, IntentContext};
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use harness_api::ModelRef;
use harness_api::PromptDraft;
use identity::SessionId;
use identity::SessionKey;
use runtime::CommandOutcome;
use runtime::CreateSessionOutcome;
use runtime::DiffOutcome;
use runtime::InteractionReplyOutcome;
use runtime::SubmissionOutcome;
use tokio::task::JoinSet;

use crate::catalog::CatalogChoice;

use crate::catalog::CatalogKind;

use crate::catalog::CatalogPicker;

use crate::catalog::PickerAction;
use crate::catalog::PickerScope;
use identity::LocationKey;
use identity::ServerId;

use super::{
    NewChoice, NewEditor, NewLocationDefaults, NewLocationRead, NewModelSource, Notice,
    StoredSubmission,
};
use crate::draft_store;
use crate::editor::Editor;
use crate::export;
use crate::history::HistoryAction;
use crate::history::HistoryView;
use crate::local_extension::LocalExtension;
use crate::model_defaults;
use crate::model_defaults::DefaultScope;
use crate::model_defaults::ModelDefaultAction;
use crate::plan::PlanState;
use crate::plan::PlanView;
use crate::rewind::FilesChoice;
use crate::rewind::RewindAction;
use crate::rewind::RewindMode;
use crate::rewind::RewindView;
use crate::service::ClientService;

use super::App;

use super::Completion;
use super::RevertStep;

use super::Route;
use super::Settling;
use super::SettlingKind;

/// Why turn removal cannot open under one reported history-revert
/// capability state, when it cannot. Ready and unproven both pass: the
/// feature is offered, and evidence is recorded only after use.
pub(super) fn remove_turns_refusal(history_revert: runtime::Capability) -> Option<&'static str> {
    history_revert
        .reason()
        .map(|_| "/revert is not available on this server.")
}

/// Display fallback: the blocking files a rewind-conflict refusal
/// names in its message, when the refusal is one. The typed
/// conflicts on the runtime outcome are consumed first; this parse
/// of the backend's stable message prefix (see
/// BackendError::rewind_conflict) only covers outcomes that carry
/// no typed files.
pub(super) fn rewind_conflict_files(reason: &str) -> Option<Vec<String>> {
    let files = reason.strip_prefix("rewind conflicts with changed files: ")?;
    let files: Vec<String> = files
        .split(", ")
        .map(str::trim)
        .filter(|file| !file.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    (!files.is_empty()).then_some(files)
}

/// One snapshot field for a notice line: server text with terminal
/// controls flattened, never trusted raw.
fn info_field(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_control() || ch == '\n' {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// The `/info` line for one session summary: id, title, model, agent
/// and directory, as the snapshot reports them.
fn info_text(summary: &runtime::SessionSummary) -> String {
    let model = summary.model.as_ref().map_or_else(
        || "Unknown".to_owned(),
        |model| {
            let variant = model
                .variant
                .as_ref()
                .map_or_else(String::new, |variant| format!(" ({variant})"));
            format!("{}/{}{variant}", model.provider_id, model.id)
        },
    );
    let title = if summary.title.trim().is_empty() {
        "Untitled"
    } else {
        summary.title.as_str()
    };
    format!(
        "Session {} · {} · Model {} · Agent {} · {}",
        summary.key.session().as_str(),
        info_field(title),
        info_field(&model),
        info_field(summary.agent.as_deref().unwrap_or("Unknown")),
        info_field(&summary.location),
    )
}
/// The prompt policy the target session's harness reported, from
/// that server's latest snapshot: attachment admission, mention
/// dialect and rewind model. This is the form dispatch and rewind
/// preparation use, keyed by the session being acted on rather
/// than by whatever snapshot is visible.
///
/// An unattached target server falls back to the fail-closed
/// default (plain text, no rewind); a harness that reports nothing
/// publishes that default itself.
pub(super) fn target_prompt_policy(
    service: &ClientService,
    session: &SessionKey,
) -> harness_api::PromptPolicy {
    service
        .coordinator()
        .prompt_policy(session)
        .unwrap_or_default()
}

/// How the target session's harness rewinds, as it reported; the
/// fail-closed default for an unattached target.
pub(super) fn target_rewind_model(
    service: &ClientService,
    session: &SessionKey,
) -> harness_api::RewindModel {
    target_prompt_policy(service, session).rewind_model
}

impl App {
    /// The tree root of `owner` in the current snapshot: the session a
    /// reply may be prepared against. Core accepts a request owned by the
    /// shown session or a descendant, so a picker row for a sibling or the
    /// parent prepares against their shared root, never against the
    /// sibling that happens to be displayed. An unknown owner anchors to
    /// itself, which core then judges directly.
    pub(super) fn ownership_anchor(
        sessions: &[runtime::SessionSummary],
        owner: &SessionKey,
    ) -> SessionKey {
        let mut current = owner.clone();
        let mut visited = std::collections::BTreeSet::new();
        loop {
            if !visited.insert(current.clone()) {
                return current;
            }
            let parent = sessions
                .iter()
                .find(|summary| summary.key == current)
                .and_then(|summary| summary.parent.as_ref());
            match parent {
                Some(parent) => current = SessionKey::new(owner.server(), parent.clone()),
                None => return current,
            }
        }
    }

    pub(super) fn action(&self, steer: bool) -> client_core::ComposerAction {
        let busy = self.conversation.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.sessions.iter().any(|summary| {
                Some(&summary.key) == self.conversation.session.as_ref()
                    && summary.activity.is_working()
            })
        });
        client_core::resolve_composer_action(busy, steer)
    }

    pub(super) async fn submit(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        steer: bool,
    ) -> Result<()> {
        self.submit_with_intent(service, effects, steer, false)
            .await
    }

    pub(super) async fn submit_with_intent(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        steer: bool,
        literal: bool,
    ) -> Result<()> {
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        let Some(draft) = self.composer.drafts.get(&session) else {
            return Ok(());
        };
        if draft.pending || draft.editor.text().trim().is_empty() {
            return Ok(());
        }
        // Expansion first: local commands, goal parsing, classification
        // and dispatch all see the full pasted text.
        let input = super::expand_pastes(draft.editor.text(), &draft.pastes);
        let revision = draft.revision;
        if !literal {
            if let Some(extension) = crate::local_extension::parse(&input) {
                return self
                    .local_extension(service, effects, &session, revision, extension)
                    .await;
            }
            if let Some(command) = crate::goal::parse_command(&input) {
                // The visible snapshot is the one the reader acted on; refuse
                // before dispatch when it says this harness has no goals.
                if matches!(command, Ok(crate::goal::GoalCommand::Change(_))) {
                    if let Some(reason) = self.conversation.snapshot.as_ref().and_then(|snapshot| {
                        snapshot
                            .capabilities
                            .state(harness_api::Feature::Goals)
                            .reason()
                    }) {
                        anyhow::bail!("native goals are unavailable: {reason}");
                    }
                }
                return self.native_goal(service, effects, &session, command).await;
            }
            if crate::review::is_command(&input) && self.open_review()? {
                return Ok(());
            }
            // `/requests` is the typed alias for F4 (the request inbox).
            if input.trim() == "/requests" {
                self.open_requests();
                return Ok(());
            }
        }
        let intent = if literal {
            ComposerIntent::Prompt(input.clone())
        } else {
            let snapshot = service.snapshot(session.server());
            let ready = snapshot
                .as_deref()
                .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready);
            let commands = ready
                .and_then(|snapshot| snapshot.catalog_for(&session))
                .and_then(|catalog| catalog.commands.loaded());
            client_core::classify_composer_text(
                &input,
                IntentContext {
                    has_session: true,
                    connected: ready.is_some(),
                    has_attachments: false,
                    catalog: commands.map_or(CommandCatalog::Unavailable, CommandCatalog::Current),
                    capabilities: ready.map(|snapshot| snapshot.capabilities),
                },
            )
        };
        match intent {
            ComposerIntent::Prompt(text) => {
                self.dispatch_prompt(service, effects, &session, input, text, steer)
                    .await?;
            }
            ComposerIntent::LocalCommand(LocalInvocation::Steer(text)) => {
                self.dispatch_prompt(service, effects, &session, input, text, true)
                    .await?;
            }
            ComposerIntent::Invalid(error) => return Err(error.into()),
            ComposerIntent::ShellCommand(command) => {
                let prepared = service.coordinator_mut().prepare_shell(&session, command)?;
                let task = effects.spawn(async move {
                    Completion::Command {
                        result: prepared.dispatch().await,
                        revision,
                    }
                });
                self.track_settling(task.id(), &session, false);
            }
            ComposerIntent::ServerCommand { name, arguments } => {
                // A server command takes the composer's delivery like a
                // prompt: steer into the running turn, queue behind it, or
                // run now when idle. The core decides which, by the same rule.
                let args = PromptDraft {
                    text: arguments,
                    delivery: Some(self.action(steer).delivery()),
                    ..PromptDraft::default()
                };
                let prepared = service
                    .coordinator_mut()
                    .prepare_named_command(&session, name, args)?;
                let task = effects.spawn(async move {
                    Completion::Command {
                        result: prepared.dispatch().await,
                        revision,
                    }
                });
                self.track_settling(task.id(), &session, false);
            }
            ComposerIntent::LocalCommand(LocalInvocation::Compact) => {
                self.request_compaction(service, effects, &session, revision)?;
            }
            ComposerIntent::LocalCommand(command) => {
                let mut defer_local_clear = false;
                match command {
                    LocalInvocation::Transcript => {
                        self.detailed = !self.detailed;
                        self.project();
                    }
                    LocalInvocation::Diff => self.request_changes(service, effects, None)?,
                    LocalInvocation::History => self.open_history()?,
                    LocalInvocation::Rewind => {
                        self.open_rewind(service, effects, RewindMode::Staged)?
                    }
                    LocalInvocation::Revert => {
                        self.open_rewind(service, effects, RewindMode::RemoveTurns)?
                    }
                    LocalInvocation::Criteria(text) => {
                        self.criteria_command(service, effects, &session, text)?
                    }
                    LocalInvocation::Plan(request) => {
                        self.plan_command(service, effects, &session, request)
                            .await?
                    }
                    LocalInvocation::Sessions => {
                        self.overview.select_session(&session);
                        self.route = Route::Overview;
                    }
                    LocalInvocation::Help => self.open_help(),
                    LocalInvocation::Queue => self.open_queue(),
                    LocalInvocation::Export => {
                        self.base_for_overlay();
                        self.route = Route::Export(Editor::new())
                    }
                    LocalInvocation::Status => self.open_status(service, effects)?,
                    LocalInvocation::Usage => self.open_usage(service, effects)?,
                    LocalInvocation::Agent(None) => self.open_catalog(CatalogKind::Agent)?,
                    LocalInvocation::Model(None) => self.open_catalog(CatalogKind::Model)?,
                    LocalInvocation::Interrupt => {
                        self.interrupt(service, effects, session.clone())?
                    }
                    LocalInvocation::CopyLastResponse => {
                        self.notice = self.copy_last_response(); // Notice already carries tone
                    }
                    LocalInvocation::New => {
                        // A blank new session in this conversation's directory,
                        // created on the server with its first prompt.
                        self.overview_project = self
                            .session_summary()
                            .and_then(|summary| {
                                identity::LocationKey::try_new(summary.location.clone()).ok()
                            })
                            .map(|location| (location, session.server()));
                        self.fresh = true;
                        self.overview_focused = true;
                        self.fresh_greeting =
                            margarita_ui::welcome::greeting(&self.recent_greetings);
                        self.route = Route::Overview;
                    }
                    LocalInvocation::Fork => {
                        self.mutate(
                            service,
                            effects,
                            &session,
                            SessionMutation::Fork { before: None },
                        )?;
                    }
                    LocalInvocation::Rename(title) => {
                        self.mutate(
                            service,
                            effects,
                            &session,
                            SessionMutation::Rename { title },
                        )?;
                    }
                    LocalInvocation::Agent(Some(id)) => {
                        let prepared = service
                            .coordinator_mut()
                            .prepare_switch_agent(&session, id)?;
                        let target = session.clone();
                        // The draft is cleared by the completion arm on
                        // success, kept on failure. Clearing it here
                        // would lose the typed command to a failed switch.
                        defer_local_clear = true;
                        let task = effects.spawn(async move {
                            let outcome = prepared.dispatch().await;
                            let succeeded = matches!(outcome.result, Ok(Ok(())));
                            Completion::AgentSwitch {
                                session: target,
                                revision,
                                text: switch_notice(outcome),
                                succeeded,
                            }
                        });
                        self.track_settling(task.id(), &session, false);
                    }
                    LocalInvocation::Model(Some(choice)) => {
                        let snapshot = service
                            .snapshot(session.server())
                            .context("waiting for the server snapshot")?;
                        let model = ModelRef {
                            id: choice.model,
                            provider_id: choice.provider,
                            variant: choice.variant,
                        };
                        self.defer_model(&snapshot, session.clone(), model);
                    }
                    LocalInvocation::Effort(variant) => {
                        let snapshot = service
                            .snapshot(session.server())
                            .context("waiting for the server snapshot")?;
                        let current =
                            self.composer
                                .pending_models
                                .get(&session)
                                .cloned()
                                .or_else(|| {
                                    snapshot
                                        .sessions
                                        .iter()
                                        .find(|summary| summary.key == session)
                                        .and_then(|summary| {
                                            summary
                                                .pending_model
                                                .clone()
                                                .or_else(|| summary.model.clone())
                                        })
                                });
                        let mut model = current.context("this session has no model yet")?;
                        model.variant = Some(variant);
                        self.defer_model(&snapshot, session.clone(), model);
                    }
                    LocalInvocation::Steer(_) => {
                        anyhow::bail!("steer is dispatched before local command handling")
                    }
                    LocalInvocation::Compact => {
                        anyhow::bail!("compaction is dispatched before local command handling")
                    }
                }
                if !defer_local_clear {
                    self.finish_command_draft(service, &session, revision, true)
                        .await?;
                }
            }
            // A future intent this build does not know must not run.
            _ => anyhow::bail!("unsupported composer intent"),
        }
        Ok(())
    }

    /// Dispatches undo/redo as named server commands: the daemon's
    /// core commands, run through the same named-command path as a
    /// catalogued server command.
    fn server_command(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        revision: u64,
        name: &str,
        arguments: String,
    ) -> Result<()> {
        let args = PromptDraft {
            text: arguments,
            delivery: Some(self.action(false).delivery()),
            ..PromptDraft::default()
        };
        let prepared =
            service
                .coordinator_mut()
                .prepare_named_command(session, name.to_owned(), args)?;
        let task = effects.spawn(async move {
            Completion::Command {
                result: prepared.dispatch().await,
                revision,
            }
        });
        self.track_settling(task.id(), session, false);
        Ok(())
    }

    async fn local_extension(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        revision: u64,
        extension: LocalExtension,
    ) -> Result<()> {
        match extension {
            LocalExtension::ModelDefault(action) => {
                self.model_default_command(session, action).await?;
            }
            LocalExtension::Effort => self.open_effort()?,
            LocalExtension::Revert => {
                // `/revert` removes turns only; it needs the harness's
                // history-only operation, not staged rewinds.
                let snapshot = self
                    .conversation
                    .snapshot
                    .as_ref()
                    .context("waiting for the server snapshot")?;
                if snapshot
                    .capabilities
                    .state(harness_api::Feature::HistoryRevert)
                    .reason()
                    .is_some()
                {
                    anyhow::bail!("/revert is not available on this server.");
                }
                self.open_rewind(service, effects, RewindMode::RemoveTurns)?;
            }
            LocalExtension::Undo(arguments) => {
                if crate::local_extension::undo_arguments_valid(&arguments) {
                    self.server_command(service, effects, session, revision, "undo", arguments)?;
                } else {
                    self.notice_info("Usage: /undo [count]");
                }
            }
            LocalExtension::Redo(arguments) => {
                if crate::local_extension::redo_arguments_valid(&arguments) {
                    self.server_command(service, effects, session, revision, "redo", arguments)?;
                } else {
                    self.notice_info("Usage: /redo");
                }
            }
            LocalExtension::DiffTurn => {
                let from = self.newest_user_message();
                if from.is_none() {
                    self.notice_info("No user message is loaded; showing the newest turn.");
                }
                self.request_changes(service, effects, from)?;
            }
            LocalExtension::DiffScope(scope) => {
                self.server_command(service, effects, session, revision, "diff", scope)?;
            }
            LocalExtension::DiffUnknown => {
                self.notice_info("Usage: /diff [turn|working|all]");
            }
            LocalExtension::CompactArgs(arguments) => {
                if crate::local_extension::compact_arguments_valid(&arguments) {
                    self.request_compaction_with_args(
                        service, effects, session, revision, arguments,
                    )?;
                } else {
                    self.notice_info("Usage: /compact [--from <seq>] [--to <seq>] [focus]");
                }
            }
            LocalExtension::Children => {
                self.children_command(service).await?;
            }
            LocalExtension::Parent => {
                self.parent_command(service).await;
            }
            LocalExtension::Attach(prefix) => {
                self.attach_command(service, &prefix).await;
            }
            LocalExtension::Info => {
                self.info_command();
            }
        }
        self.finish_command_draft(service, session, revision, true)
            .await
    }

    /// `/children`: switch to a child session. One child opens
    /// directly; several focus the existing agent list when it can
    /// show them, and the notice always names them so a prefix for
    /// `/attach` is at hand.
    async fn children_command(&mut self, service: &mut ClientService) -> Result<()> {
        let root = self.root_session_key().context("select a session first")?;
        let Some(snapshot) = self.conversation.snapshot.clone() else {
            self.notice_info("Waiting for the server snapshot.");
            return Ok(());
        };
        let children = snapshot.children_of(&root);
        match children.len() {
            0 => {
                self.notice_info("This session has no children.");
            }
            1 => {
                let child = children[0].key.clone();
                self.open_child_session(service, &child).await?;
            }
            count => {
                self.refresh_jobs();
                if !self.agent_rows().is_empty() {
                    let first_child = self
                        .agent_rows()
                        .iter()
                        .position(|row| matches!(row, crate::app::draw::AgentRowData::Child { .. }))
                        .unwrap_or(0);
                    self.agent_focus = Some(first_child);
                }
                let names: Vec<String> = children
                    .iter()
                    .map(|child| {
                        format!(
                            "{} ({})",
                            info_field(&child.title),
                            child.key.session().as_str()
                        )
                    })
                    .collect();
                self.notice_info(format!(
                    "{count} children · {} · /attach <prefix> opens one",
                    names.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// `/parent`: return from a viewed child to its parent, the
    /// command form of Esc.
    async fn parent_command(&mut self, service: &mut ClientService) {
        if self.conversation.parent.is_none() {
            self.notice_info("This session has no parent to return to.");
            return;
        }
        if let Err(error) = self.return_to_parent(service).await {
            self.notice_error(error.to_string());
        }
    }

    /// `/attach <prefix>`: resume the session whose id uniquely
    /// starts with the prefix, among this server's catalog. An
    /// ambiguous prefix lists its matches; none match, nothing moves.
    async fn attach_command(&mut self, service: &mut ClientService, prefix: &str) {
        let prefix = prefix.trim();
        if prefix.is_empty() || prefix.contains(char::is_whitespace) {
            self.notice_info("Usage: /attach <session-id-prefix>");
            return;
        }
        let Some(snapshot) = self.conversation.snapshot.clone() else {
            self.notice_info("Waiting for the server snapshot.");
            return;
        };
        let mut matches: Vec<_> = snapshot
            .sessions
            .iter()
            .filter(|summary| summary.key.session().as_str().starts_with(prefix))
            .collect();
        matches.sort_by(|left, right| {
            left.key
                .session()
                .as_str()
                .cmp(right.key.session().as_str())
        });
        match matches.len() {
            0 => {
                self.notice_error(format!("No session matches '{prefix}'."));
            }
            1 => {
                let target = matches[0].key.clone();
                let saved_parent = self.conversation.parent.take();
                let saved_restoring = self.conversation.restoring_parent.take();
                if let Err(error) = self.open(service, target).await {
                    self.conversation.parent = saved_parent;
                    self.conversation.restoring_parent = saved_restoring;
                    self.notice_error(error.to_string());
                }
            }
            count => {
                let names: Vec<String> = matches
                    .iter()
                    .map(|summary| {
                        format!(
                            "{} ({})",
                            summary.key.session().as_str(),
                            info_field(&summary.title)
                        )
                    })
                    .collect();
                self.notice_error(format!(
                    "Session prefix '{prefix}' is ambiguous ({count} matches): {}",
                    names.join(", ")
                ));
            }
        }
    }

    /// `/info`: the session's basic facts from the snapshot, on the
    /// notice line. The status overlay carries the fuller reading.
    fn info_command(&mut self) {
        let Some(summary) = self.session_summary().cloned() else {
            self.notice_info("No session is open yet.");
            return;
        };
        self.notice_info(info_text(&summary));
    }
    /// `/model default show|set|clear [user|project]`.
    ///
    /// Only an explicit command writes a pin. A pin is stored through the
    /// shared revisioned [`client_core::model_choice`] record so another
    /// process's unrelated scope is never overwritten.
    async fn model_default_command(
        &mut self,
        session: &SessionKey,
        action: Option<ModelDefaultAction>,
    ) -> Result<()> {
        let Some(action) = action else {
            self.notice_info("Usage: /model default [show|set|clear] [user|project]");
            return Ok(());
        };
        let Some(storage) = self.persistence.storage.clone() else {
            self.notice_info("Local storage is not available.");
            return Ok(());
        };
        let location = self
            .session_summary()
            .map(|summary| summary.location.clone())
            .unwrap_or_default();
        if location.is_empty()
            && matches!(
                action,
                ModelDefaultAction::Set(DefaultScope::Project)
                    | ModelDefaultAction::Clear(DefaultScope::Project)
            )
        {
            self.notice_info("This session's directory is not available for a project default.");
            return Ok(());
        }
        match action {
            ModelDefaultAction::Show => {
                let user_key = model_defaults::key(DefaultScope::User, session.server(), &location);
                let project_key =
                    model_defaults::key(DefaultScope::Project, session.server(), &location);
                let user = storage
                    .read_preference(user_key)
                    .await
                    .context("read the application model default")?;
                let project = storage
                    .read_preference(project_key)
                    .await
                    .context("read the project model default")?;
                let current = self
                    .session_summary()
                    .and_then(|summary| summary.model.as_ref())
                    .or_else(|| self.composer.pending_models.get(session));
                let current = current.map_or_else(
                    || "no confirmed model".to_owned(),
                    model_defaults::format_model,
                );
                let mut pins = Vec::new();
                for (label, stored) in [("user", &user), ("project", &project)] {
                    match model_defaults::decode_state(stored.as_deref()) {
                        model_defaults::DecodedPin::Pinned(preference) => {
                            if let Some(model) = preference.model {
                                pins.push(format!(
                                    "{label} {}",
                                    model_defaults::format_model(&model)
                                ));
                            }
                        }
                        model_defaults::DecodedPin::Unreadable => {
                            pins.push(format!("{label} pin unreadable; clear it to remove it"));
                        }
                        model_defaults::DecodedPin::Absent => {}
                    }
                }
                let pins = if pins.is_empty() {
                    "nothing pinned".to_owned()
                } else {
                    pins.join(" · ")
                };
                self.notice_info(format!("New sessions use {current}. Pins: {pins}."));
            }
            ModelDefaultAction::Set(scope) => {
                if self.composer.pending_models.contains_key(session) {
                    self.notice_info("Apply or cancel the pending model change before pinning.");
                    return Ok(());
                }
                let Some(model) = self
                    .session_summary()
                    .and_then(|summary| summary.model.clone())
                else {
                    self.notice_info("This session reports no model to pin.");
                    return Ok(());
                };
                let preference = client_core::SessionPreference {
                    model: Some(model.clone()),
                    agent: None,
                };
                let key = model_defaults::key(scope, session.server(), &location);
                let value = Some(preference);
                storage
                    .update_preference(key, move |stored| {
                        client_core::model_choice::write_pin(stored.as_deref(), value)
                    })
                    .await
                    .context("save the model default")?;
                self.notice_info(format!(
                    "Pinned {} for {}.",
                    model_defaults::format_model(&model),
                    scope.label()
                ));
                self.invalidate_new_location_pins(scope, session.server(), &location, false);
            }
            ModelDefaultAction::Clear(scope) => {
                let key = model_defaults::key(scope, session.server(), &location);
                let stored = storage
                    .read_preference(key.clone())
                    .await
                    .context("read the model default")?;
                let state = model_defaults::decode_state(stored.as_deref());
                if matches!(state, model_defaults::DecodedPin::Absent) {
                    self.notice_info(format!("No {} default is pinned.", scope.label()));
                    return Ok(());
                }
                let unreadable = matches!(state, model_defaults::DecodedPin::Unreadable);
                storage
                    .update_preference(key, move |stored| {
                        if unreadable {
                            Some(model_defaults::cleared_record())
                        } else {
                            client_core::model_choice::write_pin(stored.as_deref(), None)
                        }
                    })
                    .await
                    .context("clear the model default")?;
                self.notice_info(format!("Cleared the {} default.", scope.label()));
                self.invalidate_new_location_pins(scope, session.server(), &location, true);
            }
        }
        Ok(())
    }

    /// Drops a cached blank-session read so a pin written or cleared now is
    /// observed the next time that target is shown. An explicit CLI or picker
    /// choice is never replaced.
    fn invalidate_new_location_pins(
        &mut self,
        scope: DefaultScope,
        server: ServerId,
        location: &str,
        cleared: bool,
    ) {
        match scope {
            DefaultScope::Project => {
                self.new_location_reads
                    .retain(|read| read.server != server || read.location.as_str() != location);
                self.new_location_failed_reads
                    .retain(|read| read.server != server || read.location.as_str() != location);
                let current = self
                    .new_choice_target
                    .as_ref()
                    .is_some_and(|(target, owner)| target.as_str() == location && *owner == server);
                if current {
                    Self::reset_choice_for_cleared_pin(&mut self.new_choice, cleared);
                }
                for (target, choice) in &mut self.new_choices {
                    if target.0.as_str() == location && target.1 == server {
                        Self::reset_choice_for_cleared_pin(choice, cleared);
                    }
                }
            }
            DefaultScope::User => {
                self.new_location_reads.clear();
                self.new_location_failed_reads.clear();
                Self::reset_choice_for_cleared_pin(&mut self.new_choice, cleared);
                for choice in self.new_choices.values_mut() {
                    Self::reset_choice_for_cleared_pin(choice, cleared);
                }
            }
        }
    }

    fn reset_choice_for_cleared_pin(choice: &mut NewChoice, cleared: bool) {
        let relevant = if cleared {
            matches!(choice.model_source, NewModelSource::Pin)
        } else {
            matches!(
                choice.model_source,
                NewModelSource::Pin | NewModelSource::Inherited | NewModelSource::ServerDefault
            )
        };
        if relevant {
            choice.model = None;
            choice.model_source = NewModelSource::ServerDefault;
            choice.seeded = false;
        }
    }

    async fn dispatch_prompt(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        input: String,
        text: String,
        steer: bool,
    ) -> Result<()> {
        // A steer goes into the running turn, so the deferred model waits for
        // the next ordinary message (amaretto_defer_tests.rs, the defer contract).
        if !steer {
            self.apply_pending_model(service, session).await?;
        }
        let revision = self
            .composer
            .drafts
            .get(session)
            .context("draft is missing")?
            .revision;
        let action = self.action(steer);
        // `@` references become the server's file and agent attachments,
        // resolved against this session's location, as Sandcat desktop
        // sends them. A reference that cannot be sent stops the send.
        let references = {
            let snapshot = self.conversation.snapshot.as_ref();
            let directory = snapshot
                .and_then(|snapshot| snapshot.sessions.iter().find(|item| &item.key == session))
                .map(|summary| summary.location.clone())
                .unwrap_or_default();
            let agents = snapshot
                .and_then(|snapshot| snapshot.catalog_for(session))
                .and_then(|catalog| catalog.agents.loaded())
                .map(|agents| agents.iter().map(|agent| agent.id.clone()).collect())
                .unwrap_or_default();
            client_core::file_reference::draft_references_with_policy(
                &text,
                &directory,
                &agents,
                target_prompt_policy(service, session),
            )
            .map_err(|refused| {
                anyhow::anyhow!("{} can't be sent: {}", refused.mention.text, refused.error)
            })?
        };
        let draft = PromptDraft {
            text,
            files: references.files,
            agents: references.agents,
            delivery: Some(action.delivery()),
            ..PromptDraft::default()
        };
        let record_text = input.clone();
        let prepared = service
            .coordinator_mut()
            .prepare_prompt(session, action, input, draft)?;
        let operation = prepared.operation();
        if let Some(storage) = self.persistence.storage.clone() {
            // Keep the prompt recoverable until the server proves admission.
            // The record is separate from the unsent draft, so newer typing is
            // never overwritten and accepting this prompt removes only it.
            let storage_revision = storage.next_draft_revision();
            let record =
                draft_store::submission_record(&record_text, storage_revision, operation.get());
            let scope = draft_store::scope(session);
            storage
                .submit_draft(session.server(), scope.key(), record)
                .await
                .context("save the prompt before submitting it")?;
            self.submitted.insert(
                operation,
                StoredSubmission {
                    session: session.clone(),
                    revision: storage_revision,
                },
            );
        }
        let dispatch = prepared.dispatch();
        let task = effects.spawn(async move {
            Completion::Prompt {
                result: Box::new(dispatch.await),
                revision,
            }
        });
        self.track_settling(task.id(), session, false);
        Ok(())
    }

    /// Routes `/goal` to the shared native operation for either harness.
    ///
    /// A goal change is a control operation, never a model prompt. `Show`
    /// changes nothing; an unsupported harness explains why instead of
    /// falling back to prose.
    async fn native_goal(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        parsed: Result<crate::goal::GoalCommand, String>,
    ) -> Result<()> {
        let command = parsed.map_err(anyhow::Error::msg)?;
        let snapshot = service
            .snapshot(session.server())
            .context("waiting for the server snapshot")?;
        anyhow::ensure!(
            snapshot.status == runtime::ConnectionStatus::Ready,
            "the harness is not connected"
        );
        match command {
            crate::goal::GoalCommand::Show => {
                self.notice_info(crate::goal::status_text(&snapshot.goal));
                Ok(())
            }
            crate::goal::GoalCommand::Change(action) => {
                let capability = snapshot.capabilities.state(harness_api::Feature::Goals);
                if let Some(reason) = capability.reason() {
                    anyhow::bail!("native goals are unavailable: {reason}");
                }
                let target = snapshot
                    .active
                    .as_ref()
                    .filter(|active| &active.key == session)
                    .map(|active| active.target.clone())
                    .context("the session is not the loaded conversation")?;
                let handle = service
                    .coordinator()
                    .servers()
                    .handle(session.server())
                    .cloned()
                    .context("the harness is not attached")?;
                // Kept so a change that does not succeed can put it back.
                let typed = self
                    .composer
                    .drafts
                    .get(session)
                    .map(|draft| draft.editor.text().to_owned())
                    .filter(|text| !text.is_empty());
                self.edit_session(service, session, |editor| {
                    if editor.text().is_empty() {
                        false
                    } else {
                        editor.set_text(String::new());
                        true
                    }
                });
                let target_session = session.clone();
                let settling_restore = typed.clone();
                let task = effects.spawn(async move {
                    let outcome = handle.change_native_goal(target, action).await;
                    let restore = if matches!(outcome, Ok(CommandOutcome::Succeeded)) {
                        None
                    } else {
                        typed
                    };
                    let text = match outcome {
                        Ok(CommandOutcome::Succeeded) => Notice::info("Goal updated".to_owned()),
                        Ok(
                            CommandOutcome::Rejected { reason }
                            | CommandOutcome::NotAdmitted { reason }
                            | CommandOutcome::LocalOverload { reason }
                            | CommandOutcome::Stale { reason },
                        ) => Notice::error(format!("Goal not changed · {reason}")),
                        Ok(CommandOutcome::Unknown { reason }) => {
                            Notice::error(format!("Goal change unknown · {reason}"))
                        }
                        Ok(_) => Notice::error("Goal change not confirmed".to_owned()),
                        Err(error) => Notice::error(format!("Goal change failed · {error}")),
                    };
                    Completion::GoalChange {
                        session: target_session,
                        text,
                        restore,
                    }
                });
                self.settling.insert(
                    task.id(),
                    Settling {
                        session: Some(session.clone()),
                        kind: SettlingKind::GoalChange {
                            restore: settling_restore,
                        },
                    },
                );
                Ok(())
            }
        }
    }

    pub(super) fn mark_pending(&mut self, session: &SessionKey) {
        if let Some(draft) = self.composer.drafts.get_mut(session) {
            draft.pending = true;
        }
        self.notice.clear();
    }

    /// Holds `session`'s draft pending for one spawned dispatch and remembers
    /// the task, so a task that dies without a completion can release it.
    pub(super) fn track_settling(
        &mut self,
        task: tokio::task::Id,
        session: &SessionKey,
        compaction: bool,
    ) {
        self.settling.insert(
            task,
            Settling {
                session: Some(session.clone()),
                kind: SettlingKind::Draft { compaction },
            },
        );
        self.mark_pending(session);
    }

    async fn finish_command_draft(
        &mut self,
        service: &mut ClientService,
        session: &SessionKey,
        revision: u64,
        accepted: bool,
    ) -> Result<()> {
        let clear = self.composer.drafts.get_mut(session).is_some_and(|draft| {
            draft.pending = false;
            accepted && draft.revision == revision
        });
        if clear {
            self.edit_session(service, session, |editor| {
                editor.set_text(String::new());
                true
            });
        }
        Ok(())
    }

    async fn finish_prompt_draft(
        &mut self,
        session: &SessionKey,
        revision: u64,
        outcome: &OperationOutcome<SubmissionOutcome>,
    ) -> Result<()> {
        let accepted = matches!(&outcome.result, Ok(SubmissionOutcome::Accepted { .. }));
        let unchanged = self.composer.drafts.get_mut(session).is_some_and(|draft| {
            draft.pending = false;
            let unchanged = draft.revision == revision;
            if accepted && unchanged {
                draft.editor.set_text(String::new());
                draft.history = None;
                draft.pastes.clear();
                draft.next_paste = 1;
            }
            unchanged
        });
        let Some(pending) = self.submitted.remove(&outcome.operation) else {
            return Ok(());
        };
        let Some(storage) = self.persistence.storage.clone() else {
            return Ok(());
        };
        let scope = draft_store::scope(session);
        let server = session.server();
        let operation = outcome.operation.get();
        let rejected = matches!(&outcome.result, Ok(SubmissionOutcome::NotAdmitted { .. }));
        if accepted || (rejected && !unchanged) {
            storage
                .settle_submission(server, scope.key(), pending.revision, operation)
                .await
                .context("could not clear the saved prompt")?;
        } else if rejected {
            let text = self
                .composer
                .drafts
                .get(session)
                .map_or_else(String::new, |draft| {
                    super::expand_pastes(draft.editor.text(), &draft.pastes)
                });
            let record = draft_store::draft_record(&text, storage.next_draft_revision());
            storage
                .recover_submission(server, scope.key(), pending.revision, operation, record)
                .await
                .context("could not restore the unsent prompt")?;
        }
        Ok(())
    }

    pub(super) fn interrupt(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: SessionKey,
    ) -> Result<()> {
        // Prepared first: a prepare failure must leave no pending
        // entry behind. Once prepared, the press is recorded before
        // dispatch: a daemon ack is not a stopped turn. Success shows
        // no notice here; the outcome notice waits for the snapshot
        // confirmation in note_pending_interrupts. A dispatch failure
        // settles only its own press in the completion arm.
        let prepared = service.coordinator_mut().prepare_interrupt(&session)?;
        let press = self.track_pending_interrupt(session.clone());
        effects.spawn(async move {
            let result = prepared
                .dispatch()
                .await
                .result
                .map_err(|error| error.to_string());
            Completion::Interrupt {
                session,
                press,
                result,
            }
        });
        Ok(())
    }

    /// Stops the selected running subagent job through its qualified child
    /// session. Shell jobs are deliberately excluded: core has no per-shell kill.
    pub(super) fn stop_selected_child(
        &self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        let Some(job) = self.root_jobs().selected_job() else {
            return Ok(());
        };
        if !crate::jobs::can_stop_child(job) {
            return Ok(());
        }
        let Some(child_id) = job.child_session_id.as_deref() else {
            return Ok(());
        };
        let Some(parent) = self.root_session_key() else {
            return Ok(());
        };
        let child_id = SessionId::try_new(child_id).context("invalid child session id")?;
        let child = SessionKey::new(parent.server(), child_id.clone());
        // A bare child id proves nothing on its own: the same id on the
        // parent's server could name an unrelated session. Only stop a
        // child the snapshot lists as this root's own child.
        let proven = self.conversation.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.sessions.iter().any(|summary| {
                summary.key == child && summary.parent.as_ref() == Some(parent.session())
            })
        });
        anyhow::ensure!(
            proven,
            "cannot prove this child belongs to this session; not stopping it"
        );
        let notice_session = self
            .conversation
            .session
            .clone()
            .unwrap_or_else(|| parent.clone());
        Self::spawn_child_interrupt(service, effects, child, notice_session)
    }

    /// Stops the child session on view while it works, through the same
    /// child interrupt the jobs panel uses. The outcome notice goes to the
    /// child, the session the user is looking at.
    pub(super) fn stop_viewed_child(
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
        child: SessionKey,
    ) -> Result<()> {
        Self::spawn_child_interrupt(service, effects, child.clone(), child)
    }

    fn spawn_child_interrupt(
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
        child: SessionKey,
        notice_session: SessionKey,
    ) -> Result<()> {
        let access = service.coordinator().session_access(&child)?;
        effects.spawn(async move {
            let text = match access.interrupt_child().await {
                Ok(Ok(())) => child_interrupt_success_notice(),
                Ok(Err(reason)) => Notice::error(reason),
                Err(error) => Notice::error(error.to_string()),
            };
            Completion::Notice {
                session: Some(notice_session),
                text,
            }
        });
        Ok(())
    }

    /// Kills one running background shell on the server.
    pub(super) fn kill_shell(
        &self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
        job: &runtime::JobInfo,
    ) -> Result<()> {
        let shell_id = job.shell_id.clone().context("this job has no shell")?;
        let session = self
            .conversation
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
        effects.spawn(async move {
            let text = match handle.remove_shell(target, shell_id).await {
                Ok(Ok(())) => Notice::info("Shell killed".to_owned()),
                Ok(Err(reason)) => Notice::error(reason),
                Err(error) => Notice::error(error.to_string()),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        });
        Ok(())
    }

    pub(super) fn request_changes(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
        from: Option<identity::MessageId>,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("open a session to read its changes")?;
        if let Some(reason) = self.feature_reason(harness_api::Feature::Diff) {
            anyhow::bail!("changes are unavailable on this harness: {reason}");
        }
        let coordinator = service.coordinator();
        let target = coordinator.action_target(&session)?;
        let handle = coordinator
            .servers()
            .handle(session.server())
            .context("the session's server is detached")?
            .clone();
        let ticket = self.changes.begin_turn(session, from.clone());
        self.changes_open = true;
        self.changes_focused = true;
        effects.spawn(async move {
            let outcome = handle
                .session_diff(target, from, None, None)
                .await
                .unwrap_or_else(|error| DiffOutcome::Unavailable {
                    reason: error.to_string(),
                });
            Completion::Diff { ticket, outcome }
        });
        Ok(())
    }

    /// The newest projected user message, as the bare upstream identity the
    /// diff endpoint names. `None` when no user turn is loaded yet.
    pub(super) fn newest_user_message(&self) -> Option<identity::MessageId> {
        let active = self
            .conversation
            .snapshot
            .as_ref()?
            .active
            .as_ref()
            .filter(|active| Some(&active.key) == self.conversation.session.as_ref())?;
        newest_user_message_from(&active.items)
    }

    /// A bare `/effort` opens the existing model picker on the current
    /// model's variants. The default row clears an explicit variant.
    pub(super) fn open_effort(&mut self) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        let snapshot = self
            .conversation
            .snapshot
            .as_ref()
            .context("waiting for the server snapshot")?;
        if let Some(reason) = self.feature_reason(harness_api::Feature::ModelSelection) {
            self.notice_info(format!(
                "Model selection is not available on this harness · {reason}"
            ));
            return Ok(());
        }
        let current = self
            .effective_pending_model(&session)
            .or_else(|| {
                snapshot
                    .sessions
                    .iter()
                    .find(|summary| summary.key == session)
                    .and_then(|summary| summary.model.clone())
            })
            .context("this session has no model yet")?;
        let mut picker = CatalogPicker::from_snapshot(snapshot, &session, CatalogKind::Model)?;
        picker.select_effort(&current);
        if let Some(reason) = picker.variants_refusal() {
            self.notice_info(reason);
            return Ok(());
        }
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.route = Route::Catalog(Box::new(picker));
        Ok(())
    }

    pub(super) fn close_changes(&mut self) {
        self.changes.close();
        self.changes_open = false;
        self.changes_focused = false;
    }

    pub(super) fn export_to(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
        path: &str,
    ) -> Result<()> {
        anyhow::ensure!(!path.trim().is_empty(), "enter a local export destination");
        let session = self
            .conversation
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
        let destination = PathBuf::from(path);
        self.close_overlay();
        self.notice_info("Exporting transcript…");
        effects.spawn(async move {
            let text = match export::export(handle, target, destination).await {
                Ok(messages) => Notice::info(format!("Exported {messages} messages")),
                Err(error) => Notice::error(format!("Export failed · {error:#}")),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        });
        Ok(())
    }

    /// Requests one older history page when the reader reaches the oldest
    /// loaded row and the server reports more. The reading anchor is preserved
    /// by the presentation layer's prepend reconciliation.
    pub(super) fn maybe_load_older(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        if self.conversation.loading_older || !self.conversation.transcript.at_oldest() {
            return Ok(());
        }
        self.load_older_now(service, effects)
    }

    /// Loads one older history page now, for an explicit request.
    /// Shares the in-flight guard and settling registration with the
    /// scroll-driven path, so repeated presses cannot race page loads.
    pub(super) fn load_older_now(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        if self.conversation.loading_older {
            return Ok(());
        }
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        let access = service.coordinator().session_access(&session)?;
        self.conversation.loading_older = true;
        let task = effects.spawn(async move {
            let text = match access.load_older().await {
                Ok(runtime::HistoryOutcome::Loaded { added, more }) => {
                    let suffix = if more { " · more available" } else { "" };
                    Notice::info(format!("Loaded {added} older messages{suffix}"))
                }
                Ok(runtime::HistoryOutcome::Exhausted) => {
                    Notice::info("No older messages".to_owned())
                }
                Ok(runtime::HistoryOutcome::Unavailable { reason }) => Notice::error(reason),
                Err(error) => Notice::error(error.to_string()),
            };
            Completion::OlderLoaded { session, text }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: None,
                kind: SettlingKind::LoadingOlder,
            },
        );
        Ok(())
    }

    /// Cycles the agent for the open session. The shared coordinator validates
    /// the exact catalog entry before dispatch; no local ID is trusted.
    pub(super) fn cycle_agent(
        &self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        delta: isize,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        if let Some(reason) = self.feature_reason(harness_api::Feature::AgentSelection) {
            anyhow::bail!("the selected harness does not offer agent selection: {reason}");
        }
        let snapshot = service
            .snapshot(session.server())
            .context("waiting for the server snapshot")?;
        let mut picker = CatalogPicker::from_snapshot(&snapshot, &session, CatalogKind::Agent)?;
        if let Some(pending) = self.effective_pending_agent(&session) {
            picker.select_agent(&pending);
        }
        picker.step(delta);
        let CatalogChoice::Agent { id, .. } = picker
            .selected_if_current(&snapshot, Some(&session))
            .context("the next agent is unavailable")?
        else {
            anyhow::bail!("the next agent is unavailable");
        };
        let prepared = service
            .coordinator_mut()
            .prepare_switch_agent(&session, id)?;
        effects.spawn(async move {
            Completion::Notice {
                session: Some(session),
                text: switch_notice(prepared.dispatch().await),
            }
        });
        Ok(())
    }

    /// Cycles the open session's permission mode through the server
    /// command path the daemon owns (`/permissions cycle`), mirroring
    /// the agent cycle: the daemon advances and reports the mode, this
    /// side never invents the next value. The policy is re-read after
    /// the dispatch so the footer shows the harness-reported result.
    pub(super) fn cycle_permissions(
        &self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        let snapshot = service
            .snapshot(session.server())
            .context("waiting for the server snapshot")?;
        // Gate on the reported command catalog: a loaded catalog with
        // no `permissions` command means this harness cannot answer
        // the cycle, so refuse before dispatching anything.
        let commands = snapshot
            .catalog_for(&session)
            .and_then(|catalog| catalog.commands.loaded());
        anyhow::ensure!(
            crate::help::permissions_cycle_offered(commands),
            "the selected harness does not offer permission cycling"
        );
        let prepared = service.coordinator_mut().prepare_named_command(
            &session,
            "permissions".to_owned(),
            PromptDraft {
                text: "cycle".to_owned(),
                ..PromptDraft::default()
            },
        )?;
        let location = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == session)
            .map(|summary| summary.location.clone())
            .context("select a session first")?;
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
            .context("waiting for the server snapshot")?;
        effects.spawn(async move {
            let dispatch = match prepared.dispatch().await.result {
                Ok(CommandOutcome::Succeeded) => Ok(()),
                Ok(CommandOutcome::Rejected { reason })
                | Ok(CommandOutcome::NotAdmitted { reason })
                | Ok(CommandOutcome::LocalOverload { reason })
                | Ok(CommandOutcome::Unknown { reason })
                | Ok(CommandOutcome::Stale { reason }) => Err(reason),
                Ok(_) => Err("The permission cycle result is unknown".to_owned()),
                Err(error) => Err(error.to_string()),
            };
            let policy = match &dispatch {
                Ok(()) => match handle.permission_policy(location.clone()).await {
                    Ok(reported) => reported,
                    Err(error) => Err(error.to_string()),
                },
                Err(reason) => Err(reason.clone()),
            };
            Completion::PermissionCycle {
                session,
                location,
                dispatch,
                policy,
            }
        });
        Ok(())
    }
    /// Cycles model variants for the open session's model (or the change
    /// already waiting for the next message). Nothing is sent until then.
    pub(super) fn cycle_effort(&mut self, service: &mut ClientService, delta: isize) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        if let Some(reason) = self.feature_reason(harness_api::Feature::ModelSelection) {
            self.notice_info(format!(
                "Model selection is not available on this harness · {reason}"
            ));
            return Ok(());
        }
        let snapshot = service
            .snapshot(session.server())
            .context("waiting for the server snapshot")?;
        let mut picker = CatalogPicker::from_snapshot(&snapshot, &session, CatalogKind::Model)?;
        if let Some(pending) = self.effective_pending_model(&session) {
            picker.select_model(&pending);
        }
        if let Some(reason) = picker.variants_refusal() {
            self.notice_info(reason);
            return Ok(());
        }
        picker.step_variant(delta);
        let CatalogChoice::Model(model) = picker
            .selected_if_current(&snapshot, Some(&session))
            .context("the next model variant is unavailable")?
        else {
            anyhow::bail!("the next model variant is unavailable");
        };
        self.defer_model(&snapshot, session, model);
        Ok(())
    }

    /// `/copy`: the whole latest response, byte for byte.
    fn copy_last_response(&self) -> Notice {
        let Some(active) = self
            .conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .filter(|active| Some(&active.key) == self.conversation.session.as_ref())
        else {
            return Notice::info("No response to copy yet.".to_owned());
        };
        let latest = active
            .items
            .iter()
            .rev()
            .find(|item| item.kind == projection::ItemKind::AssistantText);
        let candidate = latest.and_then(|item| {
            // A copy action is user-triggered; the shared helper still takes a
            // slice, so pay one pointer collection here, not on render.
            projection::copy::copy_candidates(&active.items.to_vec(), &active.responses, &item.id)
                .into_iter()
                .find(|candidate| candidate.kind == projection::copy::CopyKind::WholeResponse)
        });
        match candidate {
            Some(candidate) => {
                let outcome = crate::clipboard::copy(&candidate.text);
                let message = outcome.notice("the last response");
                if matches!(outcome, crate::clipboard::CopyOutcome::Unavailable(_)) {
                    Notice::error(message)
                } else {
                    Notice::info(message)
                }
            }
            None => Notice::info("No response to copy yet.".to_owned()),
        }
    }

    /// Dispatches a `/fork` or `/rename` for the open session.
    fn mutate(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        mutation: SessionMutation,
    ) -> Result<()> {
        let (feature, action) = match &mutation {
            SessionMutation::Fork { .. } => (harness_api::Feature::Fork, "fork"),
            SessionMutation::Rename { .. }
            | SessionMutation::Archive { .. }
            | SessionMutation::Delete => (harness_api::Feature::SessionEditing, "session editing"),
        };
        if let Some(reason) = self.feature_reason(feature) {
            anyhow::bail!("{action} is unavailable on this harness: {reason}");
        }
        let prepared = service
            .coordinator_mut()
            .prepare_session_mutation(session, mutation)?;
        let intent = prepared.navigation_intent().cloned();
        effects.spawn(async move {
            Completion::Mutation {
                result: prepared.dispatch().await,
                intent,
            }
        });
        Ok(())
    }

    /// Records a model choice for the next message instead of switching the
    /// session now. Choosing the session's current model drops the change.
    fn defer_model(
        &mut self,
        snapshot: &runtime::ServerSnapshot,
        session: SessionKey,
        model: ModelRef,
    ) {
        let current = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == session)
            .and_then(|summary| summary.model.as_ref());
        if current == Some(&model) {
            self.composer.pending_models.remove(&session);
            self.composer.pending_model_saves.insert(session);
            self.notice_info("Model unchanged");
        } else {
            self.composer.pending_model_saves.insert(session.clone());
            self.composer.pending_models.insert(session, model);
            self.notice_info("Applies to your next message");
        }
    }

    /// Flushes pending-model changes to local storage, one write per
    /// dirty session. A deferred choice must survive a quit or crash
    /// before the next message, not live only in this map.
    pub(super) fn flush_pending_models(&mut self, effects: &mut JoinSet<Completion>) {
        let Some(storage) = self.persistence.storage.clone() else {
            return;
        };
        let dirty: Vec<SessionKey> = std::mem::take(&mut self.composer.pending_model_saves)
            .into_iter()
            .collect();
        // One write per session at a time: a flush while a write is in
        // flight stays dirty, so the newer choice is written only after
        // the older one lands and cannot be overwritten by it.
        let mut ready: Vec<SessionKey> = Vec::new();
        for session in dirty {
            if self.composer.pending_model_save_inflight.contains(&session) {
                self.composer.pending_model_saves.insert(session);
            } else {
                ready.push(session);
            }
        }
        for session in ready {
            self.composer
                .pending_model_save_inflight
                .insert(session.clone());
            let model = self.composer.pending_models.get(&session).cloned();
            let key = pending_model_key(&session);
            let storage = storage.clone();
            effects.spawn(async move {
                let result = match model {
                    Some(model) => match encode_pending_model(&model) {
                        Some(value) => storage.write_preference(key, value).await,
                        None => storage.update_preference(key, |_| None).await.map(|_| ()),
                    },
                    None => storage.update_preference(key, |_| None).await.map(|_| ()),
                };
                Completion::PendingModelSaved {
                    session,
                    result: result.map_err(|error| error.to_string()),
                }
            });
        }
    }

    /// Schedules the one persisted pending-model load for a session
    /// being opened, so a choice deferred before a restart is pending
    /// again when the session returns.
    pub(super) fn schedule_pending_model_load(
        &mut self,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
    ) {
        let Some(storage) = self.persistence.storage.clone() else {
            return;
        };
        if !self.composer.pending_model_loads.insert(session.clone()) {
            return;
        }
        let key = pending_model_key(session);
        let session = session.clone();
        effects.spawn(async move {
            let result = match storage.read_preference(key).await {
                Ok(Some(value)) => decode_pending_model(&value)
                    .map(Some)
                    .ok_or_else(|| "stored pending model is corrupt".to_owned()),
                Ok(None) => Ok(None),
                Err(error) => Err(error.to_string()),
            };
            Completion::PendingModelLoaded { session, result }
        });
    }

    /// The location and server a blank new session will be created at.
    pub(super) fn new_target(&self) -> Option<(LocationKey, ServerId)> {
        self.overview_project.clone().or_else(|| self.home.clone())
    }

    /// Reads the blank session's starting agent and model once its server
    /// has listed sessions: the newest top-level session at the same
    /// location, else on the server. With none, both stay unset and the
    /// server applies its configured default.
    /// Whether a new session's agent and model are being chosen: in the
    /// blank new session, or anywhere on the overview.
    pub(super) fn choosing_new(&self) -> bool {
        self.fresh
            || matches!(self.route, Route::Overview)
            || matches!(&self.route, Route::Catalog(picker) if matches!(picker.scope(), PickerScope::New(_)))
    }

    pub(super) fn sync_new_location(&mut self, service: &ClientService) {
        if !self.choosing_new() {
            return;
        }
        let target = self.new_target();
        if self.new_choice_target != target {
            if let Some(previous) = self.new_choice_target.take() {
                self.new_choices
                    .insert(previous.clone(), std::mem::take(&mut self.new_choice));
                self.new_editors.insert(
                    previous,
                    NewEditor {
                        editor: std::mem::take(&mut self.overview_editor),
                        revision: std::mem::take(&mut self.overview_revision),
                        literal: std::mem::take(&mut self.overview_literal),
                    },
                );
            }
            if let Some(target) = &target {
                self.new_choice = self.new_choices.remove(target).unwrap_or_default();
                if let Some(draft) = self.new_editors.remove(target) {
                    self.overview_editor = draft.editor;
                    self.overview_revision = draft.revision;
                    self.overview_literal = draft.literal;
                }
            }
            self.new_choice.seeded = false;
            self.new_choice_target = target.clone();
        }
        let Some((location, server)) = target else {
            return;
        };
        let next = service.snapshot(server);
        let epoch = next.as_ref().map(|snapshot| snapshot.epoch);
        if self.new_choice.epoch != epoch {
            self.new_choice.epoch = epoch;
            self.new_choice.seeded = false;
            if matches!(
                self.new_choice.model_source,
                NewModelSource::Inherited | NewModelSource::ServerDefault | NewModelSource::Pin
            ) {
                self.new_choice.model = None;
                self.new_choice.model_source = NewModelSource::ServerDefault;
            }
            if !self.new_choice.explicit_agent {
                self.new_choice.agent = None;
            }
        }
        self.new_snapshot = next;
        self.seed_new_choice(&location);
    }

    fn seed_new_choice(&mut self, location: &LocationKey) {
        if self.new_choice.seeded {
            return;
        }
        let Some(snapshot) = self
            .new_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
        else {
            return;
        };
        let Some(catalog) = snapshot.catalog_for_location(location) else {
            return;
        };
        let (Some(models), Some(agents)) = (catalog.models.loaded(), catalog.agents.loaded())
        else {
            return;
        };
        let last = snapshot
            .sessions
            .iter()
            .filter(|item| {
                item.parent.is_none() && !item.archived && item.location == location.as_str()
            })
            .max_by_key(|item| item.updated_ms);
        if !self.new_choice.explicit_agent {
            self.new_choice.agent = last
                .and_then(|item| item.agent.as_ref())
                .filter(|id| {
                    agents
                        .iter()
                        .any(|agent| &agent.id == *id && !agent.hidden && agent.mode.selectable())
                })
                .cloned();
        }
        if self.new_choice.model_source == NewModelSource::ServerDefault {
            if let Some(model) = last
                .and_then(|item| item.model.as_ref())
                .filter(|model| harness_api::check_model(model, Some(models)).is_ok())
            {
                self.new_choice.model = Some(model.clone());
                self.new_choice.model_source = NewModelSource::Inherited;
            }
        }
        self.new_choice.seeded = true;
    }

    pub(super) fn drive_new_location(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) {
        // Failed catalog slots in the snapshot this drive inherited.
        // The sync below replaces that snapshot, so capture the scopes
        // worth retrying on re-entry before it runs.
        let failed_reads: Vec<NewLocationRead> = self
            .new_location_reads
            .iter()
            .filter(|read| {
                self.new_snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.server == read.server
                        && Self::catalog_slot_failed(snapshot, &read.location)
                })
            })
            .cloned()
            .collect();
        self.sync_new_location(service);
        let choosing = self.choosing_new();
        let target_now = self.new_target();
        // Re-entering the flow (or switching its target) is the retry
        // point for a failed catalog slot: the runtime skips only Loaded
        // slots, so a fresh read is allowed there. Staying in the flow
        // keeps the one-read-per-scope dedupe instead of retrying every
        // tick while the server keeps failing.
        let entered = (choosing && !self.was_choosing_new)
            || (choosing && target_now != self.last_new_target);
        self.was_choosing_new = choosing;
        self.last_new_target = target_now.clone();
        if !choosing {
            return;
        }
        let (Some((location, server)), Some(snapshot)) = (target_now, &self.new_snapshot) else {
            return;
        };
        if snapshot.status != runtime::ConnectionStatus::Ready || snapshot.server != server {
            return;
        }
        let scope = NewLocationRead {
            server,
            location: location.clone(),
            epoch: snapshot.epoch,
        };
        if entered {
            for read in &failed_reads {
                self.new_location_reads.remove(read);
            }
            // A failed defaults read (error or timeout) retries here
            // too, not only when its catalog slot reports Failed.
            self.new_location_failed_reads.retain(|read| {
                read.server != scope.server
                    || read.location != scope.location
                    || read.epoch != scope.epoch
            });
        }
        if !self.new_location_reads.insert(scope.clone()) {
            return;
        }
        self.new_location_reads
            .retain(|read| read.server != scope.server || read.epoch == scope.epoch);
        let request = service.request_location_catalogs(scope.server, scope.location.clone());
        let default =
            service.request_default_model(scope.server, scope.location.as_str().to_owned());
        let storage = self.persistence.storage.clone();
        let pin_server = scope.server;
        let pin_location = scope.location.as_str().to_owned();
        effects.spawn(async move {
            let result = async {
                bounded_read(
                    request?,
                    NEW_LOCATION_READ_TIMEOUT,
                    "the location catalog read",
                )
                .await?;
                let server_default = bounded_read(
                    default?,
                    NEW_LOCATION_READ_TIMEOUT,
                    "the server default model read",
                )
                .await?;
                let (project_pin, application_pin) = match storage {
                    Some(storage) => {
                        let project = storage
                            .read_preference(model_defaults::key(
                                DefaultScope::Project,
                                pin_server,
                                &pin_location,
                            ))
                            .await
                            .context("read the project model default")?;
                        let application = storage
                            .read_preference(model_defaults::key(
                                DefaultScope::User,
                                pin_server,
                                &pin_location,
                            ))
                            .await
                            .context("read the application model default")?;
                        (
                            model_defaults::decode_for_new_session(project.as_deref(), "project")
                                .map_err(anyhow::Error::msg)?,
                            model_defaults::decode_for_new_session(application.as_deref(), "user")
                                .map_err(anyhow::Error::msg)?,
                        )
                    }
                    None => (None, None),
                };
                Ok(NewLocationDefaults {
                    server_default,
                    project_pin,
                    application_pin,
                })
            }
            .await;
            Completion::NewLocationRead { scope, result }
        });
    }

    fn catalog_slot_failed(snapshot: &runtime::ServerSnapshot, location: &LocationKey) -> bool {
        snapshot
            .catalog_for_location(location)
            .is_some_and(|catalog| {
                matches!(catalog.models.status, runtime::CatalogStatus::Failed { .. })
                    || matches!(catalog.agents.status, runtime::CatalogStatus::Failed { .. })
                    || matches!(
                        catalog.commands.status,
                        runtime::CatalogStatus::Failed { .. }
                    )
                    || matches!(
                        catalog.mcp_servers.status,
                        runtime::CatalogStatus::Failed { .. }
                    )
            })
    }

    pub(super) fn new_model_for_create(&self, location: &LocationKey) -> Result<Option<ModelRef>> {
        if self.new_choice.model_source == NewModelSource::ServerDefault {
            return Ok(None);
        }
        let Some(model) = &self.new_choice.model else {
            return Ok(None);
        };
        let models = self
            .new_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
            .and_then(|snapshot| snapshot.catalog_for_location(location))
            .and_then(|catalog| catalog.models.loaded());
        match harness_api::check_model(model, models) {
            Ok(()) => Ok(Some(model.clone())),
            Err(reason)
                if matches!(
                    self.new_choice.model_source,
                    NewModelSource::Cli | NewModelSource::Picker
                ) =>
            {
                anyhow::bail!(
                    "The selected model or variant is unavailable in this directory: {reason}"
                )
            }
            Err(_) => Ok(None),
        }
    }

    fn new_picker(&self, kind: CatalogKind) -> Result<CatalogPicker> {
        let (location, server) = self
            .new_target()
            .context("no directory for a new session")?;
        let snapshot = self
            .new_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.server == server)
            .context("waiting for the server snapshot")?;
        let (feature, catalog_feature, label) = match kind {
            CatalogKind::Model => (
                harness_api::Feature::ModelSelection,
                harness_api::Feature::Models,
                "model",
            ),
            CatalogKind::Agent => (
                harness_api::Feature::AgentSelection,
                harness_api::Feature::Agents,
                "agent",
            ),
        };
        if let Some(reason) = snapshot.capabilities.state(feature).reason() {
            anyhow::bail!("the selected harness does not offer {label} selection: {reason}");
        }
        if let Some(reason) = snapshot.capabilities.state(catalog_feature).reason() {
            anyhow::bail!("the selected harness does not offer the {label} catalog: {reason}");
        }
        Ok(CatalogPicker::for_new_session(
            snapshot,
            &location,
            kind,
            self.new_choice.model.as_ref(),
            self.new_choice.agent.as_deref(),
        )?)
    }

    pub(super) fn open_new_catalog(&mut self, kind: CatalogKind) -> Result<()> {
        let picker = self.new_picker(kind)?;
        self.overlay_base = Some(if self.fresh {
            super::OverlayBase::Blank
        } else {
            super::OverlayBase::Overview
        });
        self.route = Route::Catalog(Box::new(picker));
        Ok(())
    }

    pub(super) fn cycle_new_agent(&mut self, delta: isize) -> Result<()> {
        let mut picker = self.new_picker(CatalogKind::Agent)?;
        picker.step(delta);
        self.choose_new(&picker)
    }

    pub(super) fn cycle_new_effort(&mut self, delta: isize) -> Result<()> {
        let mut picker = self.new_picker(CatalogKind::Model)?;
        picker.step_variant(delta);
        self.choose_new(&picker)
    }

    /// Keeps a picker's choice for the blank session; nothing is sent.
    fn choose_new(&mut self, picker: &CatalogPicker) -> Result<()> {
        let snapshot = self
            .new_snapshot
            .as_ref()
            .context("waiting for the server snapshot")?;
        match picker
            .selected_if_current(snapshot, None)
            .context("that choice is unavailable")?
        {
            CatalogChoice::Model(model) => {
                self.new_choice.model = Some(model);
                self.new_choice.model_source = NewModelSource::Picker;
            }
            CatalogChoice::Agent { id, .. } => {
                self.new_choice.agent = Some(id);
                self.new_choice.explicit_agent = true;
            }
        }
        Ok(())
    }

    async fn apply_pending_model(
        &mut self,
        service: &mut ClientService,
        session: &SessionKey,
    ) -> Result<()> {
        let Some(model) = self.composer.pending_models.get(session).cloned() else {
            return Ok(());
        };
        let prepared = service
            .coordinator_mut()
            .prepare_switch_model(session, model.clone())?;
        match prepared.dispatch().await.result {
            Ok(Ok(())) => {
                self.composer.pending_models.remove(session);
                self.composer.pending_model_saves.insert(session.clone());
                self.remember_model(session.server(), model).await;
                Ok(())
            }
            Ok(Err(reason)) => anyhow::bail!("Model change failed · {reason}"),
            Err(error) => anyhow::bail!("Model change failed · {error}"),
        }
    }

    /// Records a server-confirmed model in the shared per-server recent list.
    ///
    /// This is best-effort: a preference write failure never turns a confirmed
    /// model switch into a user-visible failure.
    pub(super) async fn remember_model(&self, server: ServerId, model: ModelRef) {
        let Some(storage) = self.persistence.storage.clone() else {
            return;
        };
        let mut recents = client_core::model_choice::RecentModels::default();
        recents.remember(server, model, unix_millis());
        let _ = storage
            .update_preference(
                client_core::model_choice::RECENT_MODELS_KEY.to_owned(),
                move |stored| recents.merge_into_stored(stored.as_deref()),
            )
            .await;
    }

    /// Handles a click on a visible footer segment. The hit map is rebuilt
    /// every frame after width degradation, so a truncated-away action has no
    /// rectangle and cannot be activated.
    pub(super) fn footer_click(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        action: crate::footer::FooterAction,
    ) -> Result<()> {
        if matches!(self.route, Route::Overview) {
            return match action {
                crate::footer::FooterAction::AgentPicker => {
                    self.open_new_catalog(CatalogKind::Agent)
                }
                crate::footer::FooterAction::ModelPicker => {
                    self.open_new_catalog(CatalogKind::Model)
                }
                _ => Ok(()),
            };
        }
        match action {
            crate::footer::FooterAction::AgentPicker => {
                self.open_catalog(CatalogKind::Agent)?;
            }
            crate::footer::FooterAction::ModelPicker => {
                self.open_catalog(CatalogKind::Model)?;
            }
            crate::footer::FooterAction::QueueInspect => self.open_queue(),
            crate::footer::FooterAction::Status => self.open_status(service, effects)?,
            crate::footer::FooterAction::Usage => self.open_usage(service, effects)?,
            crate::footer::FooterAction::Jobs => self.open_jobs(),
        }
        Ok(())
    }

    /// Why a feature cannot be used on the visible snapshot, when it
    /// cannot.
    pub(super) fn feature_reason(&self, feature: harness_api::Feature) -> Option<&'static str> {
        self.conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.capabilities.state(feature).reason())
    }

    /// The prompt policy reported by the harness the visible
    /// snapshot belongs to.
    ///
    /// Help reads this only: it describes the harness on screen. It
    /// is not the policy prompt dispatch or rewind preparation uses.
    /// Those resolve the target session's own server through
    /// target_prompt_policy where the service is in scope, so the
    /// dialect and rewind model applied on the wire are the ones
    /// that session's harness reported, whatever is visible. An
    /// unattached target or a harness that reports nothing falls
    /// back to the fail-closed default (plain text, no rewind).
    pub(super) fn visible_prompt_policy(&self) -> harness_api::PromptPolicy {
        self.conversation
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.prompt_policy())
            .unwrap_or_default()
    }

    /// How the visible harness rewinds, as it reported. The default
    /// when no snapshot is visible.
    pub(super) fn visible_rewind_model(&self) -> harness_api::RewindModel {
        self.visible_prompt_policy().rewind_model
    }

    /// Whether the open session's model positively has no variants in
    /// the loaded catalog. Unknown (no snapshot, model or catalog yet)
    /// counts as true here: help only hides the effort keys on positive
    /// evidence, and the picker paths recheck against their own rows.
    pub(super) fn current_model_has_variants(&self) -> bool {
        let Some(snapshot) = self.conversation.snapshot.as_ref() else {
            return true;
        };
        let Some(session) = self.conversation.session.as_ref() else {
            return true;
        };
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| &summary.key == session)
        else {
            return true;
        };
        let Some(model) = summary.model.as_ref() else {
            return true;
        };
        let Some(catalog) = snapshot.catalog_for(session) else {
            return true;
        };
        let Some(models) = catalog.models.loaded() else {
            return true;
        };
        models
            .iter()
            .find(|candidate| {
                candidate.model_id() == model.id && candidate.provider_id == model.provider_id
            })
            .is_none_or(|candidate| !candidate.variants.is_empty())
    }

    /// The commands and key prefixes help must mark unavailable for
    /// the visible harness. Every gated surface names its feature here
    /// so help never advertises a key or command that would only
    /// refuse at dispatch: no inbox (and no local queue), no rewind or
    /// history revert, no jobs, no compaction, fork, session editing,
    /// diff, agent or model selection, background tools, interactions,
    /// shell, and no variants on the current model.
    pub(super) fn help_unavailable(&self) -> (Vec<&'static str>, Vec<&'static str>) {
        let mut commands: Vec<&'static str> = Vec::new();
        let mut keys: Vec<&'static str> = Vec::new();
        if self.feature_reason(harness_api::Feature::Inbox).is_some()
            && self
                .conversation
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.queue.is_none())
        {
            commands.push("queue");
        }
        if self.feature_reason(harness_api::Feature::Rewind).is_some()
            || !client_core::RewindRoute::from_model(self.visible_rewind_model())
                .uses_backend_stage()
        {
            commands.push("rewind");
        }
        if self
            .feature_reason(harness_api::Feature::HistoryRevert)
            .is_some()
            || self.visible_rewind_model() != harness_api::RewindModel::HistoryRevert
        {
            commands.push("revert");
        }
        if self
            .feature_reason(harness_api::Feature::Compaction)
            .is_some()
        {
            commands.push("compact");
        }
        if self.feature_reason(harness_api::Feature::Fork).is_some() {
            commands.push("fork");
        }
        if self
            .feature_reason(harness_api::Feature::SessionEditing)
            .is_some()
        {
            commands.push("rename");
        }
        if self.feature_reason(harness_api::Feature::Diff).is_some() {
            commands.push("diff");
            keys.push("F9");
        }
        if self
            .feature_reason(harness_api::Feature::AgentSelection)
            .is_some()
        {
            commands.push("agent");
            keys.push("F11");
            keys.push("Shift+Tab");
        }
        let model_selection = self
            .feature_reason(harness_api::Feature::ModelSelection)
            .is_some();
        if model_selection {
            commands.push("model");
            commands.push("effort");
            keys.push("Alt+P");
        }
        if self.feature_reason(harness_api::Feature::Jobs).is_some() {
            keys.push("F12");
        }
        if model_selection || !self.current_model_has_variants() {
            keys.push("Alt+E");
        }
        if self
            .feature_reason(harness_api::Feature::BackgroundTools)
            .is_some()
        {
            keys.push("Shift+F12");
        }
        if self
            .feature_reason(harness_api::Feature::Interactions)
            .is_some()
        {
            keys.push("F4");
        }
        if self.feature_reason(harness_api::Feature::Shell).is_some() {
            keys.push("!<command>");
        }
        let commands_offered = self
            .conversation
            .snapshot
            .as_ref()
            .zip(self.conversation.session.as_ref())
            .and_then(|(snapshot, session)| snapshot.catalog_for(session))
            .and_then(|catalog| catalog.commands.loaded());
        if !crate::help::permissions_cycle_offered(commands_offered) {
            keys.push("Ctrl+Shift+Tab");
        }
        (commands, keys)
    }

    /// Whether the jobs panel may be shown for the visible harness.
    pub(super) fn jobs_supported(&self) -> bool {
        self.conversation.snapshot.is_some()
            && self.feature_reason(harness_api::Feature::Jobs).is_none()
    }

    /// Opens the jobs panel, or explains in one line why it is hidden.
    /// A harness that advertises no jobs gets no panel and no fake
    /// empty list behind F12 or the footer.
    pub(super) fn open_jobs(&mut self) {
        if self.conversation.snapshot.is_none() {
            return;
        }
        if let Some(reason) = self.feature_reason(harness_api::Feature::Jobs) {
            self.notice_error(format!("Jobs are not available on this harness · {reason}"));
            return;
        }
        self.refresh_jobs();
        self.base_for_overlay();
        self.route = Route::Jobs;
    }

    /// Opens the request inbox (F4, `/requests`), or explains in one
    /// line why it is hidden on a harness without interactions. A
    /// foreground permission or question dialog is unaffected: this
    /// gates only the picker the reader opens.
    pub(super) fn open_requests(&mut self) {
        if let Some(reason) = self.feature_reason(harness_api::Feature::Interactions) {
            self.notice_error(format!(
                "Requests are not available on this harness · {reason}"
            ));
            return;
        }
        if self
            .permissions
            .requests
            .pending_for_tree(self.conversation.session.as_ref())
            .is_empty()
        {
            self.notice_info("No request is waiting for input.");
        } else {
            self.base_for_overlay();
            self.route = Route::Requests;
        }
    }

    pub(super) fn open_catalog(&mut self, kind: CatalogKind) -> Result<()> {
        let session = self
            .conversation
            .session
            .as_ref()
            .context("select a session first")?;
        let snapshot = self
            .conversation
            .snapshot
            .as_ref()
            .context("waiting for the server snapshot")?;
        let (feature, catalog_feature, label) = match kind {
            CatalogKind::Model => (
                harness_api::Feature::ModelSelection,
                harness_api::Feature::Models,
                "model",
            ),
            CatalogKind::Agent => (
                harness_api::Feature::AgentSelection,
                harness_api::Feature::Agents,
                "agent",
            ),
        };
        if let Some(reason) = snapshot.capabilities.state(feature).reason() {
            anyhow::bail!("the selected harness does not offer {label} selection: {reason}");
        }
        if let Some(reason) = snapshot.capabilities.state(catalog_feature).reason() {
            anyhow::bail!("the selected harness does not offer the {label} catalog: {reason}");
        }
        let mut picker = CatalogPicker::from_snapshot(snapshot, session, kind)?;
        if let Some(pending) = self.effective_pending_model(session) {
            picker.select_model(&pending);
        }
        if kind == CatalogKind::Agent {
            if let Some(pending) = self.effective_pending_agent(session) {
                picker.select_agent(&pending);
            }
        }
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.route = Route::Catalog(Box::new(picker));
        Ok(())
    }

    /// Opens Help on the bottom overlay slot over the current route.
    /// Sets `overlay_base` from the current route if unset (C1-06).
    pub(super) fn base_for_overlay(&mut self) {
        if self.overlay_base.is_none() {
            self.overlay_base = Some(match self.route {
                Route::Conversation => super::OverlayBase::Conversation,
                Route::Overview => {
                    if self.fresh {
                        super::OverlayBase::Blank
                    } else {
                        super::OverlayBase::Overview
                    }
                }
                _ => super::OverlayBase::Conversation,
            });
        }
    }

    pub(super) fn open_help(&mut self) {
        self.base_for_overlay();
        self.help_scroll = 0;
        self.route = Route::Help;
    }

    /// Restores the route a bounded popup was opened over.
    pub(super) fn close_overlay(&mut self) {
        let base = self.overlay_base.take();
        if let Some(base) = base {
            self.route = base.route();
        } else if matches!(
            self.route,
            Route::Help
                | Route::Usage
                | Route::Status
                | Route::Catalog(_)
                | Route::History(_)
                | Route::Plan(_)
                | Route::Rewind(_)
                | Route::Review(_)
                | Route::Queue
                | Route::Requests
                | Route::Question(_)
                | Route::Permission(_)
                | Route::Jobs
                | Route::Search(_)
                | Route::Export(_)
        ) {
            // Directly-set overlay route (tests, foreground request):
            // closing returns to the conversation.
            self.route = Route::Conversation;
        }
    }

    /// The authoritative usage projection for the open session, only while the
    /// subscribed detail still describes the same target as the live snapshot.
    #[must_use]
    pub(super) fn usage_now(&self) -> Option<projection::usage::UsageSnapshot> {
        let session = self.conversation.session.as_ref()?;
        let snapshot = self.conversation.snapshot.as_ref()?;
        let (key, receiver) = self.conversation.detail.as_ref()?;
        if key != session {
            return None;
        }
        let detail = receiver.borrow().clone();
        if detail.key != *session {
            return None;
        }
        let active = snapshot
            .active
            .as_ref()
            .filter(|active| &active.key == session)?;
        if detail.target.as_ref() != Some(&active.target) {
            return None;
        }
        client_core::usage_snapshot(snapshot, &detail)
    }

    /// The open session's last authoritative permission policy, when
    /// the read for this exact session succeeded. The footer shows
    /// only this reported value, never a guessed mode.
    pub(super) fn permission_policy_now(&self) -> Option<harness_api::PermissionPolicy> {
        let session = self.conversation.session.as_ref()?;
        self.permissions
            .policy
            .as_ref()
            .filter(|view| &view.session == session)
            .and_then(|view| match &view.result {
                Ok(policy) => Some(*policy),
                Err(_) => None,
            })
    }

    /// The account usage windows, only while they describe the open session.
    #[must_use]
    pub(super) fn usage_limits_now(&self) -> Option<&Result<Vec<harness_api::UsageLimit>, String>> {
        let session = self.conversation.session.as_ref()?;
        self.conversation
            .usage_limits
            .as_ref()
            .filter(|view| &view.session == session)
            .map(|view| &view.result)
    }

    /// Opens the status overlay and reads the harness's own permission policy
    /// for the conversation's location. Reading never changes the policy.
    pub(super) fn open_status(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.status_scroll = 0;
        self.route = Route::Status;
        let Some(snapshot) = service.snapshot(session.server()) else {
            return Ok(());
        };
        if snapshot.status != runtime::ConnectionStatus::Ready {
            return Ok(());
        }
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == session)
        else {
            return Ok(());
        };
        let location = summary.location.clone();
        let Some(handle) = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
        else {
            return Ok(());
        };
        effects.spawn(async move {
            let result = match handle.permission_policy(location.clone()).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::PermissionPolicy {
                session,
                location,
                result,
            }
        });
        Ok(())
    }

    /// Opens the native review picker when the visible harness supports one.
    ///
    /// Returns `false` when this harness has no native review but advertises a
    /// `review` command, so the ordinary command path can run it instead.
    fn open_review(&mut self) -> Result<bool> {
        let session = self
            .conversation
            .session
            .as_ref()
            .context("select a session first")?;
        let snapshot = self
            .conversation
            .snapshot
            .as_ref()
            .context("waiting for the server snapshot")?;
        let capability = snapshot
            .capabilities
            .state(harness_api::Feature::NativeReview);
        if let Some(reason) = capability.reason() {
            let advertised = snapshot
                .catalog_for(session)
                .and_then(|catalog| catalog.commands.loaded())
                .is_some_and(|commands| commands.iter().any(|command| command.name == "review"));
            if advertised {
                return Ok(false);
            }
            anyhow::bail!("native review is unavailable: {reason}");
        }
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.route = Route::Review(Box::default());
        Ok(true)
    }

    /// Keys owned by the native review target picker.
    pub(super) fn review_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        key: KeyEvent,
    ) -> Result<()> {
        let action = {
            let Route::Review(picker) = &mut self.route else {
                return Ok(());
            };
            picker.handle_key(key)
        };
        match action {
            crate::review::ReviewAction::Cancel => self.close_overlay(),
            crate::review::ReviewAction::Unhandled | crate::review::ReviewAction::Moved => {}
            crate::review::ReviewAction::Accept => {
                if key.kind != KeyEventKind::Press {
                    return Ok(());
                }
                let target = {
                    let Route::Review(picker) = &self.route else {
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
                self.close_overlay();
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
    pub(super) fn open_usage(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("open a session to read usage")?;
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.route = Route::Usage;
        self.conversation.usage_limits = None;
        if let Some(reason) = self.feature_reason(harness_api::Feature::UsageLimits) {
            self.conversation.usage_limits = Some(super::UsageLimitView {
                session,
                result: Err(reason.to_owned()),
            });
            return Ok(());
        }
        let Some(handle) = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
        else {
            self.conversation.usage_limits = Some(super::UsageLimitView {
                session,
                result: Err("the harness is not attached".to_owned()),
            });
            return Ok(());
        };
        effects.spawn(async move {
            let result = match handle.usage_limits().await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::UsageLimits { session, result }
        });
        Ok(())
    }

    /// Opens the bounded prompt-history picker from the loaded canonical
    /// user messages (the same prompts the portable history navigates).
    pub(super) fn open_history(&mut self) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("open a session first")?;
        let active = self
            .conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .filter(|active| active.key == session)
            .context("the conversation is not loaded yet")?;
        let entries: Vec<String> = active
            .items
            .iter()
            .filter(|item| {
                item.kind == projection::ItemKind::UserText && !item.body.trim().is_empty()
            })
            .map(|item| item.body.clone())
            .collect();
        let title = active.key.session().as_str().to_owned();
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.route = Route::History(Box::new(HistoryView::new(entries, title)));
        Ok(())
    }

    /// Handles one key while the history picker owns the foreground.
    pub(super) async fn history_key(
        &mut self,
        service: &mut ClientService,
        key: KeyEvent,
    ) -> Result<()> {
        let action = {
            let Route::History(view) = &mut self.route else {
                return Ok(());
            };
            view.handle_key(key)
        };
        match action {
            HistoryAction::Cancel => self.close_overlay(),
            HistoryAction::Accept if key.kind == KeyEventKind::Press => {
                let selected = {
                    let Route::History(view) = &self.route else {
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
                self.close_overlay();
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
    pub(super) fn open_rewind(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        mode: RewindMode,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("open a session first")?;
        let snapshot = self
            .conversation
            .snapshot
            .as_ref()
            .context("waiting for the server snapshot")?;
        match mode {
            RewindMode::Staged => {
                if let Some(reason) = snapshot
                    .capabilities
                    .state(harness_api::Feature::Rewind)
                    .reason()
                {
                    anyhow::bail!("rewind is unavailable on this harness: {reason}");
                }
                if !client_core::RewindRoute::from_model(target_rewind_model(service, &session))
                    .uses_backend_stage()
                {
                    anyhow::bail!(
                        "rewind is unavailable on this harness: it reports no staged rewind model"
                    );
                }
            }
            RewindMode::RemoveTurns => {
                let history = snapshot
                    .capabilities
                    .state(harness_api::Feature::HistoryRevert);
                if let Some(reason) = remove_turns_refusal(history) {
                    anyhow::bail!("{reason}");
                }
                if target_rewind_model(service, &session) != harness_api::RewindModel::HistoryRevert
                {
                    anyhow::bail!("/revert is not available on this server.");
                }
            }
        }
        let items = self
            .conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .filter(|active| active.key == session)
            .map(|active| active.items.to_vec())
            .context("the conversation is not loaded yet")?;
        let mut view = RewindView::from_items(&session, &items, mode)
            .context("No earlier prompt is loaded.")?;
        // A staged-files harness cannot honor conversation-only, so its
        // picker must not offer the scope toggle it would refuse at Stage.
        view.set_conversation_only_offered(
            target_rewind_model(service, &session) == harness_api::RewindModel::ForkCheckpoint,
        );
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.route = Route::Rewind(Box::new(view));
        self.start_rewind_preview(service, effects)?;
        Ok(())
    }

    /// Reads the read-only diff after the selected turn; never stages.
    fn start_rewind_preview(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        // Dispatch against the picker's session, as Stage does: the open
        // conversation is not proof the picker still reviews it.
        let session = {
            let Route::Rewind(view) = &self.route else {
                return Ok(());
            };
            view.review().session().clone()
        };
        let Route::Rewind(view) = &mut self.route else {
            return Ok(());
        };
        if view.mode() != RewindMode::Staged {
            return Ok(());
        }
        let Some(ticket) = view.review_mut().begin_preview() else {
            return Ok(());
        };
        let coordinator = service.coordinator();
        let target = coordinator.action_target(&session)?;
        let handle = coordinator
            .servers()
            .handle(session.server())
            .context("the session’s server is detached")?
            .clone();
        let from = ticket.range().from.clone();
        let to = ticket.range().to.clone();
        let settling_session = session.clone();
        let settling_ticket = ticket.clone();
        let task = effects.spawn(async move {
            let result = match handle.session_diff(target, from, to, Some(3)).await {
                Ok(DiffOutcome::Loaded { files }) => Ok(files),
                Ok(DiffOutcome::Unavailable { reason }) => Err(reason),
                Err(error) => Err(error.to_string()),
            };
            Completion::RewindPreview { ticket, result }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: Some(settling_session),
                kind: SettlingKind::RewindPreview {
                    ticket: settling_ticket,
                },
            },
        );
        Ok(())
    }

    /// Handles one key while the rewind/revert picker owns the foreground.
    pub(super) async fn rewind_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        key: KeyEvent,
    ) -> Result<()> {
        let action = {
            let Route::Rewind(view) = &mut self.route else {
                return Ok(());
            };
            view.handle_key(key)
        };
        match action {
            RewindAction::Moved => self.start_rewind_preview(service, effects)?,
            RewindAction::Stage => {
                let boundary = {
                    let Route::Rewind(view) = &self.route else {
                        return Ok(());
                    };
                    view.stageable_boundary()
                };
                let Some(boundary) = boundary else {
                    if let Route::Rewind(view) = &mut self.route {
                        view.set_status(
                            "The file preview must be shown before staging.".to_owned(),
                            None,
                        );
                    }
                    return Ok(());
                };
                let target_session = {
                    let Route::Rewind(view) = &self.route else {
                        return Ok(());
                    };
                    view.review().session().clone()
                };
                let rewind_model = target_rewind_model(service, &target_session);
                {
                    let Route::Rewind(view) = &mut self.route else {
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
                    if let Route::Rewind(view) = &mut self.route {
                        view.set_status(
                            "rewind is unavailable on this harness: it reports no staged rewind model"
                                .to_owned(),
                            None,
                        );
                    }
                    return Ok(());
                }
                let prepared = {
                    let Route::Rewind(view) = &mut self.route else {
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
                    let Route::Rewind(view) = &self.route else {
                        return Ok(());
                    };
                    let session = view.review().session().clone();
                    if let Route::Rewind(view) = &mut self.route {
                        view.set_status("Staging the selected revert…".to_owned(), None);
                        view.begin_stage();
                    }
                    let settling_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Revert {
                            session,
                            step: super::RevertStep::Stage(boundary),
                            result: prepared.dispatch().await,
                        }
                    });
                    self.settling.insert(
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
                    let Route::Rewind(view) = &self.route else {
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
                    if let Route::Rewind(view) = &mut self.route {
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
                    let Route::Rewind(view) = &self.route else {
                        return Ok(());
                    };
                    view.review().session().clone()
                };
                let prepared = service
                    .coordinator_mut()
                    .prepare_revert_clear_reported(&session)?;
                if let Route::Rewind(view) = &mut self.route {
                    view.begin_clear();
                }
                let settling_session = session.clone();
                let task = effects.spawn(async move {
                    Completion::Revert {
                        session,
                        step: super::RevertStep::Clear,
                        result: prepared.dispatch().await,
                    }
                });
                self.settling.insert(
                    task.id(),
                    Settling {
                        session: Some(settling_session),
                        kind: SettlingKind::RewindClear,
                    },
                );
            }
            RewindAction::Remove => {
                let session = {
                    let Route::Rewind(view) = &self.route else {
                        return Ok(());
                    };
                    view.review().session().clone()
                };
                let before = {
                    let Route::Rewind(view) = &self.route else {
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
                    if let Route::Rewind(view) = &mut self.route {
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
                if let Route::Rewind(view) = &mut self.route {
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
                self.settling.insert(
                    task.id(),
                    Settling {
                        session: Some(settling_session),
                        kind: SettlingKind::RewindRemove,
                    },
                );
            }
            RewindAction::Cancel => {
                let staged = {
                    let Route::Rewind(view) = &self.route else {
                        return Ok(());
                    };
                    view.staged().cloned()
                };
                if staged.is_some() {
                    // A clear must not race an in-flight commit; keep
                    // the picker (and its stage) open instead.
                    let committing =
                        matches!(&self.route, Route::Rewind(view) if view.committing());
                    if committing {
                        if let Route::Rewind(view) = &mut self.route {
                            let staged = staged.clone();
                            view.set_status("Committing the staged revert…".to_owned(), staged);
                        }
                        return Ok(());
                    }
                    let session = {
                        let Route::Rewind(view) = &self.route else {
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
                            if let Route::Rewind(view) = &mut self.route {
                                view.begin_clear();
                            }
                            let settling_session = session.clone();
                            let task = effects.spawn(async move {
                                Completion::Revert {
                                    session,
                                    step: super::RevertStep::Clear,
                                    result: prepared.dispatch().await,
                                }
                            });
                            self.settling.insert(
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
                            if let Route::Rewind(view) = &mut self.route {
                                let staged = staged.clone();
                                view.set_status(error.to_string(), staged);
                            }
                            return Ok(());
                        }
                        Err(_) => {}
                    }
                }
                self.close_overlay();
            }
            RewindAction::Unhandled => {}
        }
        Ok(())
    }

    /// Parks a just-forked session to open once the listing names it.
    /// A fork outcome settles before the refreshed catalog publishes,
    /// so one immediate open can lose that race. Parking instead of
    /// polling keeps completion handling off the event loop: refresh
    /// lands the fork on a later tick.
    fn park_forked(&mut self, session: SessionKey) {
        self.pending_fork = Some(super::PendingForkLanding { session, checks: 0 });
    }

    /// Lands a parked fork from the refresh path, once the server
    /// snapshot lists it, or gives up after the bounded wait and
    /// tries the open anyway, as the old inline poll did.
    pub(super) async fn land_pending_fork(&mut self, service: &mut ClientService) {
        let Some(mut pending) = self.pending_fork.take() else {
            return;
        };
        let server = pending.session.server();
        let known = service.snapshot(server).is_some_and(|snapshot| {
            snapshot
                .sessions
                .iter()
                .any(|summary| summary.key == pending.session)
        });
        match fork_landing_step(known, pending.checks) {
            ForkLanding::Wait => {
                pending.checks = pending.checks.saturating_add(1);
                self.pending_fork = Some(pending);
            }
            ForkLanding::Land | ForkLanding::GiveUp => {
                if let Err(error) = self.open(service, pending.session).await {
                    self.notice_error(error.to_string());
                } else {
                    self.notice_info("Forked into a new session");
                }
            }
        }
    }

    /// `/criteria [criterion; criterion]`
    /// Dispatches the commit of the staged boundary the picker shows,
    /// plain (no options: the staged mode applies) or with explicit
    /// options for a force retry. The commit is marked in flight so
    /// its keys stay disarmed until the completion settles.
    fn dispatch_rewind_commit(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        options: Option<harness_api::RewindOptions>,
    ) -> Result<()> {
        let staged = {
            let Route::Rewind(view) = &self.route else {
                return Ok(());
            };
            view.staged().cloned()
        };
        let Some(boundary) = staged else {
            return Ok(());
        };
        let session = {
            let Route::Rewind(view) = &self.route else {
                return Ok(());
            };
            view.review().session().clone()
        };
        let prepared = match options {
            Some(options) => service
                .coordinator_mut()
                .prepare_revert_commit_reported_with_options(&session, boundary.clone(), options)?,
            None => service
                .coordinator_mut()
                .prepare_revert_commit_reported(&session, boundary.clone())?,
        };
        if let Route::Rewind(view) = &mut self.route {
            view.set_status(
                "Committing the staged revert…".to_owned(),
                Some(boundary.clone()),
            );
            view.begin_commit();
        }
        let settling_session = session.clone();
        let task = effects.spawn(async move {
            Completion::Revert {
                session,
                step: super::RevertStep::Commit(boundary),
                result: prepared.dispatch().await,
            }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: Some(settling_session),
                kind: SettlingKind::RewindCommit,
            },
        );
        Ok(())
    }

    fn criteria_command(
        &mut self,
        _service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        text: Option<String>,
    ) -> Result<()> {
        match text {
            None => self.request_plan_read(effects, session, Notice::info("Plan read".to_owned())),
            Some(text) => self.request_plan_save(
                effects,
                session,
                client_core::PlanEdit::SetCriteria(client_core::parse_steps(&text)),
                "Criteria saved on this device.".to_owned(),
            ),
        }
        Ok(())
    }

    /// `/plan [show|propose|adopt|accept|reject|clear|steps]`
    async fn plan_command(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        request: client_core::PlanRequest,
    ) -> Result<()> {
        match request {
            client_core::PlanRequest::Show => {
                self.request_plan_read(effects, session, Notice::info("Plan read".to_owned()))
            }
            client_core::PlanRequest::Propose => {
                const PROPOSAL_PROMPT: &str =
                    "Propose a short numbered plan for the work in this session. \
Reply with the numbered steps only; do not start working yet.";
                anyhow::ensure!(
                    self.composer
                        .drafts
                        .get(session)
                        .is_some_and(|draft| !draft.pending),
                    "wait for the current prompt to settle first"
                );
                let text = PROPOSAL_PROMPT.to_owned();
                self.dispatch_prompt(service, effects, session, text.clone(), text, false)
                    .await?;
            }
            client_core::PlanRequest::Adopt => {
                let steps = self.steps_from_last_response()?;
                self.request_plan_save(
                    effects,
                    session,
                    client_core::PlanEdit::Propose(steps),
                    "Proposed plan held for review.".to_owned(),
                );
            }
            client_core::PlanRequest::Accept => self.request_plan_save(
                effects,
                session,
                client_core::PlanEdit::Accept,
                "Plan accepted.".to_owned(),
            ),
            client_core::PlanRequest::Reject => self.request_plan_save(
                effects,
                session,
                client_core::PlanEdit::Reject,
                "Proposal rejected; plan unchanged.".to_owned(),
            ),
            client_core::PlanRequest::Clear => self.request_plan_save(
                effects,
                session,
                client_core::PlanEdit::ClearPlan,
                "Plan cleared.".to_owned(),
            ),
            client_core::PlanRequest::Set(text) => self.request_plan_save(
                effects,
                session,
                client_core::PlanEdit::SetPlan(client_core::parse_steps(&text)),
                "Plan saved on this device.".to_owned(),
            ),
        }
        Ok(())
    }

    fn request_plan_read(
        &mut self,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        notice: Notice,
    ) {
        self.overlay_base = Some(super::OverlayBase::Conversation);
        self.route = Route::Plan(Box::new(PlanView::new(
            PlanState::Loading,
            self.session_summary()
                .map_or_else(String::new, |summary| summary.title.clone()),
        )));
        let Some(storage) = self.persistence.storage.clone() else {
            if let Route::Plan(view) = &mut self.route {
                view.set_state(PlanState::Missing);
            }
            return;
        };
        let session = session.clone();
        effects.spawn(async move {
            let state = match storage
                .read_plan(session.server(), session.session().clone())
                .await
            {
                Ok(Some(record)) => match client_core::GoalPlan::decode(&session, &record.body) {
                    Ok(plan) => PlanState::Loaded(plan),
                    Err(error) => PlanState::Unreadable(error.to_string()),
                },
                Ok(None) => PlanState::Missing,
                Err(error) => PlanState::Unreadable(error.to_string()),
            };
            Completion::Plan {
                session,
                state,
                notice,
            }
        });
    }

    fn request_plan_save(
        &mut self,
        effects: &mut JoinSet<Completion>,
        session: &SessionKey,
        edit: client_core::PlanEdit,
        done: String,
    ) {
        let Some(storage) = self.persistence.storage.clone() else {
            self.notice_info("Local storage is not available.");
            return;
        };
        let session = session.clone();
        // The project belongs to the target session, looked up by its
        // own key. Anything less certain than a non-empty project from
        // that summary leaves the stored project alone.
        let project = self
            .conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .find(|summary| summary.key == session)
            })
            .map(|summary| summary.project_id.as_str().to_owned())
            .filter(|project| !project.is_empty());
        effects.spawn(async move {
            let (state, notice) =
                match save_plan_document(&storage, &session, project.as_deref(), &edit).await {
                    Ok((plan, retried)) => (
                        PlanState::Loaded(plan),
                        if retried {
                            Notice::info(format!("{done} Saved on top of a newer change."))
                        } else {
                            Notice::info(done)
                        },
                    ),
                    Err(reason) => (
                        PlanState::Unreadable(reason.clone()),
                        Notice::error(format!("Not saved: {reason}")),
                    ),
                };
            Completion::Plan {
                session,
                state,
                notice,
            }
        });
    }

    fn steps_from_last_response(&self) -> Result<Vec<String>> {
        let active = self
            .conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .filter(|active| Some(&active.key) == self.conversation.session.as_ref())
            .context("No complete assistant response is loaded.")?;
        let latest = active
            .items
            .iter()
            .rev()
            .find(|item| item.kind == projection::ItemKind::AssistantText)
            .context("No complete assistant response is loaded.")?;
        // `/plan propose` is a user action; collect the row pointers once for
        // the shared helper instead of on any render path.
        let candidate = projection::copy::copy_candidates(
            &active.items.to_vec(),
            &active.responses,
            &latest.id,
        )
        .into_iter()
        .find(|candidate| candidate.kind == projection::copy::CopyKind::WholeResponse)
        .context("No complete assistant response is loaded.")?;
        let steps = client_core::parse_steps(&candidate.text);
        anyhow::ensure!(
            !steps.is_empty(),
            "No steps were found in the last response."
        );
        Ok(steps)
    }

    pub(super) fn catalog_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        key: KeyEvent,
    ) -> Result<()> {
        let Route::Catalog(picker) = &mut self.route else {
            return Ok(());
        };
        if let PickerScope::New(_) = picker.scope() {
            match picker.handle_key(key) {
                PickerAction::Cancel => self.close_overlay(),
                PickerAction::Accept if key.kind == KeyEventKind::Press => {
                    let picker = std::mem::replace(&mut self.route, Route::Overview);
                    if let Route::Catalog(picker) = picker {
                        self.choose_new(&picker)?;
                    }
                    self.close_overlay();
                }
                _ => {}
            }
            return Ok(());
        }
        match picker.handle_key(key) {
            PickerAction::Cancel => self.close_overlay(),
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
                self.close_overlay();
            }
            _ => {}
        }
        Ok(())
    }

    /// Lands on a session this dispatch created: opens it when the
    /// captured navigation intent is still eligible and stages the
    /// initial draft exactly as a confirmed creation does.
    async fn land_created(
        &mut self,
        service: &mut ClientService,
        session: SessionKey,
        intent: &client_core::NavigationIntent,
        draft: Option<super::NewDraft>,
    ) {
        let confirmed_model = service.snapshot(session.server()).and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|summary| summary.key == session)
                .and_then(|summary| summary.model.clone())
        });
        if service
            .coordinator()
            .navigation_eligible(intent, session.server())
        {
            if let Err(error) = self.open(service, session.clone()).await {
                self.notice_error(error.to_string());
            } else {
                self.fresh = false;
                if let Some(draft) = draft {
                    match self
                        .stage_initial_prompt(
                            service,
                            session.clone(),
                            intent.epoch,
                            draft.text,
                            draft.literal,
                        )
                        .await
                    {
                        Ok(()) => {
                            if self.new_choice_target.as_ref() == Some(&draft.target)
                                && self.overview_revision == draft.revision
                            {
                                self.overview_editor = Editor::new();
                                self.overview_literal = false;
                            }
                            self.overview_focused = false;
                        }
                        Err(error) => self.notice_error(error.to_string()),
                    }
                }
            }
        } else {
            self.notice_info(format!("Session {session} created · initial draft kept"));
        }
        if let Some(model) = confirmed_model {
            self.remember_model(session.server(), model).await;
        }
    }

    /// Sessions listed at `location` that the pre-dispatch baseline did
    /// not contain and that are not the dispatch route, newest first.
    /// These are the only sessions an Unknown outcome could have made.
    pub(super) fn unknown_candidates(
        baseline: &std::collections::BTreeSet<SessionKey>,
        service: &ClientService,
        intent: &client_core::NavigationIntent,
        location: &LocationKey,
    ) -> Vec<SessionKey> {
        let Some(snapshot) = service.snapshot(intent.server) else {
            return Vec::new();
        };
        let mut candidates: Vec<&runtime::SessionSummary> = snapshot
            .sessions
            .iter()
            .filter(|summary| {
                summary.location == location.as_str()
                    && !baseline.contains(&summary.key)
                    && intent.route.as_ref() != Some(&summary.key)
            })
            .collect();
        candidates.sort_by_key(|summary| std::cmp::Reverse(summary.updated_ms));
        candidates
            .into_iter()
            .map(|summary| summary.key.clone())
            .collect()
    }

    /// Resolves a parked Unknown creation against the latest reconciled
    /// listing, on each refresh. One candidate opens -- but the initial
    /// prompt is never staged into it, because candidate identity is
    /// not proof. Several candidates open none. None keeps waiting
    /// until two further listings landed without one.
    pub(super) async fn land_pending_unknown_create(&mut self, service: &mut ClientService) {
        let Some(mut pending) = self.pending_unknown_create.take() else {
            return;
        };
        if !service
            .coordinator()
            .navigation_eligible(&pending.intent, pending.intent.server)
        {
            self.notice_error(format!(
                "{} · no new session could be confirmed; initial draft kept",
                pending.reason
            ));
            return;
        }
        let candidates = Self::unknown_candidates(
            &pending.baseline,
            service,
            &pending.intent,
            &pending.location,
        );
        match candidates.len() {
            1 => {
                let session = candidates.into_iter().next().expect("one candidate");
                self.land_created(service, session, &pending.intent, None)
                    .await;
                self.notice_error(format!(
                    "{} · opened the new session; initial prompt kept, not sent, because creation was unconfirmed",
                    pending.reason
                ));
            }
            0 => {
                let revision = service
                    .snapshot(pending.intent.server)
                    .map(|snapshot| snapshot.sessions_revision);
                if revision != Some(pending.sessions_revision) {
                    pending.listings_without_candidate =
                        pending.listings_without_candidate.saturating_add(1);
                    pending.sessions_revision = revision.unwrap_or(pending.sessions_revision);
                }
                if pending.listings_without_candidate >= 2 {
                    self.notice_error(format!(
                        "{} · no new session could be confirmed; initial draft kept",
                        pending.reason
                    ));
                } else {
                    self.pending_unknown_create = Some(pending);
                }
            }
            count => {
                self.notice_error(format!(
                    "{} · {count} new sessions appeared at this location, so none was opened and the draft was kept",
                    pending.reason
                ));
            }
        }
    }

    pub(super) async fn complete(&mut self, service: &mut ClientService, completion: Completion) {
        match completion {
            Completion::Prompt { result, revision } => {
                let session = result.session.clone();
                let current = session.is_some() && self.conversation.session == session;
                let mut notice = match &result.result {
                    Ok(SubmissionOutcome::Accepted { .. }) => {
                        Notice::info("Prompt accepted".to_owned())
                    }
                    Ok(SubmissionOutcome::NotAdmitted { reason, .. }) => {
                        Notice::error(format!("Prompt kept · {reason}"))
                    }
                    Ok(SubmissionOutcome::Unknown { reason, .. }) => {
                        Notice::error(format!("Admission unknown · {reason}"))
                    }
                    Err(error) => Notice::error(format!("Prompt kept · {error}")),
                };
                if let Some(session) = &session {
                    if let Err(error) = self.finish_prompt_draft(session, revision, &result).await {
                        notice = Notice::error(format!(
                            "Prompt · could not reconcile saved draft · {error}"
                        ));
                    }
                }
                let _ = service.coordinator_mut().settle_prompt(
                    *result,
                    self.conversation.session.as_ref(),
                    false,
                );
                if current {
                    self.notice = notice;
                }
            }
            Completion::Created {
                result,
                intent,
                draft,
            } => {
                self.creating = false;
                match result.result {
                    Ok(CreateSessionOutcome::Created { session }) => {
                        self.create_baseline = None;
                        self.land_created(service, session, &intent, draft).await;
                    }
                    Ok(CreateSessionOutcome::Unknown { reason }) => {
                        // The daemon may have created the session even
                        // though the outcome is unknown (for example an
                        // agent-set failure after creation). The listing
                        // that proves it reconciles asynchronously, so
                        // act on this snapshot only when it already
                        // shows the candidate; otherwise park the
                        // outcome and let each refresh re-check. The
                        // initial prompt is never staged into a merely
                        // candidate session: identity is not proven.
                        let baseline = self.create_baseline.take();
                        let location =
                            draft
                                .as_ref()
                                .map(|draft| draft.target.0.clone())
                                .or_else(|| {
                                    self.new_choice_target
                                        .as_ref()
                                        .map(|(location, _)| location.clone())
                                });
                        match (baseline, location) {
                            (Some(baseline), Some(location)) => {
                                let candidates = Self::unknown_candidates(
                                    &baseline, service, &intent, &location,
                                );
                                match candidates.len() {
                                    1 => {
                                        let session =
                                            candidates.into_iter().next().expect("one candidate");
                                        if service
                                            .coordinator()
                                            .navigation_eligible(&intent, session.server())
                                        {
                                            self.land_created(service, session, &intent, None)
                                                .await;
                                            self.notice_error(format!(
                                                "{reason} · opened the new session; initial prompt kept, not sent, because creation was unconfirmed"
                                            ));
                                        } else {
                                            self.notice_error(reason);
                                        }
                                    }
                                    0 => {
                                        let sessions_revision = service
                                            .snapshot(intent.server)
                                            .map(|snapshot| snapshot.sessions_revision)
                                            .unwrap_or(0);
                                        self.pending_unknown_create =
                                            Some(super::PendingUnknownCreate {
                                                baseline,
                                                intent,
                                                location,
                                                reason: reason.clone(),
                                                sessions_revision,
                                                listings_without_candidate: 0,
                                            });
                                        self.notice_error(reason);
                                    }
                                    count => {
                                        self.notice_error(format!(
                                            "{reason} · {count} new sessions appeared at this location, so none was opened and the draft was kept"
                                        ));
                                    }
                                }
                            }
                            _ => self.notice_error(reason),
                        }
                    }
                    Ok(
                        CreateSessionOutcome::Rejected { reason }
                        | CreateSessionOutcome::Stale { reason }
                        | CreateSessionOutcome::LocalOverload { reason },
                    ) => {
                        self.create_baseline = None;
                        self.notice_error(reason);
                    }
                    Ok(_) => self.notice_error("Session creation could not be confirmed"),
                    Err(error) => self.notice_error(error.to_string()),
                }
            }
            Completion::Mutation { result, intent } => match result.result {
                Ok(runtime::SessionMutationOutcome::Forked { session }) => {
                    let current = intent.as_ref().is_none_or(|intent| {
                        service
                            .coordinator()
                            .navigation_eligible(intent, session.server())
                    });
                    if current {
                        self.park_forked(session);
                    }
                }
                Ok(runtime::SessionMutationOutcome::Succeeded) => {}
                Ok(
                    runtime::SessionMutationOutcome::Failed { reason }
                    | runtime::SessionMutationOutcome::Unknown { reason },
                ) => {
                    if result.session == self.conversation.session {
                        self.notice_error(reason);
                    }
                }
                Ok(runtime::SessionMutationOutcome::LocalOverload { reason }) => {
                    if result.session == self.conversation.session {
                        self.notice_error(reason);
                    }
                }
                Err(error) => {
                    if result.session == self.conversation.session {
                        self.notice_error(error.to_string());
                    }
                }
            },
            Completion::Plan {
                session,
                state,
                notice,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    if let Route::Plan(view) = &mut self.route {
                        view.set_state(state);
                    } else if !notice.is_empty() {
                        self.notice = notice;
                    }
                }
            }
            Completion::RewindPreview { ticket, result } => {
                if let Route::Rewind(view) = &mut self.route {
                    view.review_mut().finish_preview(&ticket, result);
                }
            }
            Completion::Revert {
                session,
                step,
                result,
            } => {
                let forked = result
                    .result
                    .as_ref()
                    .ok()
                    .and_then(|outcome| outcome.forked.clone());
                let typed_conflicts = result.result.as_ref().ok().and_then(|outcome| {
                    (!outcome.conflicts.is_empty()).then(|| outcome.conflicts.clone())
                });
                let result: Result<runtime::CommandOutcome, runtime::RuntimeError> =
                    result.result.map(|outcome| outcome.command);
                let succeeded = matches!(result, Ok(runtime::CommandOutcome::Succeeded));
                let reason = match &result {
                    Ok(runtime::CommandOutcome::Succeeded) => String::new(),
                    Ok(
                        runtime::CommandOutcome::Rejected { reason }
                        | runtime::CommandOutcome::NotAdmitted { reason }
                        | runtime::CommandOutcome::LocalOverload { reason }
                        | runtime::CommandOutcome::Unknown { reason }
                        | runtime::CommandOutcome::Stale { reason },
                    ) => reason.clone(),
                    Ok(_) => "The revert result is unknown".to_owned(),
                    Err(error) => error.to_string(),
                };
                let commit_failed = matches!(step, super::RevertStep::Commit(_));
                // A completion answers the session it was dispatched for.
                // Mutating another session's open picker would stage a
                // foreign boundary there, or clear its in-flight commit.
                let view_matches = matches!(&self.route, Route::Rewind(view) if view.review().session() == &session);
                if view_matches {
                    if let Route::Rewind(view) = &mut self.route {
                        if commit_failed {
                            view.finish_commit();
                        }
                        if matches!(step, RevertStep::Stage(_)) && !succeeded {
                            view.finish_stage();
                        }
                        if matches!(step, RevertStep::Clear) {
                            view.finish_clear();
                        }
                        match step {
                            RevertStep::Stage(boundary) if succeeded => {
                                view.confirm_staged(boundary.clone());
                                view.set_status(
                                    "Files staged reversibly. C commit · X clear.".to_owned(),
                                    Some(boundary),
                                );
                            }
                            RevertStep::Commit(_) if succeeded => {
                                view.set_status("Revert committed.".to_owned(), None);
                            }
                            RevertStep::Clear if succeeded => {
                                view.set_status("Staged revert cancelled.".to_owned(), None);
                            }
                            _ => {
                                if commit_failed {
                                    // Typed conflicts from the runtime outcome win;
                                    // the message parse is only a display fallback
                                    // for outcomes that carry no typed files.
                                    if let Some(files) = typed_conflicts
                                        .clone()
                                        .or_else(|| rewind_conflict_files(&reason))
                                    {
                                        view.record_conflict(files);
                                    } else {
                                        let staged = view.staged().cloned();
                                        view.set_status(reason.clone(), staged);
                                    }
                                } else {
                                    let staged = view.staged().cloned();
                                    view.set_status(reason.clone(), staged);
                                }
                            }
                        }
                    }
                }
                if !reason.is_empty() && self.conversation.session.as_ref() == Some(&session) {
                    self.notice_error(reason);
                }
                // A committed fork-checkpoint rewind left the source live;
                // land in the fork the way a fork mutation does.
                if let Some(fork) = forked {
                    if self.conversation.session.as_ref() == Some(&session) {
                        self.park_forked(fork);
                    }
                }
            }
            Completion::HistoryRevert { session, result } => {
                if matches!(&self.route, Route::Rewind(view) if view.review().session() == &session)
                {
                    if let Route::Rewind(view) = &mut self.route {
                        view.finish_remove();
                    }
                }
                if self.conversation.session.as_ref() == Some(&session) {
                    match result {
                        Ok(runtime::SessionMutationOutcome::Succeeded) => {
                            self.close_overlay();
                            self.notice_info("Turns removed. Files were not changed.");
                        }
                        Ok(
                            runtime::SessionMutationOutcome::Failed { reason }
                            | runtime::SessionMutationOutcome::Unknown { reason }
                            | runtime::SessionMutationOutcome::LocalOverload { reason },
                        ) => self.notice_error(reason),
                        Ok(_) => self.notice_error("The turns were not removed."),
                        Err(error) => self.notice_error(error),
                    }
                }
            }
            Completion::PermissionPolicy {
                session,
                location,
                result,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.permissions.policy = Some(super::PolicyView {
                        session,
                        location,
                        result,
                    });
                }
            }
            Completion::PermissionCycle {
                session,
                location,
                dispatch,
                policy,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    let notice = match (&dispatch, &policy) {
                        (Ok(()), Ok(reported)) => Notice::info(format!(
                            "Permissions · {}",
                            super::draw::policy_text(*reported)
                        )),
                        (Ok(()), Err(_)) => Notice::info("Permissions cycled".to_owned()),
                        (Err(reason), _) => Notice::error(reason.clone()),
                    };
                    self.permissions.policy = Some(super::PolicyView {
                        session,
                        location,
                        result: policy,
                    });
                    self.notice = notice;
                }
            }
            Completion::UsageLimits { session, result } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.conversation.usage_limits =
                        Some(super::UsageLimitView { session, result });
                }
            }
            Completion::Compaction {
                result,
                revision,
                session,
            } => {
                self.finish_compaction(service, result, revision, &session)
                    .await;
            }
            Completion::NewLocationRead { scope, result } => {
                if result.is_err() {
                    // Off the active reads, onto the retry set: the
                    // scope must not wedge this epoch, nor hot-retry.
                    self.new_location_reads.remove(&scope);
                    self.new_location_failed_reads.insert(scope.clone());
                } else {
                    self.new_location_failed_reads.remove(&scope);
                }
                let current_epoch = service
                    .snapshot(scope.server)
                    .map(|snapshot| snapshot.epoch);
                let target = (scope.location.clone(), scope.server);
                if current_epoch == Some(scope.epoch) {
                    let models = self
                        .new_snapshot
                        .as_ref()
                        .filter(|snapshot| snapshot.server == target.1)
                        .and_then(|snapshot| snapshot.catalog_for_location(&target.0))
                        .and_then(|catalog| catalog.models.loaded());
                    let choice = if self.new_choice_target.as_ref() == Some(&target) {
                        Some(&mut self.new_choice)
                    } else {
                        self.new_choices.get_mut(&target)
                    };
                    match result {
                        Ok(defaults) => {
                            // A pin is a chosen default, so it outranks both
                            // inheritance from the newest session and the
                            // server's value. An explicit CLI or picker choice
                            // is never replaced.
                            let pinned = [defaults.project_pin, defaults.application_pin]
                                .into_iter()
                                .flatten()
                                .filter_map(|preference| preference.model)
                                .find(|model| pin_applies(model, models));
                            if let Some(choice) = choice.filter(|choice| {
                                matches!(
                                    choice.model_source,
                                    NewModelSource::ServerDefault
                                        | NewModelSource::Inherited
                                        | NewModelSource::Pin
                                )
                            }) {
                                if let Some(model) = pinned {
                                    choice.model = Some(model);
                                    choice.model_source = NewModelSource::Pin;
                                } else if matches!(
                                    choice.model_source,
                                    NewModelSource::ServerDefault | NewModelSource::Pin
                                ) {
                                    choice.model = defaults.server_default;
                                    choice.model_source = NewModelSource::ServerDefault;
                                }
                            }
                        }
                        Err(error)
                            if self.choosing_new()
                                && self.new_choice_target.as_ref() == Some(&target) =>
                        {
                            self.notice_error(format!(
                                "Could not read new-session defaults · {error}"
                            ));
                        }
                        Err(_) => {} // A detached target cannot replace the visible notice.
                    }
                }
            }
            Completion::Command { result, revision } => {
                let accepted = matches!(result.result, Ok(CommandOutcome::Succeeded));
                let mut notice = match result.result {
                    // Success shows in the transcript; only refusals need words.
                    Ok(CommandOutcome::Succeeded) => Notice::info(String::new()),
                    Ok(
                        CommandOutcome::Rejected { reason }
                        | CommandOutcome::NotAdmitted { reason }
                        | CommandOutcome::LocalOverload { reason }
                        | CommandOutcome::Unknown { reason }
                        | CommandOutcome::Stale { reason },
                    ) => Notice::error(reason),
                    Ok(_) => Notice::error("The command's result is unknown".to_owned()),
                    Err(error) => Notice::error(error.to_string()),
                };
                if let Some(session) = &result.session {
                    if let Err(error) = self
                        .finish_command_draft(service, session, revision, accepted)
                        .await
                    {
                        notice = Notice::error(format!(
                            "Command · could not reconcile saved draft · {error}"
                        ));
                    }
                }
                if result.session == self.conversation.session {
                    self.notice = notice;
                }
            }
            Completion::Diff { ticket, outcome } => {
                let _ = self.changes.apply_result(ticket, outcome);
            }
            Completion::Queue {
                session,
                text,
                recalled,
            } => {
                self.queue.set_pending(false);
                // The captured session owns the recalled text even when the
                // reader has since switched routes or conversations.
                if let Some(recalled) = recalled {
                    self.edit_session(service, &session, |editor| {
                        // A draft typed while the cancel ran is kept; the
                        // recalled prompt follows it rather than replacing
                        // it.
                        let joined = if editor.text().is_empty() {
                            recalled
                        } else {
                            format!("{}\n{recalled}", editor.text())
                        };
                        editor.set_text(joined);
                        true
                    });
                }
                if self.conversation.session.as_ref() == Some(&session) {
                    self.notice = text;
                }
            }
            Completion::Interaction { session, result } => {
                self.permissions.interaction_pending.remove(&session);
                if self.conversation.session.as_ref() == Some(&session) {
                    match result.result {
                        Ok(InteractionReplyOutcome::Settled) => {
                            if matches!(self.route, Route::Question(_)) {
                                self.close_overlay();
                            }
                            self.notice_info("Reply recorded");
                        }
                        Ok(InteractionReplyOutcome::Stale { .. }) => {
                            self.notice_error("The request changed; the reply was not applied");
                        }
                        Ok(
                            InteractionReplyOutcome::Unavailable { reason }
                            | InteractionReplyOutcome::Rejected { reason }
                            | InteractionReplyOutcome::Unknown { reason }
                            | InteractionReplyOutcome::LocalOverload { reason },
                        ) => self.notice_error(reason),
                        Ok(_) => self.notice_error("The reply outcome is unknown"),
                        Err(error) => self.notice_error(error.to_string()),
                    }
                }
            }
            Completion::GoalChange {
                session,
                text,
                restore,
            } => {
                if let Some(restore) = restore {
                    self.edit_session(service, &session, |editor| {
                        // Text typed while the change ran is kept; the command
                        // follows it, as a recalled queue prompt does.
                        let joined = if editor.text().is_empty() {
                            restore
                        } else {
                            format!("{}\n{restore}", editor.text())
                        };
                        editor.set_text(joined);
                        true
                    });
                }
                if self.conversation.session.as_ref() == Some(&session) {
                    self.notice = text;
                }
            }
            Completion::Notice { session, text } => {
                if session == self.conversation.session {
                    self.notice = text;
                }
            }
            Completion::AgentSwitch {
                session,
                revision,
                text,
                succeeded,
            } => {
                let _ = self
                    .finish_command_draft(service, &session, revision, succeeded)
                    .await;
                if self.conversation.session.as_ref() == Some(&session) {
                    self.notice = text;
                }
            }
            Completion::Interrupt {
                session,
                press,
                result,
            } => {
                if let Err(error) = result {
                    // Settle only this press. A snapshot may already
                    // have confirmed it (the entry is gone, and its
                    // notice must not be overwritten by this late
                    // failure), or a newer press may have replaced it
                    // (its entry and pending outcome stay untouched).
                    let own_press = self
                        .permissions
                        .pending_interrupts
                        .get(&session)
                        .is_some_and(|pending| pending.press == press);
                    if own_press {
                        self.permissions.pending_interrupts.remove(&session);
                        if self.conversation.session.as_ref() == Some(&session) {
                            self.notice = Notice::error(error);
                        }
                    }
                }
                // Ok: the daemon accepted the interrupt. Say
                // nothing yet; refresh confirms or refuses the
                // outcome from the next snapshot.
            }
            Completion::MentionFiles {
                session,
                query,
                result,
            } => {
                if self.conversation.session.as_ref() == Some(&session)
                    && query == self.composer.mention_files.1
                {
                    self.composer.mention_lookup = None;
                    match result {
                        Ok(entries) => {
                            self.composer.mention_error = None;
                            self.composer.mention_files = (query.clone(), query, entries);
                        }
                        Err(message) => {
                            self.composer.mention_error = Some((query, message));
                        }
                    }
                }
            }
            Completion::OlderLoaded { session, text } => {
                self.conversation.loading_older = false;
                if Some(session) == self.conversation.session {
                    self.notice = text;
                }
            }
            Completion::Opened { .. } => {
                self.complete_opened(service, completion).await;
            }
            Completion::PendingModelSaved { session, result } => {
                self.composer.pending_model_save_inflight.remove(&session);
                if let Err(error) = result {
                    self.composer.pending_model_saves.insert(session.clone());
                    if self.conversation.session.as_ref() == Some(&session) {
                        self.notice_error(format!(
                            "Pending model could not be saved \u{b7} {error}"
                        ));
                    }
                }
            }
            Completion::PendingModelLoaded { session, result } => {
                // The load is finished either way: leaving the session in
                // the set would drop its deferred model for the process
                // lifetime after one transient failure.
                self.composer.pending_model_loads.remove(&session);
                match result {
                    Ok(Some(model)) => {
                        // A choice deferred after the load was scheduled
                        // wins: never overwrite a live pending entry with
                        // the loaded one.
                        self.composer.pending_models.entry(session).or_insert(model);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if self.conversation.session.as_ref() == Some(&session) {
                            self.notice_error(format!(
                                "Stored pending model could not be loaded \u{b7} {error}"
                            ));
                        }
                    }
                }
            }
            Completion::DraftSaved { result, session } => {
                if result.is_ok() {
                    self.evict_saved_draft(&session);
                }
                if self.conversation.session.as_ref() == Some(&session) {
                    if let Err(error) = result {
                        self.notice_error(format!("Draft could not be saved · {error}"));
                    }
                }
            }
        }
    }
}

/// Applies one edit to whatever plan document is newest on disk. The flag
/// says a CAS conflict forced a retry on top of a newer change. A plain
/// retry is not a merge: wholesale edits replace, they do not combine.
async fn save_plan_document(
    storage: &storage_redb::StorageHandle,
    owner: &SessionKey,
    project: Option<&str>,
    edit: &client_core::PlanEdit,
) -> Result<(client_core::GoalPlan, bool), String> {
    // Tasks an Accept produced on its first attempt. If a CAS retry
    // then finds no proposal but exactly those tasks, another writer
    // already accepted it: that is success, not NoProposal.
    let mut accepted_tasks: Option<Vec<client_core::PlanTask>> = None;
    for attempt in 0..5 {
        let stored = storage
            .read_plan(owner.server(), owner.session().clone())
            .await
            .map_err(|error| error.to_string())?;
        let (revision, mut plan) = match stored {
            Some(record) => (
                record.revision,
                client_core::GoalPlan::decode(owner, &record.body)
                    .map_err(|error| error.to_string())?,
            ),
            None => (
                0,
                client_core::GoalPlan::new(owner, project.unwrap_or_default()),
            ),
        };
        if accept_already_applied(edit, accepted_tasks.as_deref(), &plan) {
            return Ok((plan, true));
        }
        plan.project = effective_project(project, &plan.project).to_owned();
        plan.apply(edit).map_err(|error| error.to_string())?;
        if matches!(edit, client_core::PlanEdit::Accept) {
            accepted_tasks = Some(plan.tasks.clone());
        }
        let body = plan.encode().map_err(|error| error.to_string())?;
        match storage
            .write_plan(owner.server(), owner.session().clone(), revision, body)
            .await
            .map_err(|error| error.to_string())?
        {
            storage_redb::PlanWrite::Written(_) => return Ok((plan, attempt > 0)),
            storage_redb::PlanWrite::Conflict(_) => {}
        }
    }
    Err("The plan kept changing elsewhere. Try again.".to_owned())
}

/// The project a save writes: a captured non-empty project wins,
/// otherwise the stored document keeps its own.
fn effective_project<'a>(captured: Option<&'a str>, stored: &'a str) -> &'a str {
    match captured {
        Some(project) if !project.is_empty() => project,
        _ => stored,
    }
}

/// Whether a CAS retry of an Accept finds the goal state already
/// reached by another writer.
fn accept_already_applied(
    edit: &client_core::PlanEdit,
    accepted_tasks: Option<&[client_core::PlanTask]>,
    plan: &client_core::GoalPlan,
) -> bool {
    matches!(edit, client_core::PlanEdit::Accept)
        && plan.proposal.is_none()
        && accepted_tasks.is_some_and(|tasks| plan.tasks == tasks)
}

/// Wall-clock milliseconds for the shared recent-model ordering.
fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// How long one new-location defaults read may wait on the server.
const NEW_LOCATION_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Bounds one new-location read await. A timeout is an ordinary read
/// failure: the completion records it and a later re-entry retries,
/// instead of the scope staying wedged on a Loading slot forever.
async fn bounded_read<T>(
    future: impl std::future::Future<Output = Result<T>>,
    timeout: std::time::Duration,
    label: &str,
) -> Result<T> {
    match tokio::time::timeout(timeout, future).await {
        Ok(inner) => inner,
        Err(_) => Err(anyhow::anyhow!(
            "{label} timed out after {}s; new-session defaults were not read",
            timeout.as_secs()
        )),
    }
}

/// Whether Esc may close the rewind picker after a cancel. A staged
/// revert whose clear could not be prepared keeps the picker open.
fn esc_clear_should_close(staged: bool, prepared_ok: bool) -> bool {
    !staged || prepared_ok
}

/// What a parked fork landing should do on one refresh check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ForkLanding {
    Wait,
    Land,
    GiveUp,
}

fn fork_landing_step(known: bool, checks: u8) -> ForkLanding {
    if known {
        ForkLanding::Land
    } else if checks >= 50 {
        ForkLanding::GiveUp
    } else {
        ForkLanding::Wait
    }
}

/// The storage key of one session's persisted pending model.
fn pending_model_key(session: &SessionKey) -> String {
    format!(
        "pending-model:{}:{}",
        session.server(),
        session.session().as_str()
    )
}

/// Encodes a pending model for storage.
fn encode_pending_model(model: &harness_api::ModelRef) -> Option<String> {
    serde_json::to_string(model).ok()
}

/// Decodes a persisted pending model. A corrupt record reads as none.
fn decode_pending_model(value: &str) -> Option<harness_api::ModelRef> {
    serde_json::from_str(value).ok()
}

/// Whether a pinned model may be applied. An unloaded catalog cannot
/// prove a pin invalid, so it never drops one; creation re-checks the
/// model against the loaded catalog before dispatch.
fn pin_applies(model: &harness_api::ModelRef, models: Option<&[harness_api::ModelInfo]>) -> bool {
    models.is_none_or(|catalog| harness_api::check_model(model, Some(catalog)).is_ok())
}

/// The newest usable user-message boundary in loaded items. A newest
/// user row that is a fragment, or whose id does not parse, does not
/// hide an earlier valid boundary.
fn newest_user_message_from(items: &projection::TranscriptRows) -> Option<identity::MessageId> {
    items.iter().rev().find_map(|item| {
        if item.kind != projection::ItemKind::UserText {
            return None;
        }
        let message = item.message.as_ref()?;
        identity::MessageId::try_new(message.native()).ok()
    })
}

/// The notice for an acknowledged child interrupt. Acknowledgement is
/// not confirmation that the child stopped, so the wording says only
/// that the interrupt was requested.
fn child_interrupt_success_notice() -> Notice {
    Notice::info("Child interrupt requested".to_owned())
}

fn switch_notice(result: OperationOutcome<Result<(), String>>) -> Notice {
    match result.result {
        Ok(Ok(())) => Notice::info("Selection applied".to_owned()),
        Ok(Err(reason)) => Notice::error(reason),
        Err(error) => Notice::error(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    use super::accept_already_applied;
    use super::bounded_read;
    use super::child_interrupt_success_notice;
    use super::decode_pending_model;
    use super::effective_project;
    use super::encode_pending_model;
    use super::esc_clear_should_close;
    use super::fork_landing_step;
    use super::newest_user_message_from;
    use super::pending_model_key;
    use super::pin_applies;
    use super::ForkLanding;

    fn session() -> SessionKey {
        SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_ops").expect("session id"),
        )
    }

    fn user_item(name: &str, message: Option<&str>) -> Arc<projection::TranscriptItem> {
        let session = session();
        let message = message.map(|name| {
            harness_api::MessageId::try_new(session.clone(), name).expect("message id")
        });
        Arc::new(projection::TranscriptItem {
            id: projection::TranscriptItemId::from_encoded(name),
            item: harness_api::ItemId::try_new(session.clone(), None, name).expect("item id"),
            session,
            message,
            kind: projection::ItemKind::UserText,
            content_rev: 1,
            heading: String::new(),
            body: name.to_owned(),
            status: projection::ItemStatus::None,
            has_full_content: false,
            truncated: false,
            shell_id: None,
            model: None,
            children: Vec::new(),
            diff: None,
            created_ms: None,
            duration_ms: None,
            exit_code: None,
            shell_end: None,
            marker: None,
        })
    }

    #[test]
    fn newest_user_message_skips_a_fragment_newest_row() {
        let rows = projection::TranscriptRows::from_items(&[
            user_item("a", Some("msg_old")),
            user_item("b", None),
        ]);
        let found = newest_user_message_from(&rows).expect("earlier boundary");
        assert_eq!(found.as_str(), "msg_old");
    }

    #[test]
    fn esc_clear_stays_open_when_clear_preparation_failed() {
        assert!(!esc_clear_should_close(true, false));
        assert!(esc_clear_should_close(true, true));
        assert!(esc_clear_should_close(false, false));
    }

    #[test]
    fn fork_landing_waits_then_lands_then_gives_up() {
        assert_eq!(fork_landing_step(false, 0), ForkLanding::Wait);
        assert_eq!(fork_landing_step(false, 49), ForkLanding::Wait);
        assert_eq!(fork_landing_step(false, 50), ForkLanding::GiveUp);
        assert_eq!(fork_landing_step(true, 0), ForkLanding::Land);
        assert_eq!(fork_landing_step(true, 50), ForkLanding::Land);
    }

    #[test]
    fn an_unloaded_catalog_never_drops_a_pin() {
        let model = harness_api::ModelRef {
            id: "m1".to_owned(),
            provider_id: "p1".to_owned(),
            variant: None,
        };
        assert!(pin_applies(&model, None));
        assert!(!pin_applies(&model, Some(&[])));
    }

    #[test]
    fn a_missing_project_never_blanks_the_stored_one() {
        assert_eq!(effective_project(None, "prj_stored"), "prj_stored");
        assert_eq!(effective_project(Some(""), "prj_stored"), "prj_stored");
        assert_eq!(effective_project(Some("prj_new"), "prj_stored"), "prj_new");
    }

    #[test]
    fn accept_retry_recognizes_the_goal_state() {
        let owner = session();
        let mut plan = client_core::GoalPlan::new(&owner, "prj_x");
        let tasks = vec![client_core::PlanTask {
            id: "t1".to_owned(),
            title: "Step one".to_owned(),
            status: client_core::TaskStatus::Todo,
            depends_on: Vec::new(),
            evidence: Vec::new(),
        }];
        plan.tasks = tasks.clone();
        assert!(accept_already_applied(
            &client_core::PlanEdit::Accept,
            Some(&tasks),
            &plan
        ));
        plan.proposal = Some(tasks.clone());
        assert!(!accept_already_applied(
            &client_core::PlanEdit::Accept,
            Some(&tasks),
            &plan
        ));
        assert!(!accept_already_applied(
            &client_core::PlanEdit::Reject,
            Some(&tasks),
            &plan
        ));
    }

    #[test]
    fn child_interrupt_acknowledgement_is_not_claimed_as_stopped() {
        let notice = child_interrupt_success_notice();
        assert_eq!(notice.text, "Child interrupt requested");
    }

    #[test]
    fn pending_model_round_trips_and_names_its_session() {
        let owner = session();
        let model = harness_api::ModelRef {
            id: "m1".to_owned(),
            provider_id: "p1".to_owned(),
            variant: Some("high".to_owned()),
        };
        let encoded = encode_pending_model(&model).expect("encode");
        assert_eq!(decode_pending_model(&encoded), Some(model));
        assert_eq!(decode_pending_model("not json"), None);
        let key = pending_model_key(&owner);
        assert!(key.contains("ses_ops"), "key names the session: {key}");
        assert!(key.starts_with("pending-model:"), "key: {key}");
    }

    #[tokio::test]
    async fn a_new_location_read_times_out_instead_of_wedging_its_scope() {
        let ready = bounded_read(
            async { Ok::<u8, anyhow::Error>(7) },
            std::time::Duration::from_secs(1),
            "the location catalog read",
        )
        .await
        .expect("a ready read passes through");
        assert_eq!(ready, 7);
        let error = bounded_read(
            std::future::pending::<anyhow::Result<u8>>(),
            std::time::Duration::from_millis(10),
            "the location catalog read",
        )
        .await
        .expect_err("a read that never resolves is bounded");
        let message = error.to_string();
        assert!(message.contains("timed out"), "{message}");
        assert!(message.contains("location catalog"), "{message}");
    }
}
