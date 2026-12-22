//! Typed OpenCode operations and asynchronous completion reconciliation.

use anyhow::Context;

use crate::app::shell::effects::Effects;
use anyhow::Result;
use client_core::ComposerIntent;
use client_core::LocalInvocation;
use client_core::OperationOutcome;
use client_core::SessionActivity;
use client_core::SessionMutation;
use client_core::SteerOverride;
use client_core::{CommandCatalog, IntentContext};
use harness_api::ModelRef;
use harness_api::PromptDraft;
use identity::SessionId;
use identity::SessionKey;
use runtime::SubmissionOutcome;

use crate::catalog::CatalogChoice;

use crate::catalog::CatalogKind;

use crate::catalog::CatalogPicker;

use identity::LocationKey;
use identity::ServerId;

use super::{CreateFollow, CreatePurpose, NewLocationRead, NewModelSource, Notice};
use crate::app::catalog::NewChoice;
use crate::app::shell::app::PendingPrompt;

use crate::draft_store;
use crate::editor::Editor;
use crate::history::HistoryView;
use crate::local_extension::LocalExtension;
use crate::model_defaults;
use crate::model_defaults::DefaultScope;
use crate::model_defaults::ModelDefaultAction;
use crate::plan::PlanState;
use crate::plan::PlanView;
use crate::rewind::RewindMode;
use crate::rewind::RewindView;
use crate::service::ClientService;

use super::App;

use super::super::dispatches::Dispatches;
use super::super::dispatches::Settling;
use super::super::dispatches::SettlingKind;
use super::Route;
use crate::app::screen::Screen;

/// Why turn removal cannot open under one reported history-revert
/// capability state, when it cannot. Ready and unproven both pass: the
/// feature is offered, and evidence is recorded only after use.
pub(super) fn remove_turns_refusal(history_revert: runtime::Capability) -> Option<&'static str> {
    history_revert
        .reason()
        .map(|_| "/revert is not available on this server.")
}

/// What `/undo` or `/redo` should do under the reported file-undo
/// capability: dispatch one typed action, or show one line.
#[derive(Clone, Debug, Eq, PartialEq)]
enum FileUndoStep {
    /// Show this line instead of dispatching.
    Line(String),
    /// Dispatch this typed action.
    Dispatch(runtime::SessionAction),
}

/// Decides a file-undo request. The capability wins over the arguments: a
/// harness without file undo gets its reason even for malformed input.
fn file_undo_step(undo: bool, arguments: &str, unavailable: Option<&str>) -> FileUndoStep {
    // The local syntax is checked first: it is actionable whether or not the
    // harness offers the action, and nothing is dispatched either way.
    if undo {
        if !crate::local_extension::undo_arguments_valid(arguments) {
            return FileUndoStep::Line("Usage: /undo [count]".to_owned());
        }
    } else if !crate::local_extension::redo_arguments_valid(arguments) {
        return FileUndoStep::Line("Usage: /redo".to_owned());
    }
    if let Some(reason) = unavailable {
        return FileUndoStep::Line(format!(
            "File undo is not available on this harness · {reason}"
        ));
    }
    if undo {
        let turns = arguments.trim().parse::<u32>().unwrap_or(1);
        FileUndoStep::Dispatch(runtime::SessionAction::UndoFileChanges { turns })
    } else {
        FileUndoStep::Dispatch(runtime::SessionAction::RedoFileChanges)
    }
}

/// The notice label for one file-undo action.
fn file_undo_label(action: &runtime::SessionAction) -> String {
    match action {
        runtime::SessionAction::UndoFileChanges { turns: 1 } => "Undo 1 turn".to_owned(),
        runtime::SessionAction::UndoFileChanges { turns } => format!("Undo {turns} turns"),
        runtime::SessionAction::RedoFileChanges => "Redo".to_owned(),
        _ => "Session change".to_owned(),
    }
}

/// What `/btw` should do: ask one question, or show one line.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SideQuestionStep {
    /// Show this line instead of asking.
    Line(String),
    /// Ask this question.
    Ask(String),
}

/// Decides a side question. An empty question asks for one, and a harness
/// without the capability names its reason instead of faking an answer.
fn side_question_step(question: &str, unavailable: Option<&str>) -> SideQuestionStep {
    let question = question.trim();
    if question.is_empty() {
        return SideQuestionStep::Line(
            "Type your question after /btw. It is answered transiently and is not a turn."
                .to_owned(),
        );
    }
    if let Some(reason) = unavailable {
        return SideQuestionStep::Line(format!(
            "Side questions are not available on this harness · {reason}"
        ));
    }
    SideQuestionStep::Ask(question.to_owned())
}

/// What `/permissions <argument>` should do once the neutral
/// permission-mode path is known to exist.
#[derive(Clone, Debug, Eq, PartialEq)]
enum PermissionModeRequest {
    /// Show this line instead of dispatching.
    Line(String),
    /// Dispatch this mode.
    Set(harness_api::PermissionMode),
}

/// Decides `/permissions` under the neutral path. An empty argument reports
/// the current mode, `cycle` advances from it, and a mode word sets it. An
/// unknown current mode is never guessed.
fn permission_mode_request(
    arguments: &str,
    current: Option<harness_api::PermissionMode>,
) -> PermissionModeRequest {
    const USAGE: &str = "Usage: /permissions [ask|auto|readonly|always|cycle]";
    let word = arguments.trim();
    if word.is_empty() {
        return match current {
            Some(mode) => PermissionModeRequest::Line(format!("Permission mode · {}", mode.wire())),
            None => PermissionModeRequest::Line(
                "Permission mode · not reported by this harness".to_owned(),
            ),
        };
    }
    if word == "cycle" {
        return match current.and_then(next_permission_mode) {
            Some(mode) => PermissionModeRequest::Set(mode),
            None => PermissionModeRequest::Line(
                "The current permission mode is unknown; it cannot be cycled".to_owned(),
            ),
        };
    }
    match harness_api::PermissionMode::from_wire(word) {
        Some(mode) => PermissionModeRequest::Set(mode),
        None => PermissionModeRequest::Line(USAGE.to_owned()),
    }
}

/// The mode after `mode`, wrapping around. `Always` turns every question
/// off, so cycling never lands on it, as in amaretto's own cycle.
fn next_permission_mode(mode: harness_api::PermissionMode) -> Option<harness_api::PermissionMode> {
    use harness_api::PermissionMode;
    match mode {
        PermissionMode::Ask => Some(PermissionMode::Auto),
        PermissionMode::Auto => Some(PermissionMode::Readonly),
        PermissionMode::Readonly | PermissionMode::Always => Some(PermissionMode::Ask),
        _ => None,
    }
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

/// The tree root of `owner` in the current snapshot: the session a
/// reply may be prepared against. Core accepts a request owned by the
/// shown session or a descendant, so a picker row for a sibling or the
/// parent prepares against their shared root, never against the sibling
/// that happens to be displayed. An unknown owner anchors to itself,
/// which core then judges directly.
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

/// Whether a submit while busy steers the running turn or queues behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Steering {
    Steer,
    Queue,
}

/// A session action waiting for its second command.
#[derive(Debug)]
pub(super) struct PendingSessionAction {
    /// The exact session the first command named.
    session: SessionKey,
    /// The action the second command must repeat.
    mutation: SessionMutation,
    /// The binding captured at the first command. A changed session makes
    /// the confirmation refuse instead of acting on a stale target.
    captured: client_core::SessionActionTarget,
}

/// Whether two session mutations are the same action on the same target.
fn same_mutation(left: &SessionMutation, right: &SessionMutation) -> bool {
    match (left, right) {
        (
            SessionMutation::Archive { archived: left },
            SessionMutation::Archive { archived: right },
        ) => left == right,
        (SessionMutation::Delete, SessionMutation::Delete) => true,
        _ => false,
    }
}
/// Which half of a permission policy a cycle advances.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PolicyHalf {
    /// The approval policy: how often the harness asks.
    Approval,
    /// The sandbox policy: how the harness confines execution.
    Sandbox,
}

/// Whether the text is sent as typed or parsed as a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interpretation {
    Literal,
    Parsed,
}

/// Whether the settling task is a compaction (which clears the notice).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compaction {
    Active,
    Inactive,
}

/// Whether the command was accepted by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Acceptance {
    Accepted,
    Rejected,
}

impl App {
    pub(super) fn action(&self, steer: bool) -> client_core::ComposerAction {
        let busy = self.conversation.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.sessions.iter().any(|summary| {
                Some(&summary.key) == self.conversation.session.as_ref()
                    && summary.activity.is_working()
            })
        });
        let activity = if busy {
            SessionActivity::Busy
        } else {
            SessionActivity::Idle
        };
        let steer_override = if steer {
            SteerOverride::Requested
        } else {
            SteerOverride::Absent
        };
        client_core::resolve_composer_action(activity, steer_override)
    }

    pub(super) async fn submit(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        steer: Steering,
    ) -> Result<()> {
        let steer = steer == Steering::Steer;
        self.submit_with_intent(
            service,
            effects,
            if steer {
                Steering::Steer
            } else {
                Steering::Queue
            },
            Interpretation::Parsed,
        )
        .await
    }

    pub(super) async fn submit_with_intent(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        steer: Steering,
        literal: Interpretation,
    ) -> Result<()> {
        let literal = literal == Interpretation::Literal;
        let steer = steer == Steering::Steer;
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        let Some(draft) = self.composer.drafts.get(&session) else {
            return Ok(());
        };
        // The transport refuses empty prompt text, so an attachment alone
        // does not make the draft sendable; it does change how the text is
        // classified (a command is refused when an attachment rides along).
        let has_attachments = !draft.attachments.is_empty();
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
                    has_attachments,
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
                let task = effects.command(prepared.dispatch(), revision);
                self.track_settling(task.id(), &session, Compaction::Inactive);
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
                let task = effects.command(prepared.dispatch(), revision);
                self.track_settling(task.id(), &session, Compaction::Inactive);
            }
            ComposerIntent::LocalCommand(LocalInvocation::Compact) => {
                self.request_compaction(service, effects, &session, revision)?;
            }
            ComposerIntent::LocalCommand(command) => {
                let mut defer_local_clear = false;
                match command {
                    LocalInvocation::Transcript => {
                        self.screen.detailed = !self.screen.detailed;
                        self.conversation.project(self.screen.detailed);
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
                        self.overview.view.select_session(&session);
                        self.screen.route = Route::Overview;
                    }
                    LocalInvocation::Help => self.screen.open_help(),
                    LocalInvocation::Queue => self.open_queue(),
                    LocalInvocation::Export => {
                        self.screen.base_for_overlay();
                        self.screen.route = Route::Export(crate::app::screen::PathEditor {
                            editor: Editor::new(),
                            purpose: crate::app::screen::EditorPurpose::Export,
                        })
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
                        self.overview.project = self
                            .conversation
                            .summary()
                            .and_then(|summary| {
                                identity::LocationKey::try_new(summary.location.clone()).ok()
                            })
                            .map(|location| (location, session.server()));
                        self.screen.fresh = true;
                        self.overview.focused = true;
                        self.catalog.fresh_greeting =
                            margarita_ui::welcome::greeting(&self.catalog.recent_greetings);
                        self.screen.route = Route::Overview;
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
                        let task = effects.agent_switch(prepared, target, revision);
                        self.track_settling(task.id(), &session, Compaction::Inactive);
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
                    self.finish_command_draft(service, &session, revision, Acceptance::Accepted)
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
        effects: &mut Effects,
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
        let task = effects.command(prepared.dispatch(), revision);
        self.track_settling(task.id(), session, Compaction::Inactive);
        Ok(())
    }

    /// `/undo` and `/redo`: typed file-undo actions, gated on the harness's
    /// reported file-undo capability. A harness without it gets one line
    /// naming the reason instead of a named command nobody verified.
    fn file_undo(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        undo: bool,
        arguments: &str,
    ) -> Result<()> {
        let unavailable = self
            .conversation
            .feature_reason(harness_api::Feature::FileUndo)
            .map(str::to_owned);
        match file_undo_step(undo, arguments, unavailable.as_deref()) {
            FileUndoStep::Line(text) => {
                self.notice_info(text);
            }
            FileUndoStep::Dispatch(action) => {
                let label = file_undo_label(&action);
                let prepared = service
                    .coordinator_mut()
                    .prepare_session_action(session, action)?;
                effects.session_action(prepared, session.clone(), label);
            }
        }
        Ok(())
    }

    /// `/btw <question>`: one transient side question through the typed
    /// action. The answer is ephemeral and never becomes a turn, so it is
    /// shown in the notice row rather than written into the transcript.
    fn side_question(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        question: &str,
    ) -> Result<()> {
        match side_question_step(
            question,
            self.conversation
                .feature_reason(harness_api::Feature::SideQuestions)
                .map(str::to_owned)
                .as_deref(),
        ) {
            SideQuestionStep::Line(text) => {
                self.notice_info(text);
            }
            SideQuestionStep::Ask(question) => {
                let prepared = service
                    .coordinator_mut()
                    .prepare_side_question(session, &question)?;
                effects.side_question(prepared, session.clone());
            }
        }
        Ok(())
    }

    /// `/permissions [ask|auto|readonly|always|cycle]`: the neutral
    /// permission-mode action when the harness reports it, and the daemon's
    /// own command only when the neutral path does not exist.
    fn permissions_command(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        revision: u64,
        arguments: &str,
    ) -> Result<()> {
        if self
            .conversation
            .feature_reason(harness_api::Feature::PermissionMode)
            .is_some()
        {
            return self.server_command(
                service,
                effects,
                session,
                revision,
                "permissions",
                arguments.to_owned(),
            );
        }
        let current = self
            .conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .find(|summary| &summary.key == session)
            })
            .and_then(|summary| summary.permission_mode);
        match permission_mode_request(arguments, current) {
            PermissionModeRequest::Line(text) => {
                self.notice_info(text);
            }
            PermissionModeRequest::Set(mode) => {
                let prepared = service.coordinator_mut().prepare_session_action(
                    session,
                    runtime::SessionAction::SetPermissionMode(mode),
                )?;
                effects.session_action(
                    prepared,
                    session.clone(),
                    format!("Permission mode {}", mode.wire()),
                );
            }
        }
        Ok(())
    }

    async fn local_extension(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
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
                self.file_undo(service, effects, session, true, &arguments)?;
            }
            LocalExtension::Redo(arguments) => {
                self.file_undo(service, effects, session, false, &arguments)?;
            }
            LocalExtension::Permissions(arguments) => {
                self.permissions_command(service, effects, session, revision, &arguments)?;
            }
            LocalExtension::Btw(question) => {
                self.side_question(service, effects, session, &question)?;
            }
            LocalExtension::Import(path) => {
                self.screen.base_for_overlay();
                let mut editor = Editor::new();
                if !path.trim().is_empty() {
                    editor.insert(path.trim());
                }
                self.screen.route = Route::Export(crate::app::screen::PathEditor {
                    editor,
                    purpose: crate::app::screen::EditorPurpose::Import,
                });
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
                self.children_command(service, effects)?;
            }
            LocalExtension::Parent => {
                self.parent_command(service, effects);
            }
            LocalExtension::Attach(prefix) => {
                self.attach_command(service, effects, &prefix);
            }
            LocalExtension::Info => {
                self.info_command();
            }
            LocalExtension::Clear => self.clear_session(service, effects, session)?,
            LocalExtension::Reconnect => self.reconnect(service, effects, session)?,
            LocalExtension::Reload => self.reload(service, effects, session)?,
            LocalExtension::Restart => self.restart(service, effects, session)?,
            LocalExtension::Archive => self.session_action_command(
                service,
                effects,
                session,
                SessionMutation::Archive { archived: true },
            )?,
            LocalExtension::Unarchive => self.session_action_command(
                service,
                effects,
                session,
                SessionMutation::Archive { archived: false },
            )?,
            LocalExtension::Delete => {
                self.session_action_command(service, effects, session, SessionMutation::Delete)?
            }
            LocalExtension::Mcp => self.open_mcp(service, effects)?,
            LocalExtension::Skills => self.open_skills(service, effects)?,
        }
        self.finish_command_draft(service, session, revision, Acceptance::Accepted)
            .await
    }

    /// `/children`: switch to a child session. One child opens
    /// directly; several focus the existing agent list when it can
    /// show them, and the notice always names them so a prefix for
    /// `/attach` is at hand.
    fn children_command(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let root = self
            .conversation
            .root_session_key()
            .context("select a session first")?;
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
                self.open_child_session_with_effects(service, effects, &child)?;
            }
            count => {
                self.refresh_jobs();
                if !super::draw::agent_rows(&self.conversation).is_empty() {
                    let first_child = super::draw::agent_rows(&self.conversation)
                        .iter()
                        .position(|row| matches!(row, crate::app::draw::AgentRowData::Child { .. }))
                        .unwrap_or(0);
                    self.catalog.agent_focus = Some(first_child);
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
    fn parent_command(&mut self, service: &mut ClientService, effects: &mut Effects) {
        if self.conversation.parent.is_none() {
            self.notice_info("This session has no parent to return to.");
            return;
        }
        if let Err(error) = self.return_to_parent_with_effects(service, effects) {
            self.notice_error(error.to_string());
        }
    }

    /// `/attach <prefix>`: resume the session whose id uniquely
    /// starts with the prefix, among this server's catalog. An
    /// ambiguous prefix lists its matches; none match, nothing moves.
    fn attach_command(&mut self, service: &mut ClientService, effects: &mut Effects, prefix: &str) {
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
                if let Err(error) = self.open_with_effects(service, effects, target) {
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
        let Some(summary) = self.conversation.summary().cloned() else {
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
            .conversation
            .summary()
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
                    .conversation
                    .summary()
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
                    .conversation
                    .summary()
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
                self.catalog
                    .new_location_reads
                    .retain(|read| read.server != server || read.location.as_str() != location);
                self.catalog
                    .new_location_failed_reads
                    .retain(|read| read.server != server || read.location.as_str() != location);
                let current = self
                    .catalog
                    .new_choice_target
                    .as_ref()
                    .is_some_and(|(target, owner)| target.as_str() == location && *owner == server);
                if current {
                    Self::reset_choice_for_cleared_pin(&mut self.catalog.new_choice, cleared);
                }
                for (target, choice) in &mut self.catalog.new_choices {
                    if target.0.as_str() == location && target.1 == server {
                        Self::reset_choice_for_cleared_pin(choice, cleared);
                    }
                }
            }
            DefaultScope::User => {
                self.catalog.new_location_reads.clear();
                self.catalog.new_location_failed_reads.clear();
                Self::reset_choice_for_cleared_pin(&mut self.catalog.new_choice, cleared);
                for choice in self.catalog.new_choices.values_mut() {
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
        effects: &mut Effects,
        session: &SessionKey,
        input: String,
        text: String,
        steer: bool,
    ) -> Result<()> {
        // A steer goes into the running turn, so the deferred model waits for
        // the next ordinary message (amaretto_defer_tests.rs, the defer contract).
        if !steer {
            if let Some(model) = self.composer.pending_models.get(session).cloned() {
                return self.defer_prompt_for_model_switch(
                    service, effects, session, model, input, text, steer,
                );
            }
        }
        let (revision, attachments) = {
            let draft = self
                .composer
                .drafts
                .get(session)
                .context("draft is missing")?;
            (draft.revision, draft.attachments.clone())
        };
        let (action, draft) =
            self.build_prompt_draft(service, session, text, &attachments, steer)?;
        let prompt = PendingPrompt {
            input,
            action,
            draft,
            revision,
        };
        self.dispatch_prepared_prompt(service, effects, session, prompt)
            .await
    }

    /// Captures the prompt draft and references at Enter time, so typing
    /// while the model switch runs cannot alter what is sent.
    fn build_prompt_draft(
        &self,
        service: &ClientService,
        session: &SessionKey,
        text: String,
        attachments: &[draft_store::AdmittedAttachment],
        steer: bool,
    ) -> Result<(client_core::ComposerAction, PromptDraft)> {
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
        // Attachments the reader pasted in travel with the prompt as
        // self-contained data URIs, beside the @ references.
        let mut files = references.files;
        files.extend(
            attachments
                .iter()
                .map(draft_store::AdmittedAttachment::prompt_file),
        );
        let draft = PromptDraft {
            text,
            files,
            agents: references.agents,
            delivery: Some(action.delivery()),
            ..PromptDraft::default()
        };
        Ok((action, draft))
    }

    /// Spawns the pending model switch and keeps the captured prompt for
    /// the completion that dispatches it once the switch succeeds.
    #[expect(
        clippy::too_many_arguments,
        reason = "the captured prompt and the switch each need their own argument; a bag would hide which is which"
    )]
    fn defer_prompt_for_model_switch(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        model: ModelRef,
        input: String,
        text: String,
        steer: bool,
    ) -> Result<()> {
        let prepared = service
            .coordinator_mut()
            .prepare_switch_model(session, model.clone())?;
        let (revision, attachments) = {
            let draft = self
                .composer
                .drafts
                .get(session)
                .context("draft is missing")?;
            (draft.revision, draft.attachments.clone())
        };
        let (action, draft) =
            self.build_prompt_draft(service, session, text, &attachments, steer)?;
        let prompt = PendingPrompt {
            input,
            action,
            draft,
            revision,
        };
        let task = effects.switch_model_for_prompt(prepared, session.clone(), model, prompt);
        self.track_settling(task.id(), session, Compaction::Inactive);
        Ok(())
    }

    /// Sends one captured prompt, saving it for recovery first when
    /// storage is attached.
    pub(super) async fn dispatch_prepared_prompt(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        prompt: PendingPrompt,
    ) -> Result<()> {
        let record_text = prompt.input.clone();
        let prepared = service.coordinator_mut().prepare_prompt(
            session,
            prompt.action,
            prompt.input,
            prompt.draft,
        )?;
        let operation = prepared.operation();
        let mut submitted = None;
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
            self.dispatches
                .submit(operation, session.clone(), storage_revision);
            submitted = Some(operation);
        }
        let dispatch = prepared.dispatch();
        let task = effects.send_prompt(dispatch, prompt.revision);
        self.track_prompt_settling(task.id(), session, Compaction::Inactive, submitted);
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
        effects: &mut Effects,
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
                self.composer
                    .edit_session(service, &mut self.persistence, session, |editor| {
                        if editor.text().is_empty() {
                            false
                        } else {
                            editor.set_text(String::new());
                            true
                        }
                    });
                let target_session = session.clone();
                let settling_restore = typed.clone();
                let previous_goal = self
                    .conversation
                    .snapshot
                    .as_deref()
                    .map(|snapshot| snapshot.goal.clone())
                    .unwrap_or_default();
                let echo = crate::goal_echo::echo_text(&action, &previous_goal);
                let task = effects.goal_change(handle, target, action, target_session, typed, echo);
                self.dispatches.track(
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
        compaction: Compaction,
    ) {
        self.track_prompt_settling(task, session, compaction, None);
    }

    /// Holds a draft pending and remembers a parked submission, when the
    /// dispatch created one, so a dead task releases both.
    pub(super) fn track_prompt_settling(
        &mut self,
        task: tokio::task::Id,
        session: &SessionKey,
        compaction: Compaction,
        submitted: Option<client_core::OperationId>,
    ) {
        let compaction = compaction == Compaction::Active;
        self.dispatches.track(
            task,
            Settling {
                session: Some(session.clone()),
                kind: SettlingKind::Draft {
                    compaction,
                    submitted,
                },
            },
        );
        self.mark_pending(session);
    }

    pub(super) async fn finish_command_draft(
        &mut self,
        service: &mut ClientService,
        session: &SessionKey,
        revision: u64,
        accepted: Acceptance,
    ) -> Result<()> {
        let accepted = accepted == Acceptance::Accepted;
        let clear = self.composer.drafts.get_mut(session).is_some_and(|draft| {
            draft.pending = false;
            accepted && draft.revision == revision
        });
        if clear {
            self.composer
                .edit_session(service, &mut self.persistence, session, |editor| {
                    editor.set_text(String::new());
                    true
                });
        }
        Ok(())
    }

    pub(super) async fn finish_prompt_draft(
        &mut self,
        session: &SessionKey,
        revision: u64,
        outcome: &OperationOutcome<SubmissionOutcome>,
    ) -> Result<()> {
        let accepted = matches!(&outcome.result, Ok(SubmissionOutcome::Accepted { .. }));
        let mut attachments_cleared = false;
        let unchanged = self.composer.drafts.get_mut(session).is_some_and(|draft| {
            draft.pending = false;
            let unchanged = draft.revision == revision;
            if accepted && unchanged {
                draft.editor.set_text(String::new());
                draft.history = None;
                draft.pastes.clear();
                draft.next_paste = 1;
                attachments_cleared = !draft.attachments.is_empty();
                draft.attachments.clear();
            }
            unchanged
        });
        if attachments_cleared {
            // The next save writes the now-empty draft, which also
            // removes the cached attachment payloads it no longer needs.
            self.persistence.schedule(session.clone());
        }
        let Some(pending) = self.dispatches.take_submission(&outcome.operation) else {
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
            let record =
                draft_store::draft_record(&text, storage.next_draft_revision(), Vec::new());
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
        effects: &mut Effects,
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
        effects.interrupt(prepared, session, press);
        Ok(())
    }

    /// Stops the selected running subagent job through its qualified child
    /// session. Shell jobs are deliberately excluded: core has no per-shell kill.
    pub(super) fn stop_selected_child(
        &self,
        service: &ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let Some(job) = self.conversation.root_jobs().selected_job() else {
            return Ok(());
        };
        if !crate::jobs::can_stop_child(job) {
            return Ok(());
        }
        let Some(child_id) = job.child_session_id.as_deref() else {
            return Ok(());
        };
        let Some(parent) = self.conversation.root_session_key() else {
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
        Self::spawn_child_interrupt(service, effects, &child, &notice_session)
    }

    /// Stops the child session on view while it works, through the same
    /// child interrupt the jobs panel uses. The outcome notice goes to the
    /// child, the session the user is looking at.
    pub(super) fn stop_viewed_child(
        service: &ClientService,
        effects: &mut Effects,
        child: &SessionKey,
    ) -> Result<()> {
        Self::spawn_child_interrupt(service, effects, &child.clone(), child)
    }

    fn spawn_child_interrupt(
        service: &ClientService,
        effects: &mut Effects,
        child: &SessionKey,
        notice_session: &SessionKey,
    ) -> Result<()> {
        let access = service.coordinator().session_access(child)?;
        effects.interrupt_child(access, notice_session.clone());
        Ok(())
    }

    /// Kills one running background shell on the server.
    pub(super) fn kill_shell(
        &self,
        service: &ClientService,
        effects: &mut Effects,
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
        effects.kill_shell(handle, target, shell_id, session);
        Ok(())
    }

    pub(super) fn request_changes(
        &mut self,
        service: &ClientService,
        effects: &mut Effects,
        from: Option<identity::MessageId>,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("open a session to read its changes")?;
        if let Some(reason) = self.conversation.feature_reason(harness_api::Feature::Diff) {
            anyhow::bail!("changes are unavailable on this harness: {reason}");
        }
        let coordinator = service.coordinator();
        let target = coordinator.action_target(&session)?;
        let handle = coordinator
            .servers()
            .handle(session.server())
            .context("the session's server is detached")?
            .clone();
        let directory = service.snapshot(session.server()).and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|summary| summary.key == session)
                .map(|summary| summary.location.clone())
        });
        let vcs_supported = self
            .conversation
            .feature_reason(harness_api::Feature::VcsRead)
            .is_none();
        let ticket = self.changes.panel.begin_turn(session.clone(), from.clone());
        self.changes.open = true;
        self.changes.focused = true;
        effects.diff(handle.clone(), target, from, ticket);
        // Repository facts for the same location, when the harness reports
        // them. Each read settles on its own; one refusal never blanks the
        // diff.
        if let (Some(directory), true) = (directory, vcs_supported) {
            for request in [
                runtime::VcsReadRequest::Info,
                runtime::VcsReadRequest::Base,
                runtime::VcsReadRequest::Status,
            ] {
                effects.vcs_read(handle.clone(), directory.clone(), request, session.clone());
            }
        }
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
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::ModelSelection)
        {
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
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.route = Route::Catalog(Box::new(picker));
        Ok(())
    }

    /// Requests one older history page when the reader reaches the oldest
    /// loaded row and the server reports more. The reading anchor is preserved
    /// by the presentation layer's prepend reconciliation.
    pub(super) fn maybe_load_older(
        &mut self,
        service: &ClientService,
        effects: &mut Effects,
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
        effects: &mut Effects,
    ) -> Result<()> {
        if self.conversation.loading_older {
            return Ok(());
        }
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        let access = service.coordinator().session_access(&session)?;
        self.conversation.loading_older = true;
        let task = effects.load_older(access, session);
        self.dispatches.track(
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
        effects: &mut Effects,
        delta: isize,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::AgentSelection)
        {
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
        effects.switch_agent(prepared, session);
        Ok(())
    }

    /// Cycles the open session's permission mode.
    ///
    /// A harness that advertises `PermissionPolicySet` takes the typed
    /// session action: Alt+M advances the approval policy and Alt+Shift+M
    /// the sandbox policy, and the change applies from the next turn.
    /// Otherwise the daemon-owned `/permissions cycle` command advances
    /// and reports the mode, and this side never invents the next value.
    /// The policy is re-read after the command dispatch so the footer
    /// shows the harness-reported result.
    pub(super) fn cycle_permissions(
        &self,
        service: &mut ClientService,
        effects: &mut Effects,
        half: PolicyHalf,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        let snapshot = service
            .snapshot(session.server())
            .context("waiting for the server snapshot")?;
        if snapshot
            .capabilities
            .state(harness_api::Feature::PermissionPolicySet)
            .reason()
            .is_none()
        {
            return self.set_permission_policy(service, effects, &session, &snapshot, half);
        }
        // Gate on the reported command catalog: a loaded catalog with
        // no `permissions` command means this harness cannot answer
        // the cycle through its own command.
        let commands = snapshot
            .catalog_for(&session)
            .and_then(|catalog| catalog.commands.loaded());
        if !crate::help::permissions_cycle_offered(commands) {
            // The neutral permission-mode action can still advance it when
            // the harness reports one; otherwise refuse before dispatching
            // anything.
            if snapshot
                .capabilities
                .state(harness_api::Feature::PermissionMode)
                .reason()
                .is_none()
            {
                let current = snapshot
                    .sessions
                    .iter()
                    .find(|summary| summary.key == session)
                    .and_then(|summary| summary.permission_mode);
                let Some(mode) = current.and_then(next_permission_mode) else {
                    anyhow::bail!("the current permission mode is unknown; it cannot be cycled");
                };
                let prepared = service.coordinator_mut().prepare_session_action(
                    &session,
                    runtime::SessionAction::SetPermissionMode(mode),
                )?;
                effects.session_action(
                    prepared,
                    session.clone(),
                    format!("Permission mode {}", mode.wire()),
                );
                return Ok(());
            }
            anyhow::bail!("the selected harness does not offer permission cycling");
        }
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
        effects.permission_cycle(prepared, handle, location, session);
        Ok(())
    }

    /// Requests the next approval or sandbox policy for a session whose
    /// harness applies typed policy changes. The reported policy is the
    /// starting point: an unknown or missing half refuses instead of
    /// guessing a permissive value.
    fn set_permission_policy(
        &self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        snapshot: &runtime::ServerSnapshot,
        half: PolicyHalf,
    ) -> Result<()> {
        let current = self
            .permissions
            .pending
            .as_ref()
            .filter(|(pending, _)| pending == session)
            .map(|(_, policy)| *policy)
            .or_else(|| self.permission_policy_now())
            .or_else(|| {
                snapshot
                    .sessions
                    .iter()
                    .find(|summary| &summary.key == session)
                    .and_then(|summary| summary.permission_policy)
            })
            .context("this session has not reported a permission policy yet")?;
        let next = if half == PolicyHalf::Sandbox {
            harness_api::PermissionPolicy::new(
                current.approval,
                next_sandbox(current.sandbox)
                    .context("the reported sandbox policy is unknown; it cannot be cycled")?,
            )
        } else {
            harness_api::PermissionPolicy::new(
                next_approval(current.approval)
                    .context("the reported approval policy is unknown; it cannot be cycled")?,
                current.sandbox,
            )
        };
        let prepared = service
            .coordinator_mut()
            .prepare_session_action(session, runtime::SessionAction::SetPermissionPolicy(next))?;
        effects.set_permission_policy(prepared, session.clone(), next);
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
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::ModelSelection)
        {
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

    /// `/clear`: opens a new session in the same directory with the settings
    /// the client can apply at creation.
    ///
    /// The old session is never deleted or emptied: its transcript stays on
    /// the server and in the overview. Model, agent and, where the harness
    /// takes one, the permission policy are copied. A reported permission
    /// mode is not a creation setting, so the completion tells the reader how
    /// to set it again instead of guessing.
    fn clear_session(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
    ) -> Result<()> {
        anyhow::ensure!(
            self.catalog.pending_fork.is_none(),
            "another session is still landing; try again in a moment"
        );
        let snapshot = service
            .snapshot(session.server())
            .context("waiting for the server snapshot")?;
        let summary = snapshot
            .sessions
            .iter()
            .find(|summary| &summary.key == session)
            .context("the open session is not in the server snapshot")?;
        let location = LocationKey::try_new(summary.location.clone())
            .context("this session has no usable directory")?;
        let model = summary
            .pending_model
            .clone()
            .or_else(|| summary.model.clone());
        let agent = summary
            .pending_agent
            .clone()
            .or_else(|| summary.agent.clone());
        // OpenCode refuses a policy at creation, so it is offered only to a
        // harness that advertises the typed policy action.
        let accepts_policy = snapshot
            .capabilities
            .state(harness_api::Feature::PermissionPolicySet)
            .reason()
            .is_none();
        let mut prepared = service
            .coordinator_mut()
            .prepare_create_session(session.server(), location, model, None)?
            .with_agent(agent);
        if accepts_policy {
            prepared = prepared.with_permission_policy(summary.permission_policy);
        }
        let follow = CreateFollow {
            purpose: CreatePurpose::Clear,
            permission: summary.permission_mode,
        };
        let intent = prepared.navigation_intent().clone();
        self.dispatches.set_creating(true);
        let task = effects.create_session(prepared.dispatch(), intent, None, follow);
        self.dispatches.track(
            task.id(),
            Settling {
                session: None,
                kind: SettlingKind::Creating,
            },
        );
        Ok(())
    }

    /// `/reconnect`: replaces this session's server connection under the same
    /// identity. Cached state, drafts and the storage namespace stay.
    fn reconnect(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
    ) -> Result<()> {
        let connector = service
            .connector(session.server())
            .context("this server has no connector to reconnect with")?;
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
            .context("the server is not attached")?;
        effects.reconnect(handle, connector, session.clone());
        Ok(())
    }

    /// `/reload`: asks this session's server to re-read its configuration.
    /// A successful reload reconciles sessions, the active conversation,
    /// interactions and catalogs; a refusal or an unknown outcome is
    /// reported as such and never as success.
    fn reload(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
    ) -> Result<()> {
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
            .context("the server is not attached")?;
        effects.reload_service(handle, session.clone());
        Ok(())
    }

    /// `/restart`: restarts the service behind this session's server.
    /// OpenCode's server is external, so the runtime refuses with the
    /// owner-naming reason; a service this client owns restarts the same
    /// way. `/reconnect` stays separate: it replaces the connection under
    /// the same server identity instead.
    fn restart(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
    ) -> Result<()> {
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
            .context("the server is not attached")?;
        effects.restart_service(handle, session.clone());
        Ok(())
    }

    /// Dispatches a `/fork` or `/rename` for the open session.
    fn mutate(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        mutation: SessionMutation,
    ) -> Result<()> {
        let (feature, action) = match &mutation {
            SessionMutation::Fork { .. } => (harness_api::Feature::Fork, "fork"),
            SessionMutation::Rename { .. }
            | SessionMutation::Archive { .. }
            | SessionMutation::Delete => (harness_api::Feature::SessionEditing, "session editing"),
            SessionMutation::Move { .. } => (harness_api::Feature::SessionEditing, "move"),
        };
        if let Some(reason) = self.conversation.feature_reason(feature) {
            anyhow::bail!("{action} is unavailable on this harness: {reason}");
        }
        let prepared = service
            .coordinator_mut()
            .prepare_session_mutation(session, mutation.clone())?;
        let intent = prepared.navigation_intent().cloned();
        effects.mutation(prepared, intent, mutation);
        Ok(())
    }

    /// `/archive`, `/unarchive` and `/delete`: delete asks once more, naming the
    /// session, and the confirmation dispatches through the binding captured
    /// when it was asked, so a changed session is refused, not retargeted.
    fn session_action_command(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        mutation: SessionMutation,
    ) -> Result<()> {
        let confirmed = self.pending_session_action.take().filter(|pending| {
            pending.session == *session && same_mutation(&pending.mutation, &mutation)
        });
        if let Some(pending) = confirmed {
            let prepared = service
                .coordinator_mut()
                .prepare_captured_session_mutation(pending.captured, mutation.clone())?;
            let intent = prepared.navigation_intent().cloned();
            effects.mutation(prepared, intent, mutation);
            return Ok(());
        }
        match mutation {
            SessionMutation::Delete => {
                let captured = service.coordinator().capture_session_action(session)?;
                let title = self
                    .conversation
                    .summary()
                    .map_or_else(String::new, |summary| info_field(&summary.title));
                self.pending_session_action = Some(PendingSessionAction {
                    session: session.clone(),
                    mutation: SessionMutation::Delete,
                    captured,
                });
                let title = if title.trim().is_empty() {
                    "Untitled"
                } else {
                    title.as_str()
                };
                self.notice_info(format!(
                    "Delete session {} (\"{title}\")? Run /delete again to confirm.",
                    session.session().as_str()
                ));
                Ok(())
            }
            other => self.mutate(service, effects, session, other),
        }
    }

    /// Records a model choice for the next message instead of switching the
    /// session now. Choosing the session's current model drops the change.
    pub(super) fn defer_model(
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

    pub(super) fn drive_new_location(&mut self, service: &ClientService, effects: &mut Effects) {
        // Failed catalog slots in the snapshot this drive inherited.
        // The sync below replaces that snapshot, so capture the scopes
        // worth retrying on re-entry before it runs.
        let failed_reads: Vec<NewLocationRead> = self
            .catalog
            .new_location_reads
            .iter()
            .filter(|read| {
                self.catalog.new_snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.server == read.server
                        && Self::catalog_slot_failed(snapshot, &read.location)
                })
            })
            .cloned()
            .collect();
        self.catalog
            .sync_new_location(&mut self.overview, &self.screen, service);
        let choosing = self.screen.choosing_new();
        let target_now = self.catalog.new_target(&self.overview);
        // Re-entering the flow (or switching its target) is the retry
        // point for a failed catalog slot: the runtime skips only Loaded
        // slots, so a fresh read is allowed there. Staying in the flow
        // keeps the one-read-per-scope dedupe instead of retrying every
        // tick while the server keeps failing.
        let entered = (choosing && !self.catalog.was_choosing_new)
            || (choosing && target_now != self.catalog.last_new_target);
        self.catalog.was_choosing_new = choosing;
        self.catalog.last_new_target = target_now.clone();
        if !choosing {
            return;
        }
        let (Some((location, server)), Some(snapshot)) = (target_now, &self.catalog.new_snapshot)
        else {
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
                self.catalog.new_location_reads.remove(read);
            }
            // A failed defaults read (error or timeout) retries here
            // too, not only when its catalog slot reports Failed.
            self.catalog.new_location_failed_reads.retain(|read| {
                read.server != scope.server
                    || read.location != scope.location
                    || read.epoch != scope.epoch
            });
        }
        if !self.catalog.new_location_reads.insert(scope.clone()) {
            return;
        }
        self.catalog
            .new_location_reads
            .retain(|read| read.server != scope.server || read.epoch == scope.epoch);
        let request = service.request_location_catalogs(scope.server, scope.location.clone());
        let default =
            service.request_default_model(scope.server, scope.location.as_str().to_owned());
        let storage = self.persistence.storage.clone();
        let pin_location = scope.location.as_str().to_owned();
        effects.new_location_read(request, default, storage, scope, pin_location);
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
        drop(
            storage
                .update_preference(
                    client_core::model_choice::RECENT_MODELS_KEY.to_owned(),
                    move |stored| recents.merge_into_stored(stored.as_deref()),
                )
                .await,
        )
    }

    /// Handles a click on a visible footer segment. The hit map is rebuilt
    /// every frame after width degradation, so a truncated-away action has no
    /// rectangle and cannot be activated.
    pub(super) fn footer_click(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        action: crate::footer::FooterAction,
    ) -> Result<()> {
        if matches!(self.screen.route, Route::Overview) {
            return match action {
                crate::footer::FooterAction::AgentPicker => self.catalog.open_new_catalog(
                    &mut self.screen,
                    &self.overview,
                    CatalogKind::Agent,
                ),
                crate::footer::FooterAction::ModelPicker => self.catalog.open_new_catalog(
                    &mut self.screen,
                    &self.overview,
                    CatalogKind::Model,
                ),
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
            crate::footer::FooterAction::Jobs => self.open_jobs(service, effects),
        }
        Ok(())
    }

    /// Whether the jobs panel may be shown for the visible harness.
    pub(super) fn jobs_supported(&self) -> bool {
        self.conversation.snapshot.is_some()
            && self
                .conversation
                .feature_reason(harness_api::Feature::Jobs)
                .is_none()
    }

    /// Opens the jobs panel, or explains in one line why it is hidden.
    /// A harness that advertises no jobs gets no panel and no fake
    /// empty list behind F12 or the footer.
    pub(super) fn open_jobs(&mut self, service: &ClientService, effects: &mut Effects) {
        if self.conversation.snapshot.is_none() {
            return;
        }
        if let Some(reason) = self.conversation.feature_reason(harness_api::Feature::Jobs) {
            self.notice_error(format!("Jobs are not available on this harness · {reason}"));
            return;
        }
        self.refresh_jobs();
        self.screen.base_for_overlay();
        self.screen.route = Route::Jobs;
        self.read_shells(service, effects);
    }

    /// Reads the location's shell list for the jobs overlay, when the harness
    /// reports it. An unsupported harness keeps its reason on the overlay
    /// instead of an empty list pretending to be authoritative.
    fn read_shells(&mut self, service: &ClientService, effects: &mut Effects) {
        let Some(session) = self.conversation.session.clone() else {
            return;
        };
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::ShellInventory)
        {
            self.conversation
                .jobs
                .set_inventory_unavailable(reason.to_owned());
            return;
        }
        let directory = self.conversation.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|summary| summary.key == session)
                .map(|summary| summary.location.clone())
        });
        let Some(directory) = directory else {
            return;
        };
        let Some(handle) = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
        else {
            return;
        };
        effects.list_shells(handle, directory, session);
    }

    /// Reads one shell's authoritative record when its detail opens.
    pub(super) fn read_shell(
        &mut self,
        service: &ClientService,
        effects: &mut Effects,
        job: &runtime::JobInfo,
    ) -> Result<()> {
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::ShellInventory)
        {
            self.notice_info(format!(
                "Shell details are not available on this harness · {reason}"
            ));
            return Ok(());
        }
        let Some(shell_id) = job.shell_id.clone() else {
            return Ok(());
        };
        let Some(directory) = self.conversation.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|summary| summary.key == session)
                .map(|summary| summary.location.clone())
        }) else {
            return Ok(());
        };
        let Some(handle) = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
        else {
            return Ok(());
        };
        effects.read_shell(handle, directory, shell_id, session);
        Ok(())
    }

    /// Opens the request inbox (F4, `/requests`), or explains in one
    /// line why it is hidden on a harness without interactions. A
    /// foreground permission or question dialog is unaffected: this
    /// gates only the picker the reader opens.
    pub(super) fn open_requests(&mut self) {
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::Interactions)
        {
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
            self.screen.base_for_overlay();
            self.screen.route = Route::Requests;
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
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.route = Route::Catalog(Box::new(picker));
        Ok(())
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
        let read = self
            .permissions
            .policy
            .as_ref()
            .filter(|view| &view.session == session)
            .and_then(|view| match &view.result {
                Ok(policy) => Some(*policy),
                Err(_) => None,
            });
        // The session summary carries the policy its harness reported when
        // it opened the thread, so the footer shows it before an explicit
        // read (and after a failed one).
        read.or_else(|| {
            self.conversation
                .snapshot
                .as_ref()?
                .sessions
                .iter()
                .find(|summary| &summary.key == session)?
                .permission_policy
        })
    }

    /// The permission mode the open session reports, for a harness that names
    /// modes. A policy would blur two modes that differ only in who judges.
    #[must_use]
    pub(super) fn permission_mode_now(&self) -> Option<harness_api::PermissionMode> {
        let session = self.conversation.session.as_ref()?;
        self.conversation
            .snapshot
            .as_ref()?
            .sessions
            .iter()
            .find(|summary| &summary.key == session)?
            .permission_mode
    }

    /// Aggregate activity, only while it describes the open session.
    #[must_use]
    pub(super) fn stats_now(&self) -> Option<&Result<harness_api::SessionStats, String>> {
        let session = self.conversation.session.as_ref()?;
        self.conversation
            .stats
            .as_ref()
            .filter(|view| &view.session == session)
            .map(|view| &view.result)
    }

    /// The account usage windows, only while they describe the open session.
    #[must_use]
    pub(super) fn usage_limits_now(&self) -> Option<&Result<harness_api::UsageReport, String>> {
        let session = self.conversation.session.as_ref()?;
        self.conversation
            .usage_limits
            .as_ref()
            .filter(|view| &view.session == session)
            .map(|view| &view.result)
    }

    /// `/mcp`: opens the MCP overlay over the conversation and asks for the
    /// location's catalogs when they were never read.
    pub(super) fn open_mcp(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        self.mcp.reset();
        self.notice.clear();
        self.screen.base_for_overlay();
        self.screen.route = Route::Mcp;
        self.request_management_catalogs(service, effects, &session)
    }

    /// `/skills`: opens the skills overlay over the conversation and asks for
    /// the location's catalogs when they were never read.
    pub(super) fn open_skills(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        self.skills.reset();
        self.notice.clear();
        self.screen.base_for_overlay();
        self.screen.route = Route::Skills;
        self.request_management_catalogs(service, effects, &session)
    }

    /// Reads the location's catalogs in the background when an overlay needs
    /// one that was never read. Already loaded slots are not read again.
    fn request_management_catalogs(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
    ) -> Result<()> {
        let Some(snapshot) = service.snapshot(session.server()) else {
            return Ok(());
        };
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == *session)
        else {
            return Ok(());
        };
        let location = identity::LocationKey::try_new(summary.location.clone())
            .context("the session location is not a valid location key")?;
        let unread = snapshot
            .catalog_for_location(&location)
            .is_none_or(|catalog| {
                matches!(catalog.mcp_servers.status, runtime::CatalogStatus::Unloaded)
                    || matches!(catalog.skills.status, runtime::CatalogStatus::Unloaded)
            });
        if !unread {
            return Ok(());
        }
        let read = service.request_location_catalogs(session.server(), location)?;
        effects.location_catalogs(read, session.clone());
        Ok(())
    }

    /// Refreshes the form the overlay is answering, by identity, so a field
    /// the snapshot has not carried yet appears. The live form events remain
    /// authoritative: a failed read changes nothing, and one refresh is sent
    /// per form identity.
    pub(super) fn refresh_open_form(&mut self, service: &ClientService, effects: &mut Effects) {
        let Route::Question(question) = &self.screen.route else {
            self.permissions.refreshed_form = None;
            return;
        };
        let Some(key) = question.form_key() else {
            return;
        };
        if self.permissions.refreshed_form.as_ref() == Some(&key) {
            return;
        }
        if self
            .conversation
            .feature_reason(harness_api::Feature::FormGet)
            .is_some()
        {
            return;
        }
        let Some(session) = self.conversation.session.clone() else {
            return;
        };
        let Some(handle) = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
        else {
            return;
        };
        self.permissions.refreshed_form = Some(key.clone());
        effects.form_get(handle, key, session);
    }

    /// Opens the status overlay and reads the harness's own permission policy
    /// for the conversation's location. Reading never changes the policy.
    pub(super) fn open_status(
        &mut self,
        service: &ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.status_scroll = 0;
        self.screen.route = Route::Status;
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
        if snapshot
            .capabilities
            .state(harness_api::Feature::PermissionRules)
            .reason()
            .is_none()
        {
            effects.permission_rules(handle.clone(), location.clone(), session.clone());
        }
        effects.permission_policy(handle, location, session);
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
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.route = Route::Review(Box::default());
        Ok(true)
    }

    pub(super) fn open_usage(
        &mut self,
        service: &ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("open a session to read usage")?;
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.route = Route::Usage;
        self.conversation.usage_limits = None;
        self.conversation.stats = None;
        let summary = self.conversation.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|summary| summary.key == session)
        });
        let location = summary.map(|summary| summary.location.clone());
        let project = summary.map(|summary| summary.project_id.clone());
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned();
        let Some(location) = location else {
            self.conversation.usage_limits = Some(super::UsageLimitView {
                session: session.clone(),
                result: Err("the session is not in the snapshot".to_owned()),
            });
            self.conversation.stats = Some(super::StatsView {
                session,
                result: Err("the session is not in the snapshot".to_owned()),
            });
            return Ok(());
        };
        // Account usage windows and aggregate activity are two reads with
        // two capabilities; one being unsupported never hides the other.
        match self
            .conversation
            .feature_reason(harness_api::Feature::UsageLimits)
        {
            Some(reason) => {
                self.conversation.usage_limits = Some(super::UsageLimitView {
                    session: session.clone(),
                    result: Err(reason.to_owned()),
                });
            }
            None => match &handle {
                Some(handle) => {
                    effects.usage_limits(handle.clone(), location, session.clone());
                }
                None => {
                    self.conversation.usage_limits = Some(super::UsageLimitView {
                        session: session.clone(),
                        result: Err("the harness is not attached".to_owned()),
                    });
                }
            },
        }
        match self
            .conversation
            .feature_reason(harness_api::Feature::SessionStats)
        {
            Some(reason) => {
                self.conversation.stats = Some(super::StatsView {
                    session,
                    result: Err(reason.to_owned()),
                });
            }
            None => match handle {
                Some(handle) => {
                    effects.session_stats(
                        handle,
                        harness_api::StatsQuery {
                            project,
                            ..harness_api::StatsQuery::default()
                        },
                        session,
                    );
                }
                None => {
                    self.conversation.stats = Some(super::StatsView {
                        session,
                        result: Err("the harness is not attached".to_owned()),
                    });
                }
            },
        }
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
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.route = Route::History(Box::new(HistoryView::new(entries, title)));
        Ok(())
    }

    pub(super) fn open_rewind(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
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
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.route = Route::Rewind(Box::new(view));
        start_rewind_preview(&mut self.screen, &mut self.dispatches, service, effects)?;
        Ok(())
    }

    /// Parks a created session for the refresh path to open, so a
    /// listing that lands a moment after the create cannot fail the open.
    pub(super) fn park_created(
        &mut self,
        session: SessionKey,
        purpose: CreatePurpose,
        permission: Option<harness_api::PermissionMode>,
    ) {
        self.catalog.pending_fork = Some(super::PendingForkLanding {
            session,
            checks: 0,
            purpose,
            permission,
        });
    }

    pub(super) fn park_forked(&mut self, session: SessionKey) {
        self.catalog.pending_fork = Some(super::PendingForkLanding {
            session,
            checks: 0,
            purpose: CreatePurpose::New,
            permission: None,
        });
    }

    /// Lands a parked fork from the refresh path, once the server
    /// snapshot lists it, or gives up after the bounded wait and
    /// tries the open anyway, as the old inline poll did.
    pub(super) fn land_pending_fork(&mut self, service: &mut ClientService) {
        let Some(mut pending) = self.catalog.pending_fork.take() else {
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
                self.catalog.pending_fork = Some(pending);
            }
            ForkLanding::Land | ForkLanding::GiveUp => {
                let session = pending.session;
                if let Err(error) = self.open_queued(service, session.clone()) {
                    self.notice_error(error.to_string());
                } else {
                    match pending.purpose {
                        CreatePurpose::New => {
                            self.notice_info("Forked into a new session");
                        }
                        CreatePurpose::Clear => {
                            let text = match pending.permission {
                                Some(mode) => format!(
                                    "Started a new session · the previous one is kept · set the permission mode again with /permissions {}",
                                    mode.wire()
                                ),
                                None => {
                                    "Started a new session · the previous one is kept".to_owned()
                                }
                            };
                            self.notice_info(text);
                        }
                    }
                }
            }
        }
    }

    /// `/criteria [criterion; criterion]`
    fn criteria_command(
        &mut self,
        _service: &mut ClientService,
        effects: &mut Effects,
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
        effects: &mut Effects,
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

    fn request_plan_read(&mut self, effects: &mut Effects, session: &SessionKey, notice: Notice) {
        self.screen.overlay_base = Some(super::OverlayBase::Conversation);
        self.screen.route = Route::Plan(Box::new(PlanView::new(
            PlanState::Loading,
            self.conversation
                .summary()
                .map_or_else(String::new, |summary| summary.title.clone()),
        )));
        let Some(storage) = self.persistence.storage.clone() else {
            if let Route::Plan(view) = &mut self.screen.route {
                view.set_state(PlanState::Missing);
            }
            return;
        };
        effects.plan_load(storage, session.clone(), notice);
    }

    fn request_plan_save(
        &mut self,
        effects: &mut Effects,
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
        effects.plan_save(storage, session, project, edit, done);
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

    pub(super) async fn land_created(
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
            if let Err(error) = self.open_queued(service, session.clone()) {
                self.notice_error(error.to_string());
            } else {
                self.screen.fresh = false;
                if let Some(draft) = draft {
                    match self
                        .stage_initial_prompt(
                            service,
                            session.clone(),
                            intent.epoch,
                            draft.text,
                            if draft.literal {
                                Interpretation::Literal
                            } else {
                                Interpretation::Parsed
                            },
                        )
                        .await
                    {
                        Ok(()) => {
                            if self.catalog.new_choice_target.as_ref() == Some(&draft.target)
                                && self.overview.revision == draft.revision
                            {
                                self.overview.editor = Editor::new();
                                self.overview.literal = false;
                            }
                            self.overview.focused = false;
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
        let Some(mut pending) = self.catalog.pending_unknown_create.take() else {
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
                    self.catalog.pending_unknown_create = Some(pending);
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
}

pub(super) fn start_rewind_preview(
    screen: &mut Screen,
    dispatches: &mut Dispatches,
    service: &ClientService,
    effects: &mut Effects,
) -> Result<()> {
    // Dispatch against the picker's session, as Stage does: the open
    // conversation is not proof the picker still reviews it.
    let session = {
        let Route::Rewind(view) = &screen.route else {
            return Ok(());
        };
        view.review().session().clone()
    };
    let Route::Rewind(view) = &mut screen.route else {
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
    let settling_session = session.clone();
    let settling_ticket = ticket.clone();
    let task = effects.rewind_preview(handle, target, ticket);
    dispatches.track(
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

pub(super) fn dispatch_rewind_commit(
    screen: &mut Screen,
    dispatches: &mut Dispatches,
    service: &mut ClientService,
    effects: &mut Effects,
    options: Option<harness_api::RewindOptions>,
) -> Result<()> {
    let staged = {
        let Route::Rewind(view) = &screen.route else {
            return Ok(());
        };
        view.staged().cloned()
    };
    let Some(boundary) = staged else {
        return Ok(());
    };
    let session = {
        let Route::Rewind(view) = &screen.route else {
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
    if let Route::Rewind(view) = &mut screen.route {
        view.set_status(
            "Committing the staged revert…".to_owned(),
            Some(boundary.clone()),
        );
        view.begin_commit();
    }
    let settling_session = session.clone();
    let task = effects.revert(
        prepared.dispatch(),
        session,
        super::RevertStep::Commit(boundary),
    );
    dispatches.track(
        task.id(),
        Settling {
            session: Some(settling_session),
            kind: SettlingKind::RewindCommit,
        },
    );
    Ok(())
}

/// Applies one edit to whatever plan document is newest on disk. The flag
/// says a CAS conflict forced a retry on top of a newer change. A plain
/// retry is not a merge: wholesale edits replace, they do not combine.
pub(super) async fn save_plan_document(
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
pub(super) fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// How long one new-location defaults read may wait on the server.
pub(super) const NEW_LOCATION_READ_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);

/// Bounds one new-location read await. A timeout is an ordinary read
/// failure: the completion records it and a later re-entry retries,
/// instead of the scope staying wedged on a Loading slot forever.
pub(super) async fn bounded_read<T>(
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

/// Whether a revert is staged on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Staging {
    Staged,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "production always passes Staged; NotStaged is exercised by the tests"
        )
    )]
    NotStaged,
}

/// Whether the staged revert was prepared successfully.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Preparation {
    Prepared,
    Unprepared,
}

/// Whether Esc may close the rewind picker after a cancel. A staged
/// revert whose clear could not be prepared keeps the picker open.
pub(super) fn esc_clear_should_close(staged: Staging, prepared_ok: Preparation) -> bool {
    let prepared_ok = prepared_ok == Preparation::Prepared;
    let staged = staged == Staging::Staged;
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

/// Whether a pinned model may be applied. An unloaded catalog cannot
/// prove a pin invalid, so it never drops one; creation re-checks the
/// model against the loaded catalog before dispatch.
pub(super) fn pin_applies(
    model: &harness_api::ModelRef,
    models: Option<&[harness_api::ModelInfo]>,
) -> bool {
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

pub(super) fn switch_notice(result: OperationOutcome<Result<(), String>>) -> Notice {
    match result.result {
        Ok(Ok(())) => Notice::info("Selection applied".to_owned()),
        Ok(Err(reason)) => Notice::error(reason),
        Err(error) => Notice::error(error.to_string()),
    }
}

/// The next approval policy in the cycle, or `None` for a value this
/// build does not interpret: an unknown policy is never replaced by a
/// guessed permissive one.
const fn next_approval(policy: harness_api::ApprovalPolicy) -> Option<harness_api::ApprovalPolicy> {
    use harness_api::ApprovalPolicy;
    Some(match policy {
        ApprovalPolicy::Untrusted => ApprovalPolicy::OnRequest,
        ApprovalPolicy::OnRequest => ApprovalPolicy::Never,
        ApprovalPolicy::Never => ApprovalPolicy::Untrusted,
        _ => return None,
    })
}

/// The next sandbox policy in the cycle, or `None` for an unknown one.
const fn next_sandbox(policy: harness_api::SandboxPolicy) -> Option<harness_api::SandboxPolicy> {
    use harness_api::SandboxPolicy;
    Some(match policy {
        SandboxPolicy::ReadOnly => SandboxPolicy::WorkspaceWrite,
        SandboxPolicy::WorkspaceWrite => SandboxPolicy::DangerFullAccess,
        SandboxPolicy::DangerFullAccess => SandboxPolicy::ReadOnly,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    use super::super::effects::handle::decode_pending_model;
    use super::super::effects::handle::encode_pending_model;
    use super::super::effects::handle::pending_model_key;
    use super::accept_already_applied;
    use super::bounded_read;
    use super::effective_project;
    use super::esc_clear_should_close;
    use super::fork_landing_step;
    use super::newest_user_message_from;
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
            level: None,
            background: None,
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
            diffs: Vec::new(),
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
        assert!(!esc_clear_should_close(
            super::Staging::Staged,
            super::Preparation::Unprepared
        ));
        assert!(esc_clear_should_close(
            super::Staging::Staged,
            super::Preparation::Prepared
        ));
        assert!(esc_clear_should_close(
            super::Staging::NotStaged,
            super::Preparation::Unprepared
        ));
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

#[cfg(test)]
mod file_undo_tests {
    use super::file_undo_label;
    use super::file_undo_step;
    use super::FileUndoStep;

    #[test]
    fn undo_and_redo_parse_into_typed_actions() {
        assert_eq!(
            file_undo_step(true, "", None),
            FileUndoStep::Dispatch(runtime::SessionAction::UndoFileChanges { turns: 1 })
        );
        assert_eq!(
            file_undo_step(true, "3", None),
            FileUndoStep::Dispatch(runtime::SessionAction::UndoFileChanges { turns: 3 })
        );
        assert_eq!(
            file_undo_step(false, "", None),
            FileUndoStep::Dispatch(runtime::SessionAction::RedoFileChanges)
        );
    }

    #[test]
    fn malformed_arguments_get_the_usage_line() {
        assert_eq!(
            file_undo_step(true, "soon", None),
            FileUndoStep::Line("Usage: /undo [count]".to_owned())
        );
        assert_eq!(
            file_undo_step(false, "now", None),
            FileUndoStep::Line("Usage: /redo".to_owned())
        );
    }

    #[test]
    fn the_capability_reason_is_shown_for_a_valid_request() {
        let step = file_undo_step(true, "", Some("the server has no checkpoints"));
        let FileUndoStep::Line(text) = step else {
            panic!("an unsupported harness must not dispatch");
        };
        assert!(text.contains("not available"), "{text}");
        assert!(text.contains("the server has no checkpoints"), "{text}");
    }

    #[test]
    fn labels_say_what_was_asked() {
        assert_eq!(
            file_undo_label(&runtime::SessionAction::UndoFileChanges { turns: 1 }),
            "Undo 1 turn"
        );
        assert_eq!(
            file_undo_label(&runtime::SessionAction::UndoFileChanges { turns: 4 }),
            "Undo 4 turns"
        );
        assert_eq!(
            file_undo_label(&runtime::SessionAction::RedoFileChanges),
            "Redo"
        );
    }
}

#[cfg(test)]
mod permission_mode_tests {
    use harness_api::PermissionMode;

    use super::next_permission_mode;
    use super::permission_mode_request;
    use super::PermissionModeRequest;

    #[test]
    fn a_bare_command_reports_the_reported_mode_and_never_guesses() {
        assert_eq!(
            permission_mode_request("", Some(PermissionMode::Ask)),
            PermissionModeRequest::Line("Permission mode · ask".to_owned())
        );
        let unreported = permission_mode_request("", None);
        let PermissionModeRequest::Line(text) = unreported else {
            panic!("no mode is reported, so nothing is set");
        };
        assert!(text.contains("not reported"), "{text}");
    }

    #[test]
    fn a_mode_word_sets_exactly_that_mode() {
        for mode in PermissionMode::ALL {
            assert_eq!(
                permission_mode_request(mode.wire(), None),
                PermissionModeRequest::Set(mode)
            );
        }
        assert_eq!(
            permission_mode_request("  auto ", Some(PermissionMode::Ask)),
            PermissionModeRequest::Set(PermissionMode::Auto)
        );
    }

    #[test]
    fn cycle_advances_from_the_reported_mode_and_wraps() {
        assert_eq!(
            permission_mode_request("cycle", Some(PermissionMode::Ask)),
            PermissionModeRequest::Set(PermissionMode::Auto)
        );
        assert_eq!(
            permission_mode_request("cycle", Some(PermissionMode::Always)),
            PermissionModeRequest::Set(PermissionMode::Ask)
        );
        let unknown = permission_mode_request("cycle", None);
        let PermissionModeRequest::Line(text) = unknown else {
            panic!("an unknown mode is not cycled");
        };
        assert!(text.contains("unknown"), "{text}");
    }

    #[test]
    fn an_unnamed_word_gets_the_usage_line() {
        assert_eq!(
            permission_mode_request("sometimes", None),
            PermissionModeRequest::Line(
                "Usage: /permissions [ask|auto|readonly|always|cycle]".to_owned()
            )
        );
    }

    #[test]
    fn every_mode_has_a_next_and_cycling_never_turns_questions_off() {
        for mode in PermissionMode::ALL {
            let next = next_permission_mode(mode).expect("every mode has a next");
            assert_ne!(next, mode);
            assert_ne!(next, PermissionMode::Always);
        }
        assert_eq!(
            next_permission_mode(PermissionMode::Readonly),
            Some(PermissionMode::Ask),
            "the cycle wraps"
        );
    }
}

#[cfg(test)]
mod side_question_tests {
    use super::side_question_step;
    use super::SideQuestionStep;

    #[test]
    fn an_empty_question_asks_for_one() {
        let step = side_question_step("   ", None);
        let SideQuestionStep::Line(text) = step else {
            panic!("nothing is asked without a question");
        };
        assert!(text.contains("/btw"), "{text}");
        assert!(text.contains("transient"), "{text}");
    }

    #[test]
    fn an_unsupported_harness_names_its_reason() {
        let step = side_question_step("why?", Some("no generate route"));
        let SideQuestionStep::Line(text) = step else {
            panic!("an unsupported harness is not asked");
        };
        assert!(text.contains("not available"), "{text}");
        assert!(text.contains("no generate route"), "{text}");
    }

    #[test]
    fn a_question_is_trimmed_and_asked() {
        assert_eq!(
            side_question_step("  what is two plus two?  ", None),
            SideQuestionStep::Ask("what is two plus two?".to_owned())
        );
    }

    #[tokio::test]
    async fn a_side_question_dispatches_through_the_typed_action() {
        use client_core::ServerLocality;
        use fake_opencode::server::FakeConfig;
        use fake_opencode::FakeServer;
        use identity::ServerId;
        use identity::SessionId;
        use identity::SessionKey;
        use profiles::ServerEndpoint;
        use profiles::TransportSecurity;
        use storage_redb::StorageConfig;
        use tempfile::tempdir;

        use crate::app::shell::app::Completion;
        use crate::app::shell::effects::Effects;
        use crate::service::ClientService;

        let config = FakeConfig {
            sessions: vec![serde_json::json!({
                "id": "ses_side",
                "projectID": "prj_shared",
                "agent": "build",
                "model": {"id": "model", "providerID": "provider"},
                "cost": 0.0,
                "tokens": {
                    "input": 0, "output": 0, "reasoning": 0,
                    "cache": {"read": 0, "write": 0}
                },
                "time": {"created": 1.0, "updated": 2.0},
                "title": "Side",
                "location": {"directory": "/work"},
                "outcome": "succeeded"
            })],
            ..FakeConfig::default()
        };
        let fake = FakeServer::start(config).await.expect("fake server");
        let directory = tempdir().expect("temporary directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("service");
        let server = ServerId::new();
        service
            .register_server(
                server,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("endpoint"),
                None,
                None,
                ServerLocality::Local,
            )
            .expect("register the fake server");
        let session = SessionKey::new(server, SessionId::try_new("ses_side").expect("session id"));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if snapshot.status == runtime::ConnectionStatus::Ready
                    && snapshot
                        .sessions
                        .iter()
                        .any(|summary| summary.key == session)
                {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the session in the snapshot"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let prepared = service
            .coordinator_mut()
            .prepare_side_question(&session, "what is two plus two?")
            .expect("the session is ready");
        let mut effects = Effects::new();
        effects.side_question(prepared, session);
        let completion = effects
            .join_next()
            .await
            .expect("task")
            .expect("completion");
        let Completion::SideQuestion { result, .. } = completion else {
            panic!("expected a side question completion");
        };
        let Ok(runtime::SideQuestionOutcome::Answered { text, .. }) = result.result else {
            panic!("expected an answer, got {:?}", result.result);
        };
        assert!(text.contains("what is two plus two?"), "{text}");
        assert_eq!(fake.state().lock().await.generate_requests, 1);
        fake.shutdown();
    }
}
