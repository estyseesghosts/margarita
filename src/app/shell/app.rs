//! The `App` type and its inherent methods, moved verbatim from `shell.rs`.

use super::activity;
use super::catalog;
use super::changes;
use super::compaction;
use super::composer;
use super::connection;
use super::conversation;
use super::dispatches;
use super::effects::handle::LocalCompletion;
use super::exit;
use super::mcp;
use super::notice;
use super::open::prepare_open;
use super::open::OpenPlan;
use super::operations::Compaction;
use super::operations::Interpretation;
use super::operations::PendingSessionAction;
use super::overlay;
use super::overview;
use super::permissions;
use super::persist::Flush;
use super::persistence;
use super::queue;
use super::screen;
use super::screen::Route;
use super::skills;
use super::update;
use super::update::permissions::open_request;
use super::Settling;
use super::SettlingKind;
use crate::app::shell::effects::Effects;
use crate::app::shell::operations::Steering;
use crate::editor::Editor;
use crate::service::ClientService;
use anyhow::Context;
use anyhow::Result;
use client_core::draft_recovery::ComposerCapture;
use client_core::draft_recovery::StoredComposer;
use client_core::DiffTicket;
use client_core::OperationOutcome;
use conversation::ParentConversation;
use crossterm::cursor::Hide;
use crossterm::event::Event;
use crossterm::event::KeyEventKind;
use crossterm::event::MouseButton;
use crossterm::event::MouseEventKind;
use crossterm::terminal::BeginSynchronizedUpdate;
use crossterm::terminal::EndSynchronizedUpdate;
use harness_api::ModelRef;
use harness_api::PermissionReply;
use identity::LocationKey;
use identity::MessageId;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use notice::Notice;
use permissions::PendingInterrupt;
use runtime::supervisor::ChildWatching;
use runtime::CommandOutcome;
use runtime::CreateSessionOutcome;
use runtime::DiffOutcome;
use runtime::FormView;
use runtime::InteractionReplyOutcome;
use runtime::JobsState;
use runtime::PermissionView;
use runtime::ServerSnapshot;
use runtime::SessionActivity;
use runtime::SubmissionOutcome;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

pub(super) enum Completion {
    Prompt {
        result: Box<OperationOutcome<SubmissionOutcome>>,
        revision: u64,
    },
    Created {
        result: OperationOutcome<CreateSessionOutcome>,
        intent: client_core::NavigationIntent,
        draft: Option<NewDraft>,
        follow: CreateFollow,
    },
    Command {
        result: OperationOutcome<CommandOutcome>,
        revision: u64,
    },
    Compaction {
        result: OperationOutcome<CommandOutcome>,
        revision: u64,
        /// The session this completion was tracked under, so a result
        /// carrying no session still releases its request guard.
        session: SessionKey,
    },
    NewLocationRead {
        scope: NewLocationRead,
        result: Result<NewLocationDefaults>,
    },
    Diff {
        ticket: DiffTicket,
        outcome: DiffOutcome,
    },
    /// A session import document settled. The runtime owns reading it.
    Imported {
        session: SessionKey,
        result: Result<runtime::SessionMutationOutcome, runtime::RuntimeError>,
    },
    Queue {
        session: SessionKey,
        text: Notice,
        /// A cancelled prompt's text, to put back in the composer.
        recalled: Option<String>,
    },
    Interaction {
        session: SessionKey,
        /// The form this reply answered, when it was a session-owned form.
        /// A permission reply and a location form carry none.
        form: Option<interactions::FormKey>,
        result: OperationOutcome<InteractionReplyOutcome>,
    },
    /// One form read by identity settled for the open question.
    FormGet {
        session: SessionKey,
        key: interactions::FormKey,
        result: Result<harness_api::FormInfo, String>,
    },
    Notice {
        session: Option<SessionKey>,
        text: Notice,
    },
    /// An agent-switch command finished. The typed command stays in the
    /// composer until this says whether the switch succeeded.
    AgentSwitch {
        session: SessionKey,
        revision: u64,
        text: Notice,
        succeeded: bool,
    },
    /// A `/goal` change finished. A change that did not succeed puts the typed
    /// command back in the composer that was cleared when it was sent.
    GoalChange {
        session: SessionKey,
        text: Notice,
        restore: Option<String>,
        /// The transcript confirmation for a change the server accepted.
        echo: Option<String>,
    },
    /// An Esc/Ctrl+C interrupt dispatch finished. Ok means
    /// only that the daemon accepted the request: no notice
    /// is shown until a snapshot confirms the turn actually
    /// ended interrupted (see note_pending_interrupts).
    /// Err carries the failure text for an error notice.
    Interrupt {
        session: SessionKey,
        /// Identity of the press that spawned this dispatch; only
        /// that press's pending entry may be settled by its failure.
        press: u64,
        result: Result<(), String>,
    },
    /// A read receipt settled. Receipts paint nothing; the session
    /// family logs only an outcome that is not routine.
    MarkViewed {
        session: SessionKey,
        result: OperationOutcome<runtime::MarkViewedOutcome>,
    },
    /// An MCP mutation finished; the overlay settles on it.
    McpMutation {
        session: SessionKey,
        action: mcp::McpAction,
        result: Result<(), String>,
    },
    /// A location's MCP resources finished reading for one server's view.
    McpResources {
        session: SessionKey,
        server: String,
        result: Result<harness_api::McpResourceCatalog, String>,
    },
    /// A bounded skill file read finished.
    SkillFile {
        session: SessionKey,
        read: skills::SkillRead,
        result: Result<String, String>,
    },
    /// A skill activation finished.
    SkillActivated {
        session: SessionKey,
        name: String,
        result: Result<(), String>,
    },
    /// A skill configuration write finished.
    SkillConfigured {
        session: SessionKey,
        action: skills::SkillConfigAction,
        outcome: Result<runtime::SkillWriteOutcome, runtime::RuntimeError>,
    },
    /// Server files for an `@reference` query. The session names the
    /// request's owner: results resolved against another session's
    /// server or directory are dropped, never accepted here.
    MentionFiles {
        session: SessionKey,
        query: String,
        result: Result<Vec<harness_api::FsEntry>, String>,
    },
    /// A persisted pending-model save finished.
    PendingModelSaved {
        session: SessionKey,
        result: Result<(), String>,
    },
    /// A persisted pending-model load finished. An Err distinguishes a
    /// failed (or corrupt) read from a session with no stored choice.
    PendingModelLoaded {
        session: SessionKey,
        result: Result<Option<ModelRef>, String>,
    },
    /// A debounced draft save finished.
    DraftSaved {
        session: SessionKey,
        result: Result<(), String>,
    },
    /// A session open finished its subscription and storage reads.
    Opened {
        session: SessionKey,
        detail: Option<tokio::sync::watch::Receiver<Arc<runtime::SessionViewSnapshot>>>,
        /// Why the detail subscription failed, when it did. Carried
        /// instead of swallowed so a session never opens silently
        /// with a dead detail stream.
        detail_error: Option<String>,
        stored: Result<StoredComposer, String>,
        captured: ComposerCapture,
        awaiting: Vec<u64>,
    },
    OlderLoaded {
        session: SessionKey,
        text: Notice,
    },
    /// A session mutation finished.
    Mutation {
        result: OperationOutcome<runtime::SessionMutationOutcome>,
        intent: Option<client_core::NavigationIntent>,
        action: client_core::SessionMutation,
    },
    /// A local criteria/plan document read or edit finished.
    Plan {
        session: SessionKey,
        state: crate::plan::PlanState,
        notice: Notice,
    },
    /// A read-only rewind preview finished.
    RewindPreview {
        ticket: DiffTicket,
        result: Result<Vec<harness_api::FileDiff>, String>,
    },
    /// A staged rewind step finished.
    Revert {
        session: SessionKey,
        step: RevertStep,
        result: OperationOutcome<runtime::RevertOutcome>,
    },
    /// Removing conversation turns finished.
    HistoryRevert {
        session: SessionKey,
        result: Result<runtime::SessionMutationOutcome, String>,
    },
    /// The harness-reported permission rules for the open location.
    PermissionRules {
        session: SessionKey,
        result: Result<harness_api::PermissionRuleset, String>,
    },
    /// The harness-reported permission policy for the open location.
    PermissionPolicy {
        session: SessionKey,
        location: String,
        result: Result<harness_api::PermissionPolicy, String>,
    },
    /// A permission-mode cycle dispatch and the policy read that follows it.
    PermissionCycle {
        session: SessionKey,
        location: String,
        dispatch: Result<(), String>,
        policy: Result<harness_api::PermissionPolicy, String>,
    },
    /// A typed permission-policy change and the policy it requested.
    PermissionSet {
        session: SessionKey,
        policy: harness_api::PermissionPolicy,
        result: Result<(), String>,
    },
    /// A transient side question settled.
    SideQuestion {
        session: SessionKey,
        result: OperationOutcome<runtime::SideQuestionOutcome>,
    },
    /// A typed session change (file undo or redo, permission mode) and
    /// the label its notice names.
    SessionAction {
        session: SessionKey,
        label: String,
        result: OperationOutcome<Result<(), String>>,
    },
    /// The location's authoritative shell list settled.
    ShellInventory {
        session: SessionKey,
        result: Result<Vec<harness_api::ShellRecord>, String>,
    },
    /// One shell's authoritative record settled.
    ShellRecord {
        session: SessionKey,
        shell_id: String,
        result: Result<harness_api::ShellRecord, String>,
    },
    /// One repository read settled for the changes panel.
    VcsRead {
        session: SessionKey,
        request: runtime::VcsReadRequest,
        result: Result<runtime::VcsReadOutcome, String>,
    },
    /// Aggregate activity for the /usage overlay settled.
    SessionStats {
        session: SessionKey,
        result: Result<harness_api::SessionStats, String>,
    },
    /// The account usage windows for the open session.
    UsageLimits {
        session: SessionKey,
        result: Result<harness_api::UsageReport, String>,
    },
}

/// The prompt captured when Enter was pressed with a pending model
/// choice, waiting for the switch to succeed before it is sent.
pub(super) struct PendingPrompt {
    pub(super) input: String,
    pub(super) action: client_core::ComposerAction,
    pub(super) draft: harness_api::PromptDraft,
    pub(super) revision: u64,
}

/// Background work the shell queues when it has no effects handle at hand;
/// the event loop drains the queue at the top of each iteration.
pub(super) enum ShellEffect {
    Open(Box<OpenPlan>),
    WatchChildren {
        handle: Option<runtime::ServerHandle>,
        root: SessionKey,
        watching: ChildWatching,
    },
    ListChildren {
        handle: runtime::ServerHandle,
        root: SessionKey,
    },
}

/// One reply a permission request accepts, as a selectable row.
#[derive(Clone, Debug)]
pub(crate) struct PermissionChoice {
    pub(crate) reply: PermissionReply,
    pub(crate) label: String,
    pub(crate) key: char,
}

/// Builds the choices a request accepts, in Once/Always/Reject order.
pub(super) fn permission_choices(
    request: &harness_api::PermissionRequest,
) -> Vec<PermissionChoice> {
    let mut choices = Vec::new();
    for reply in [
        PermissionReply::Once,
        PermissionReply::Always,
        PermissionReply::ApproveAuto,
        PermissionReply::ApproveAsk,
        PermissionReply::Reject,
    ] {
        if !request.decisions.contains(&reply) {
            continue;
        }
        let (label, key) = match reply {
            PermissionReply::Once => ("Yes".to_owned(), 'y'),
            PermissionReply::Always => {
                let mut label = "Yes, and don't ask again".to_owned();
                if !request.save.is_empty() {
                    label.push_str(" for: ");
                    label.push_str(&request.save.join(", "));
                }
                (label, 'a')
            }
            PermissionReply::ApproveAuto => (
                "Yes, approve and build with automatic permissions".to_owned(),
                'u',
            ),
            PermissionReply::ApproveAsk => (
                "Yes, approve and build, asking before changes".to_owned(),
                'k',
            ),
            PermissionReply::Reject => ("No".to_owned(), 'n'),
        };
        choices.push(PermissionChoice { reply, label, key });
    }
    choices
}

/// The permission route's view state: the request, its choices, the
/// selected choice and the body scroll offset.
pub(crate) struct PermissionScreen {
    pub(crate) view: PermissionView,
    pub(crate) choices: Vec<PermissionChoice>,
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
}

impl PermissionScreen {
    pub(super) fn new(view: PermissionView) -> Self {
        let choices = permission_choices(&view.request);
        Self {
            view,
            choices,
            selected: 0,
            scroll: 0,
        }
    }
}

/// One location's last-read permission policy, for the status overlay.
pub(crate) struct PolicyView {
    pub(crate) session: SessionKey,
    pub(crate) location: String,
    pub(crate) result: Result<harness_api::PermissionPolicy, String>,
}

/// One location's last-read permission rules, for the status overlay.
pub(crate) struct RulesView {
    pub(crate) session: SessionKey,
    pub(crate) result: Result<harness_api::PermissionRuleset, String>,
}

/// One authoritative account usage-window read for the open session.
#[derive(Debug)]
pub(crate) struct UsageLimitView {
    pub(crate) session: SessionKey,
    pub(crate) result: Result<harness_api::UsageReport, String>,
}

/// One aggregate activity read for the /usage overlay.
#[derive(Debug)]
pub(crate) struct StatsView {
    pub(crate) session: SessionKey,
    pub(crate) result: Result<harness_api::SessionStats, String>,
}

/// Which staged-rewind request a completion answers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RevertStep {
    Stage(MessageId),
    Commit(MessageId),
    Clear,
}

/// Pastes longer than this are shown as a placeholder in the composer.
pub(super) const PASTE_COLLAPSE_CHARS: usize = 10_000;

/// Formats a char count with thousands separators (`48,213`).
pub(super) fn grouped_count(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// Replaces each `[Pasted text #N · M chars]` placeholder in `text` with
/// its stored paste. A placeholder whose number is not in the map (typed by
/// hand) stays as typed.
pub(super) fn expand_pastes(text: &str, pastes: &BTreeMap<u32, String>) -> String {
    if pastes.is_empty() || !text.contains("[Pasted text #") {
        return text.to_owned();
    }
    let mut expanded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[Pasted text #") {
        let after = &rest[start + "[Pasted text #".len()..];
        let number_end = after.find(|ch: char| !ch.is_ascii_digit());
        let Some(number_end) = number_end.filter(|end| *end > 0) else {
            // A malformed fragment (no digits) is literal text: emit it
            // and keep scanning, so a later real paste still expands.
            let fragment_end = start + "[Pasted text #".len();
            expanded.push_str(&rest[..fragment_end]);
            rest = &rest[fragment_end..];
            continue;
        };
        let tail = &after[number_end..];
        let close = tail.find(']');
        let reopened = tail.find("[Pasted text #");
        let Some(close) = close.filter(|close| reopened.is_none_or(|next| *close < next)) else {
            // Digits but no closing bracket of its own: literal text
            // through the digits, then keep scanning for a real paste.
            let fragment_end = start + "[Pasted text #".len() + number_end;
            expanded.push_str(&rest[..fragment_end]);
            rest = &rest[fragment_end..];
            continue;
        };
        let placeholder_end = start + "[Pasted text #".len() + number_end + close + 1;
        let number: u32 = after[..number_end].parse().unwrap_or(0);
        expanded.push_str(&rest[..start]);
        match pastes.get(&number) {
            Some(stored) => expanded.push_str(stored),
            None => expanded.push_str(&rest[start..placeholder_end]),
        }
        rest = &rest[placeholder_end..];
    }
    expanded.push_str(rest);
    expanded
}

/// The placeholder shown for a collapsed paste.
pub(super) fn paste_placeholder(number: u32, chars: usize) -> String {
    format!("[Pasted text #{number} · {} chars]", grouped_count(chars))
}

#[derive(Default)]
pub(crate) struct Draft {
    pub(in super::super) editor: Editor,
    /// Admitted, unsent attachments; the draft store persists their
    /// payloads and keeps only descriptors in the record.
    pub(in super::super) attachments: Vec<crate::draft_store::AdmittedAttachment>,
    /// Large pasted texts shown in the composer as a placeholder.
    pub(in super::super) pastes: BTreeMap<u32, String>,
    pub(in super::super) next_paste: u32,
    /// Local correlation counter for completion handling.
    pub(in super::super) revision: u64,
    /// Storage revision of the last persisted draft.
    pub(in super::super) storage_revision: u64,
    pub(in super::super) pending: bool,
    pub(in super::super) history: Option<client_core::PromptHistory>,
}

/// What a creation carries past its dispatch, for the completion.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CreateFollow {
    /// The command that asked for the session.
    pub(super) purpose: CreatePurpose,
    /// A permission mode the source reported. Creation cannot carry it, so
    /// the completion tells the reader how to set it again.
    pub(super) permission: Option<harness_api::PermissionMode>,
}

/// Which command asked for a new session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum CreatePurpose {
    /// A new session from the overview.
    #[default]
    New,
    /// `/clear`: a new session beside the open one.
    Clear,
}

pub(super) struct NewDraft {
    pub(super) target: (LocationKey, ServerId),
    pub(super) text: String,
    pub(super) revision: u64,
    pub(super) literal: bool,
}

/// A forked session waiting for the refreshed listing to name it.
/// Parked instead of polled inline: each refresh checks the listing
/// again and lands (or gives up) when it can.
pub(crate) struct PendingForkLanding {
    pub(super) session: SessionKey,
    pub(super) checks: u8,
    /// Which command asked for the landing, so its notice is right.
    pub(super) purpose: CreatePurpose,
    /// A permission mode the source reported. Creation cannot copy it, so
    /// a successful `/clear` landing names how to set it again.
    pub(super) permission: Option<harness_api::PermissionMode>,
}

/// Sessions already listed at `location` in `snapshot`, for the
/// Unknown-outcome create baseline. `None` (no snapshot for the
/// server) is an error, never an empty baseline: an empty guess
/// would let any pre-existing session at the location pass for the
/// newly created one.
pub(super) fn create_baseline_from(
    snapshot: Option<&ServerSnapshot>,
    location: &LocationKey,
) -> Result<BTreeSet<SessionKey>> {
    let snapshot = snapshot.context("The selected server is not ready")?;
    Ok(snapshot
        .sessions
        .iter()
        .filter(|summary| summary.location == location.as_str())
        .map(|summary| summary.key.clone())
        .collect())
}

/// An Unknown creation outcome whose reconciled session listing has
/// not landed yet. Parked instead of guessed at: each refresh checks
/// the listing again and lands (or gives up) when it can.
pub(crate) struct PendingUnknownCreate {
    pub(super) baseline: BTreeSet<SessionKey>,
    pub(super) intent: client_core::NavigationIntent,
    pub(super) location: LocationKey,
    pub(super) reason: String,
    pub(super) sessions_revision: u64,
    pub(super) listings_without_candidate: u8,
}

pub(crate) struct InitialPrompt {
    pub(super) session: SessionKey,
    pub(super) epoch: identity::ConnectionEpoch,
    pub(super) revision: u64,
    pub(super) literal: bool,
}

pub(crate) struct WelcomeCache {
    pub(super) key: (String, String, usize),
    pub(super) lines: std::sync::Arc<[ratatui::text::Line<'static>]>,
}

/// How long a dispatched interrupt may wait for a snapshot to confirm
/// its outcome before the press expires unconfirmed. Confirmation is a
/// snapshot away in practice; half a minute only guards a wedged turn.
pub(super) const PENDING_INTERRUPT_TIMEOUT: Duration = Duration::from_secs(30);

/// Clickable agent-list target (C3-04).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AgentTarget {
    Main,
    Child(identity::SessionId),
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct NewLocationRead {
    pub(super) server: ServerId,
    pub(super) location: LocationKey,
    pub(super) epoch: identity::ConnectionEpoch,
}

/// Server default and shared pin values read for one blank-session target.
pub(super) struct NewLocationDefaults {
    pub(super) server_default: Option<ModelRef>,
    pub(super) project_pin: Option<client_core::SessionPreference>,
    pub(super) application_pin: Option<client_core::SessionPreference>,
}

pub(crate) struct App {
    pub(super) composer: composer::Composer,
    pub(super) changes: changes::Changes,
    pub(super) connection: connection::Connection,
    pub(super) catalog: catalog::Catalog,
    pub(super) overview: overview::Overview,
    pub(super) screen: screen::Screen,
    pub(super) conversation: conversation::Conversation,
    pub(super) persistence: persistence::Persistence,
    pub(super) permissions: permissions::Permissions,
    pub(super) activity: activity::Activity,
    /// In-flight dispatches and what each one holds pending.
    pub(super) dispatches: dispatches::Dispatches,
    pub(super) queue: queue::Queue,
    pub(super) mcp: mcp::Mcp,
    pub(super) skills: skills::Skills,
    /// The session action waiting for its second command, if any.
    pub(super) pending_session_action: Option<PendingSessionAction>,
    pub(super) notice: Notice,
    /// The newest failure per background session, shown when that session is
    /// opened again.
    pub(super) pending_notices: BTreeMap<SessionKey, Notice>,
    /// The first idle Ctrl+C arms exit; only a second press quits.
    pub(super) exit: exit::Exit,
    /// Background work queued for the event loop to spawn.
    pending_effects: Vec<ShellEffect>,
    /// Monotonic identity of the newest session open choice.
    open_generation: Arc<AtomicU64>,
    /// Roots with a child-watch request in flight.
    child_watch_in_flight: BTreeSet<SessionKey>,
    /// Roots with a child-listing request in flight.
    child_listing_in_flight: BTreeSet<SessionKey>,
}

pub(super) fn arc_ptr_eq<T: ?Sized>(left: &Arc<T>, right: &Arc<T>) -> bool {
    Arc::ptr_eq(left, right)
}

pub(super) fn arc_opt_ptr_eq<T: ?Sized>(left: Option<&Arc<T>>, right: Option<&Arc<T>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

/// Whether a new snapshot carries anything the transcript view re-reads:
/// its row revisions, its connection generation, or the history bounds the
/// view shows. Applying an unchanged conversation is cheap, so the gate
/// errs toward applying.
pub(super) fn transcript_inputs_changed(
    previous: Option<&ServerSnapshot>,
    next: Option<&ServerSnapshot>,
) -> bool {
    match (previous, next) {
        (Some(previous), Some(next)) => {
            previous.transcript_revision != next.transcript_revision
                || previous.shell_output_revision != next.shell_output_revision
                || previous.epoch != next.epoch
                || previous
                    .active
                    .as_ref()
                    .map(|active| active.older_available)
                    != next.active.as_ref().map(|active| active.older_available)
        }
        (None, None) => false,
        _ => true,
    }
}

/// Whether two snapshots differ in any field the draw path paints.
/// `server_now_ms` and `publication_revision` move on every publish
/// without changing a cell, so they are excluded; everything else that
/// reaches the screen (revisions, catalogues, jobs, notices inputs)
/// counts. Arc fields compare by identity: a republished allocation is
/// conservatively a change, a cloned Arc is not.
pub(super) fn snapshot_painted_changed(
    previous: Option<&Arc<ServerSnapshot>>,
    next: Option<&Arc<ServerSnapshot>>,
) -> bool {
    let (Some(previous), Some(next)) = (previous, next) else {
        return previous.is_some() != next.is_some();
    };
    previous.epoch != next.epoch
        || previous.status != next.status
        || previous.version != next.version
        || previous.last_error != next.last_error
        || previous.transcript_revision != next.transcript_revision
        || previous.sessions_revision != next.sessions_revision
        || previous.resources_revision != next.resources_revision
        || previous.interactions_revision != next.interactions_revision
        || previous.inbox_revision != next.inbox_revision
        || previous.catalog_revision != next.catalog_revision
        || previous.shell_output_revision != next.shell_output_revision
        || previous.connection_revision != next.connection_revision
        || !arc_ptr_eq(&previous.sessions, &next.sessions)
        || !arc_ptr_eq(&previous.resources, &next.resources)
        || !arc_ptr_eq(&previous.models, &next.models)
        || !arc_ptr_eq(&previous.agents, &next.agents)
        || !arc_ptr_eq(&previous.commands, &next.commands)
        || !arc_ptr_eq(&previous.mcp_servers, &next.mcp_servers)
        || !arc_ptr_eq(&previous.location_catalogs, &next.location_catalogs)
        || !arc_ptr_eq(&previous.inbox, &next.inbox)
        || !arc_ptr_eq(&previous.permissions, &next.permissions)
        || !arc_ptr_eq(&previous.forms, &next.forms)
        || !arc_ptr_eq(&previous.location_forms, &next.location_forms)
        || !arc_ptr_eq(&previous.shell_outputs, &next.shell_outputs)
        || !arc_ptr_eq(&previous.diagnostics, &next.diagnostics)
        || !arc_opt_ptr_eq(previous.active.as_ref(), next.active.as_ref())
        || !arc_opt_ptr_eq(previous.turn_work.as_ref(), next.turn_work.as_ref())
        || previous.queue != next.queue
        || previous.revert_phase != next.revert_phase
        || previous.jobs != next.jobs
        || previous.goal != next.goal
        || previous.live_revision != next.live_revision
        || !arc_opt_ptr_eq(previous.live.as_ref(), next.live.as_ref())
        || previous.compaction != next.compaction
        || previous.capabilities != next.capabilities
        || previous.prompt_policy != next.prompt_policy
        || previous.child_activity != next.child_activity
}

/// Whether a terminal event can change what is painted. Pointer motion
/// alone must not redraw (any-motion tracking would burn CPU on every
/// move); presses, drags, wheel, keys, resizes and pastes do.
pub(super) fn event_needs_draw(event: &Event) -> bool {
    match event {
        Event::Mouse(mouse) => mouse.kind != MouseEventKind::Moved,
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::FocusGained => true,
        Event::FocusLost => false,
        _ => true,
    }
}

/// Applies a child-watch disable outcome: success clears the recorded
/// root and lets the caller proceed; failure keeps the old root recorded
/// (and logs), so the next refresh retries the disable. Returns whether
/// the caller may proceed.
pub(super) fn settle_child_watch_disable(
    watched_root: &mut Option<SessionKey>,
    old_root: &SessionKey,
    result: Result<(), String>,
) -> bool {
    match result {
        Ok(()) => {
            if watched_root.as_ref() == Some(old_root) {
                *watched_root = None;
            }
            true
        }
        Err(error) => {
            crate::log::append(&format!(
                "disabling child watch for {old_root:?} failed: {error}"
            ));
            false
        }
    }
}

/// Selects the launch server for navigation-intent capture. A failure
/// (the server is not attached) is logged and shown instead of being
/// swallowed: a silently unselected launch degrades later create and
/// fork landings to misleading draft-kept notices.
pub(super) fn select_launch_server(app: &mut App, service: &mut ClientService, server: ServerId) {
    if let Err(error) = service.coordinator_mut().select_server(server) {
        crate::log::append(&format!("launch server selection failed: {error}"));
        app.notice_error(format!(
            "Could not select the launch server · {error} (details in margarita.log)"
        ));
    }
}

/// `strings.notices.session.exitHint('Ctrl+C')`.
pub(super) const EXIT_HINT: &str = "Press Ctrl+C again to exit · sessions keep running";

/// An idle gap shorter than this between agent steps is the same turn.
pub(super) const TURN_IDLE_GRACE: Duration = Duration::from_secs(3);
/// The throbber keeps a named activity at least this long, so a burst of
/// short calls reads as one steady status instead of flickering wording.
/// The activity the throbber is currently naming.
#[derive(Clone, Copy, Debug)]

/// What one Ctrl+C press did.
pub(super) enum CtrlC {
    /// The press interrupted, cleared or armed; the program keeps running.
    Handled,
    /// The second idle press: leave the program.
    Exit,
}

/// Paints one frame inside a synchronized update (DEC mode 2026), so the
/// terminal presents the whole frame at once instead of showing the cells
/// ratatui rewrites mid-frame. Terminals without the mode ignore it.
pub(super) fn draw<B>(terminal: &mut ratatui::Terminal<B>, app: &mut App) -> Result<()>
where
    B: ratatui::backend::Backend + std::io::Write,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    // The terminal cursor stays hidden: some terminals show it travelling
    // over every rewritten cell (the throbber repaints each frame) and
    // blink it on every redraw. The prompt cursor is painted as a cell.
    // Through the terminal backend itself (one stdout owner, per
    // docs/ratatui.md section 4.2), never a fresh stdout handle.
    {
        let backend = terminal.backend_mut();
        crossterm::queue!(backend, BeginSynchronizedUpdate, Hide)?;
    }
    app.composer.soft_cursor = None;
    let drawn = terminal
        .draw(|frame| {
            app.render(frame);
            if let Some(at) = app.composer.soft_cursor {
                if let Some(cell) = frame.buffer_mut().cell_mut(at) {
                    cell.modifier.insert(ratatui::style::Modifier::REVERSED);
                }
            }
            if let Some(selection) = &app.conversation.selection {
                selection.highlight(frame.buffer_mut());
            }
            // C1-02: downsample once per frame on the buffer (256-colour
            // terminals and tmux without Tc/RGB, or NO_COLOR). Symbols are
            // untouched, so the last_frame read-back for copy still works.
            if margarita_ui::theme::color_mode() != margarita_ui::theme::ColorMode::Rgb {
                let area = frame.buffer_mut().area;
                for y in area.top()..area.bottom() {
                    for x in area.left()..area.right() {
                        if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                            cell.fg = margarita_ui::theme::downsample(cell.fg);
                            cell.bg = margarita_ui::theme::downsample(cell.bg);
                            cell.underline_color =
                                margarita_ui::theme::downsample(cell.underline_color);
                        }
                    }
                }
            }
        })
        .map(|frame| {
            // The full-buffer clone only happens while a selection exists
            // to read back from it; a mouse-down frame recaptures it, so
            // dragging and copy stay correct without cloning every frame.
            app.conversation
                .selection
                .is_some()
                .then(|| frame.buffer.clone())
        });
    {
        let backend = terminal.backend_mut();
        crossterm::execute!(backend, EndSynchronizedUpdate)?;
    }
    let captured = drawn?;
    app.connection.changes_covering =
        app.changes.open && app.conversation.transcript_area.is_empty();
    // Selected text is read back from exactly what was painted.
    app.conversation.last_frame = captured;
    Ok(())
}

/// Maps a wheel event to the row direction used by `TranscriptView::scroll`.
/// Positive rows move toward older content, matching `PageUp`.
pub(super) fn wheel_rows(kind: MouseEventKind) -> Option<i64> {
    match kind {
        MouseEventKind::ScrollUp => Some(3),
        MouseEventKind::ScrollDown => Some(-3),
        _ => None,
    }
}

impl App {
    pub(super) fn new(
        initial: Option<&SessionKey>,
        storage: Option<storage_redb::StorageHandle>,
    ) -> Self {
        let fresh = initial.is_none();
        Self {
            activity: activity::Activity::new(),
            permissions: permissions::Permissions::new(),
            persistence: persistence::Persistence::new(storage),
            conversation: conversation::Conversation::new(),
            screen: screen::Screen::new(fresh),
            overview: overview::Overview::new(fresh),
            catalog: catalog::Catalog::new(),
            connection: connection::Connection::new(),
            changes: changes::Changes::new(),
            composer: composer::Composer::new(),
            dispatches: dispatches::Dispatches::new(),
            queue: queue::Queue::new(),
            mcp: mcp::Mcp::new(),
            skills: skills::Skills::new(),
            pending_session_action: None,
            notice: Notice::default(),
            pending_notices: BTreeMap::new(),
            exit: exit::Exit::new(),
            pending_effects: Vec::new(),
            open_generation: Arc::new(AtomicU64::new(0)),
            child_watch_in_flight: BTreeSet::new(),
            child_listing_in_flight: BTreeSet::new(),
        }
    }

    pub(super) fn drain_pending_effects(&mut self, effects: &mut Effects) {
        for effect in std::mem::take(&mut self.pending_effects) {
            match effect {
                ShellEffect::Open(plan) => self.spawn_open_plan(*plan, effects),
                ShellEffect::WatchChildren {
                    handle,
                    root,
                    watching,
                } => {
                    let task = effects.watch_children(handle, root.clone(), watching);
                    self.dispatches.track(
                        task.id(),
                        Settling {
                            session: Some(root),
                            kind: SettlingKind::ChildWatch,
                        },
                    );
                }
                ShellEffect::ListChildren { handle, root } => {
                    let task = effects.list_children(handle, root.clone());
                    self.dispatches.track(
                        task.id(),
                        Settling {
                            session: Some(root),
                            kind: SettlingKind::ChildListing,
                        },
                    );
                }
            }
        }
    }

    fn spawn_open_plan(&mut self, plan: OpenPlan, effects: &mut Effects) {
        if plan.flush_due {
            crate::app::shell::persist::flush_due(
                &mut self.persistence,
                &mut self.composer,
                effects,
                Flush::Due,
            );
        }
        if plan.load_model {
            crate::app::shell::persist::schedule_pending_model_load(
                &self.persistence,
                &mut self.composer,
                effects,
                &plan.task.session,
            );
        }
        if let Some((prepared, session)) = plan.mark_view {
            effects.mark_view(prepared, session);
        }
        let session = plan.task.session.clone();
        let task = effects.open_session(plan.task);
        self.dispatches.track(
            task.id(),
            Settling {
                session: Some(session),
                kind: SettlingKind::Opening,
            },
        );
    }

    /// Switches the screen to `session` and returns the background work left to
    /// do, showing what failed there while another session was open.
    fn plan_open(&mut self, service: &mut ClientService, session: SessionKey) -> Result<OpenPlan> {
        let opened = session.clone();
        let generation = self.open_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let plan = prepare_open(
            &mut self.conversation,
            &mut self.composer,
            &mut self.persistence,
            &mut self.dispatches,
            &mut self.activity,
            &mut self.permissions,
            &mut self.catalog,
            &mut self.screen,
            &mut self.notice,
            &mut self.changes,
            service,
            session,
            generation,
            self.open_generation.clone(),
        )?;
        if let Some(notice) = self.pending_notices.remove(&opened) {
            self.notice = notice;
        }
        Ok(plan)
    }

    /// Begins an open and spawns its background work into `effects`.
    pub(super) fn open_with_effects(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: SessionKey,
    ) -> Result<()> {
        let plan = self.plan_open(service, session)?;
        self.spawn_open_plan(plan, effects);
        Ok(())
    }

    /// Begins an open and queues its background work for the event loop.
    pub(super) fn open_queued(
        &mut self,
        service: &mut ClientService,
        session: SessionKey,
    ) -> Result<()> {
        let plan = self.plan_open(service, session)?;
        self.pending_effects.push(ShellEffect::Open(Box::new(plan)));
        Ok(())
    }

    pub(super) async fn complete_local(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        completion: LocalCompletion,
    ) {
        match completion {
            LocalCompletion::ChildWatch {
                root,
                watching,
                result,
            } => self.complete_child_watch(&root, watching, result),
            LocalCompletion::ChildListing { root, result } => {
                self.complete_child_listing(&root, result);
            }
            LocalCompletion::ModelSwitched {
                session,
                model,
                result,
                prompt,
            } => match result {
                Ok(()) => {
                    self.composer.pending_models.remove(&session);
                    self.composer.pending_model_saves.insert(session.clone());
                    if let Some(storage) = self.persistence.storage.clone() {
                        effects.remember_model(storage, session.server(), model);
                    }
                    if let Err(error) = self
                        .dispatch_prepared_prompt(service, effects, &session, prompt)
                        .await
                    {
                        if let Some(draft) = self.composer.drafts.get_mut(&session) {
                            draft.pending = false;
                        }
                        self.deliver_session_notice(&session, Notice::error(error.to_string()));
                    }
                }
                Err(reason) => {
                    if let Some(draft) = self.composer.drafts.get_mut(&session) {
                        draft.pending = false;
                    }
                    self.deliver_session_notice(
                        &session,
                        Notice::error(format!("Model change failed · {reason}")),
                    );
                }
            },
        }
    }

    pub(super) async fn refresh(&mut self, service: &mut ClientService, server: ServerId) {
        #[cfg(test)]
        {
            self.activity.counters.refreshes = self.activity.counters.refreshes.saturating_add(1);
        }
        let overview_changed = service.coordinator_mut().refresh_overview();
        for snapshot in service.coordinator().servers().snapshots() {
            self.overview
                .view
                .note_server_now(snapshot.server, snapshot.server_now_ms);
        }
        if overview_changed {
            self.overview.view.sync(service.coordinator().overview());
        }
        let display_server = self
            .conversation
            .session
            .as_ref()
            .map_or(server, SessionKey::server);
        let next = service.snapshot(display_server);
        let changed =
            transcript_inputs_changed(self.conversation.snapshot.as_deref(), next.as_deref());
        let painted_changed = overview_changed
            || snapshot_painted_changed(self.conversation.snapshot.as_ref(), next.as_ref());
        if painted_changed {
            self.connection.refresh_dirty = true;
            // Painted cells move under a live selection; drop it rather
            // than copy from a frame that no longer matches the screen.
            self.conversation.selection = None;
        }
        // A new epoch or a different server invalidates every press
        // recorded against the old snapshot. The disconnect-to-None
        // then reconnect-on-a-new-epoch gap (previous snapshot
        // missing here) is closed by the press-time epoch check in
        // note_pending_interrupts, which runs against the new
        // snapshot below.
        if self
            .conversation
            .snapshot
            .as_ref()
            .zip(next.as_ref())
            .is_some_and(|(previous, next)| {
                previous.epoch != next.epoch || previous.server != next.server
            })
        {
            self.permissions.pending_interrupts.clear();
            self.changes.close();
            self.screen.close_overlay();
            self.queue.reset();
        }
        if let Some(session) = &self.conversation.session {
            let previous = compaction::phase(self.conversation.snapshot.as_deref(), session);
            let current = compaction::phase(next.as_deref(), session);
            if previous != current {
                self.connection.refresh_dirty = true;
            }
            if previous != current && matches!(self.screen.route, Route::Conversation) {
                if let Some(notice) = current.and_then(compaction::notice) {
                    if matches!(
                        current,
                        Some(
                            runtime::CompactionPhase::Failed { .. }
                                | runtime::CompactionPhase::Unknown
                        )
                    ) {
                        self.notice_error(notice);
                    } else {
                        self.notice_info(notice);
                    }
                }
            }
        }
        self.conversation.snapshot = next;
        self.note_pending_interrupts();
        self.refresh_parent_jobs();
        let resolved = match self.conversation.snapshot.as_deref() {
            Some(snapshot) => self.permissions.requests.sync(
                &crate::requests::InboxSource {
                    sessions: &snapshot.sessions,
                    permissions: &snapshot.permissions,
                    forms: &snapshot.forms,
                    location_forms: &snapshot.location_forms,
                },
                self.conversation.session.as_ref(),
            ),
            None => self.permissions.requests.sync(
                &crate::requests::InboxSource {
                    sessions: &[],
                    permissions: &[],
                    forms: &[],
                    location_forms: &[],
                },
                self.conversation.session.as_ref(),
            ),
        };
        if resolved {
            self.connection.refresh_dirty = true;
        }
        if resolved && matches!(self.screen.route, Route::Question(_) | Route::Permission(_)) {
            self.screen.close_overlay();
        }
        // Present a foreground request when it first arrives, but never take
        // the reader out of a typed prompt or an open overlay.
        if !resolved
            && matches!(self.screen.route, Route::Conversation)
            && self.screen.overlay_base.is_none()
            && self
                .composer
                .draft_is_empty(self.conversation.session.as_ref())
        {
            if let Some(session) = self.conversation.session.clone() {
                if let Some(key) = self
                    .permissions
                    .requests
                    .first_visible_for(&session)
                    .map(|request| request.key.clone())
                {
                    open_request(&mut self.screen, &mut self.permissions, &key);
                }
            }
        }
        self.catalog
            .sync_new_location(&mut self.overview, &self.screen, service);
        // The server reports a brief idle between agent steps. Only a gap
        // longer than the grace period starts a new turn; otherwise the
        // throbber keeps its start time, seed and wording.
        if let Some(snap) = self.conversation.snapshot.as_deref() {
            self.activity.server_clock = Some((snap.server_now_ms, Instant::now()));
        }
        let usage_changed = self
            .conversation
            .session
            .as_ref()
            .zip(self.conversation.snapshot.as_deref())
            .is_some_and(|(session, snap)| {
                snap.active.as_ref().is_some_and(|active| {
                    &active.key == session && active.usage.current_turn.is_some()
                })
            });
        if changed || usage_changed {
            self.activity.last_progress = Some(Instant::now());
        }
        self.track_turn();
        if matches!(self.screen.route, Route::Jobs) {
            self.refresh_jobs();
        }
        self.sync_child_watch(service);
        if let Some(initial) = &self.conversation.initial {
            if self.conversation.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .any(|session| &session.key == initial)
                    || snapshot
                        .active
                        .as_ref()
                        .is_some_and(|active| &active.key == initial)
            }) {
                let initial = self.conversation.initial.take();
                if let Some(initial) = initial {
                    self.connection.refresh_dirty = true;
                    if let Err(error) = self.open_queued(service, initial) {
                        self.notice_error(error.to_string());
                    }
                }
            }
        }
        // A parked Unknown creation resolves against reconciled
        // listings as they land here; never at outcome time alone.
        self.land_pending_unknown_create(service).await;
        self.land_pending_fork(service);
        if changed {
            self.conversation.project(self.screen.detailed);
        }
    }

    /// Reference `key-router.ts`: Ctrl+C interrupts a running agent, else
    /// clears a non-empty composer, else arms exit; a second press exits.
    pub(super) async fn ctrl_c(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<CtrlC> {
        let conversation = matches!(self.screen.route, Route::Conversation);
        let running = conversation
            && matches!(
                self.session_activity(),
                Some(SessionActivity::Busy | SessionActivity::Retry { .. })
            );
        if running {
            self.exit.disarm();
            if let Some(session) = self.conversation.session.clone() {
                self.interrupt(service, effects, session)?;
            }
            return Ok(CtrlC::Handled);
        }
        let has_draft = conversation
            && self
                .conversation
                .session
                .as_ref()
                .and_then(|session| self.composer.drafts.get(session))
                .is_some_and(|draft| !draft.editor.text().is_empty());
        if has_draft {
            self.exit.disarm();
            self.composer.edit(
                self.conversation.session.as_ref(),
                service,
                &mut self.persistence,
                |editor| {
                    editor.set_text(String::new());
                    true
                },
            );
            return Ok(CtrlC::Handled);
        }
        if self.exit.press() {
            return Ok(CtrlC::Exit);
        }
        self.notice_info(EXIT_HINT);
        Ok(CtrlC::Handled)
    }

    /// Any other key disarms the exit and retires its hint.
    pub(super) fn disarm_exit(&mut self) {
        self.composer.esc_armed = None;
        if self.exit.disarm() && self.notice.text == EXIT_HINT {
            self.notice.clear();
        }
    }

    /// Steadies the observed activity: a newly named activity shows at once,
    /// but whatever is shown stays for at least [`activity::ACTIVITY_HOLD`].
    /// Announces a new server error once and retires every notice after
    /// the reference lifetime (errors linger longer).
    pub(super) fn retire_notice(&mut self) {
        let error = self
            .conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.last_error.clone())
            .or_else(|| self.conversation.turn_error());
        // While the turn runs, the throbber shows a server error in red, so no
        // notice repeats it. An error seen during the turn is not marked as
        // announced, so it still reaches the notice row once the turn ends and
        // nothing else shows it.
        let busy = matches!(
            self.session_activity(),
            Some(SessionActivity::Busy | SessionActivity::Retry { .. })
        );
        if !busy {
            if let Some(text) = self.connection.new_error(error) {
                self.notice_error(text);
            }
        }
        if self.notice.retire(Instant::now()) {
            // A retired exit hint also disarms, as in the reference.
            self.exit.disarm();
        }
    }

    /// Sets an informational notice.
    pub(crate) fn notice_info(&mut self, text: impl Into<String>) {
        self.notice = Notice::info(text.into());
    }

    /// Sets an error notice (red, longer-lived).
    pub(crate) fn notice_error(&mut self, text: impl Into<String>) {
        self.notice = Notice::error(text.into());
    }

    /// The model that applies to `session`'s next message: the local
    /// deferred choice when there is one, else the daemon-reported
    /// pending model (recorded by another client, or left behind
    /// when a local entry was dropped), else nothing.
    pub(super) fn effective_pending_model(&self, session: &SessionKey) -> Option<ModelRef> {
        self.composer
            .pending_models
            .get(session)
            .cloned()
            .or_else(|| {
                self.conversation
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| {
                        snapshot
                            .sessions
                            .iter()
                            .find(|summary| summary.key == *session)
                    })
                    .and_then(|summary| summary.pending_model.clone())
            })
    }

    /// The agent that applies to `session`'s next message: the
    /// daemon-reported pending agent (deferred mid-turn or recorded by
    /// another client), else nothing. Mirrors
    /// [`Self::effective_pending_model`]; there is no local deferred
    /// agent choice to outrank it.
    pub(super) fn effective_pending_agent(&self, session: &SessionKey) -> Option<String> {
        self.conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .find(|summary| summary.key == *session)
            })
            .and_then(|summary| summary.pending_agent.clone())
    }

    /// Handles a failed background task: cancellations are expected
    /// (aborted effects), anything else is logged and surfaced without
    /// closing the UI.
    pub(super) fn task_failed(&mut self, error: &tokio::task::JoinError) {
        // A dead dispatch never sends its completion, so release what it
        // held here; otherwise its guard flag stays set until restart.
        if let Some(Settling { session, kind }) = self.dispatches.take(error.id()) {
            match (kind, &session) {
                (
                    SettlingKind::Draft {
                        compaction,
                        submitted,
                    },
                    Some(session),
                ) => {
                    self.release_settling(
                        session,
                        if compaction {
                            Compaction::Active
                        } else {
                            Compaction::Inactive
                        },
                    );
                    if let Some(operation) = submitted {
                        self.dispatches.take_submission(&operation);
                    }
                }
                (SettlingKind::Creating, _) => self.dispatches.set_creating(false),
                (SettlingKind::ChildWatch, Some(session)) => {
                    self.child_watch_in_flight.remove(session);
                }
                (SettlingKind::ChildListing, Some(session)) => {
                    self.child_listing_in_flight.remove(session);
                }
                (SettlingKind::Queue, _) => self.queue.set_pending(false),
                (SettlingKind::Interaction, Some(session)) => {
                    self.permissions.interaction_pending.remove(session);
                }
                (SettlingKind::LoadingOlder, _) => self.conversation.loading_older = false,
                (SettlingKind::Opening, Some(session)) => {
                    if self.persistence.opening.as_ref() == Some(session) {
                        self.persistence.opening = None;
                    }
                }
                (SettlingKind::RewindPreview { ticket }, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        if view.review().session() == session {
                            view.fail_preview(&ticket, "preview task failed".to_owned());
                        }
                    }
                }
                (SettlingKind::RewindStage, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        if view.review().session() == session {
                            view.finish_stage();
                        }
                    }
                }
                (SettlingKind::RewindCommit, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        if view.review().session() == session {
                            view.finish_commit();
                        }
                    }
                }
                (SettlingKind::RewindClear, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        if view.review().session() == session {
                            view.finish_clear();
                        }
                    }
                }
                (SettlingKind::RewindRemove, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        if view.review().session() == session {
                            view.finish_remove();
                        }
                    }
                }
                (
                    SettlingKind::GoalChange {
                        restore: Some(restore),
                    },
                    Some(session),
                ) => {
                    // Put the eagerly cleared command back, exactly as
                    // the goal completion restores it on failure.
                    if let Some(draft) = self.composer.drafts.get_mut(session) {
                        let joined = if draft.editor.text().is_empty() {
                            restore
                        } else {
                            format!("{}\n{restore}", draft.editor.text())
                        };
                        draft.editor.set_text(joined);
                        draft.history = None;
                        draft.revision = draft.revision.wrapping_add(1);
                    }
                    self.persistence.schedule(session.clone());
                }
                _ => {}
            }
        }
        if error.is_cancelled() {
            return;
        }
        crate::log::append(&format!("operation task failed: {error}"));
        self.notice_error("An operation failed unexpectedly · details in margarita.log");
    }

    /// Clears what a failed dispatch held: its pending draft and, for a
    /// compaction, its request. The unsent text stays in the draft.
    pub(super) fn release_settling(&mut self, session: &SessionKey, compaction: Compaction) {
        let compaction = compaction == Compaction::Active;
        if compaction {
            self.dispatches.end_compaction(session);
        }
        if let Some(draft) = self.composer.drafts.get_mut(session) {
            draft.pending = false;
        }
    }

    /// Pointer gestures, as in the reference app: a press starts a
    /// selection; a drag extends it and copies on release (auto-copy); a
    /// release without a drag is a click; a right click copies the
    /// selection, or pastes when nothing is selected. Wheels scroll.
    pub(super) async fn mouse(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        mouse: crossterm::event::MouseEvent,
    ) {
        // C1-05 rect routing: while an overlay is open its rect owns the
        // pointer. Wheel over the transcript rect still scrolls it;
        // clicks/drags inside the overlay (and transcript clicks while
        // the overlay owns the base) never reach the conversation.
        let at = ratatui::layout::Position::new(mouse.column, mouse.row);
        let in_overlay = self.overlay_active()
            && !self.screen.overlay_area.is_empty()
            && self.screen.overlay_area.contains(at);
        if in_overlay {
            // C1-05: no row clicks yet (C3 adds them). Wheel inside the
            // overlay scrolls Help, the proving content.
            if let Some(rows) = wheel_rows(mouse.kind) {
                self.conversation.selection = None;
                if matches!(self.screen.route, Route::Help) {
                    if rows < 0 {
                        self.screen.help_scroll = self
                            .screen
                            .help_scroll
                            .saturating_add(rows.unsigned_abs() as usize)
                            .min(overlay::help_scroll_max(&self.conversation, &self.screen));
                    } else {
                        self.screen.help_scroll =
                            self.screen.help_scroll.saturating_sub(rows as usize);
                    }
                }
            }
            return;
        }
        if self.overlay_active() {
            // Outside the overlay: wheel over the transcript scrolls it;
            // clicks and drags on the transcript are ignored.
            if let Some(rows) = wheel_rows(mouse.kind) {
                let in_transcript = !self.conversation.transcript_area.is_empty()
                    && self.conversation.transcript_area.contains(at);
                if in_transcript && !self.changes.focused {
                    self.conversation.selection = None;
                    self.conversation.transcript.scroll(
                        rows,
                        self.conversation.transcript_area.width,
                        self.conversation.transcript_area.height,
                    );
                    if let Err(error) = self.maybe_load_older(service, effects) {
                        self.notice_error(error.to_string());
                    }
                }
            }
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.conversation.selection = Some(crate::selection::Selection::begin(at));
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(selection) = &mut self.conversation.selection {
                    selection.drag(at);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => match self.conversation.selection {
                Some(selection) if selection.dragged() => {
                    let text = self.selected_text();
                    if !text.trim().is_empty() {
                        let outcome = crate::clipboard::copy(&text);
                        let message = outcome.notice("the selection");
                        if matches!(outcome, crate::clipboard::CopyOutcome::Unavailable(_)) {
                            self.notice_error(message);
                        } else {
                            self.notice_info(message);
                        }
                    }
                    self.conversation.selection = None;
                }
                _ => {
                    self.conversation.selection = None;
                    self.click(service, effects, mouse.column, mouse.row).await;
                }
            },
            MouseEventKind::Down(MouseButton::Right) => {
                let text = self.selected_text();
                if text.trim().is_empty() {
                    match crate::clipboard::paste() {
                        Some(text) => {
                            update::composer::paste(
                                &mut self.screen,
                                &mut self.changes,
                                &mut self.composer,
                                &mut self.persistence,
                                &mut self.overview,
                                &self.dispatches,
                                &self.conversation,
                                service,
                                &text,
                            )
                            .await
                        }
                        None => self.notice_error("the clipboard could not be read."),
                    }
                } else {
                    let outcome = crate::clipboard::copy(&text);
                    let message = outcome.notice("the selection");
                    if matches!(outcome, crate::clipboard::CopyOutcome::Unavailable(_)) {
                        self.notice_error(message);
                    } else {
                        self.notice_info(message);
                    }
                    self.conversation.selection = None;
                }
            }
            kind => {
                if let Some(rows) = wheel_rows(kind) {
                    if matches!(self.screen.route, Route::Overview) {
                        self.overview.view.scroll(rows);
                    } else if matches!(self.screen.route, Route::Conversation)
                        && !self.changes.focused
                    {
                        self.conversation.selection = None;
                        self.conversation.transcript.scroll(
                            rows,
                            self.conversation.transcript_area.width,
                            self.conversation.transcript_area.height,
                        );
                        if let Err(error) = self.maybe_load_older(service, effects) {
                            self.notice_error(error.to_string());
                        }
                    }
                }
            }
        }
    }

    pub(super) fn selected_text(&self) -> String {
        match (&self.conversation.selection, &self.conversation.last_frame) {
            (Some(selection), Some(frame)) if selection.dragged() => selection.text(frame),
            _ => String::new(),
        }
    }

    /// A press and release in the same place: footer actions, the new-rows
    /// pill and transcript disclosure rows.
    pub(super) async fn click(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        column: u16,
        row: u16,
    ) {
        let agent_target = self
            .catalog
            .agent_hits
            .iter()
            .find(|(rect, _)| rect.contains(ratatui::layout::Position::new(column, row)))
            .map(|(_, target)| target.clone());
        if let Some(target) = agent_target {
            match target {
                AgentTarget::Main => {
                    if let Err(error) = self.return_to_parent_with_effects(service, effects) {
                        self.notice_error(error.to_string());
                    }
                }
                AgentTarget::Child(child_id) => {
                    let Some(root) = self.conversation.root_session_key() else {
                        return;
                    };
                    let child_key = SessionKey::new(root.server(), child_id);
                    if let Err(error) =
                        self.open_child_session_with_effects(service, effects, &child_key)
                    {
                        self.notice_error(error.to_string());
                    }
                }
            }
            return;
        }
        let footer = self
            .screen
            .footer_hits
            .iter()
            .find(|(rect, _)| {
                row == rect.y && column >= rect.x && column < rect.x.saturating_add(rect.width)
            })
            .map(|(_, action)| *action);
        if let Some(action) = footer {
            if self.permission().is_none() && self.form().is_none() {
                if let Err(error) = self.footer_click(service, effects, action) {
                    self.notice_error(error.to_string());
                }
            }
            return;
        }
        if matches!(self.screen.route, Route::Overview) {
            if let Err(error) = self.overview_click(service, effects, column, row) {
                self.notice_error(error.to_string());
            }
            return;
        }
        let area = self.conversation.transcript_area;
        let inside = column >= area.x
            && column < area.x.saturating_add(area.width)
            && row >= area.y
            && row < area.y.saturating_add(area.height);
        if matches!(self.screen.route, Route::Conversation) && !self.changes.focused && inside {
            if self.conversation.transcript.pill_at(column, row) {
                self.conversation.transcript.jump_to_tail();
            } else {
                self.conversation.transcript.toggle_at(row);
            }
        }
    }

    /// A click on the session list: opens the session, folds the project or
    /// applies the filter under the pointer.
    fn overview_click(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        column: u16,
        row: u16,
    ) -> Result<()> {
        // A new session is being created, or its blank screen covers the list.
        if self.dispatches.creating() || self.screen.fresh {
            return Ok(());
        }
        let at = ratatui::layout::Position::new(column, row);
        match self.overview.view.click(at) {
            crate::session_overview::OverviewAction::Unhandled => {}
            crate::session_overview::OverviewAction::Moved => {
                self.overview.focused = false;
                update::overview::adopt_selected_project(&mut self.overview);
            }
            crate::session_overview::OverviewAction::Open(selection) => {
                self.conversation.initial = None;
                self.open_with_effects(service, effects, selection.session().clone())?;
                self.conversation.parent = None;
                self.conversation.restoring_parent = None;
            }
        }
        Ok(())
    }

    pub(super) async fn steer(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        if self
            .composer
            .draft_is_empty(self.conversation.session.as_ref())
            && self.steer_next_queued(service, effects)?
        {
            return Ok(());
        }
        self.submit(service, effects, Steering::Steer).await
    }

    pub(super) fn session_activity(&self) -> Option<&SessionActivity> {
        self.conversation.activity()
    }

    /// Records a freshly dispatched interrupt press and returns its
    /// identity. The deadline and the snapshot epoch observed now
    /// bound and qualify the wait for confirmation.
    pub(super) fn track_pending_interrupt(&mut self, session: SessionKey) -> u64 {
        let press = self.permissions.next_press();
        self.permissions.pending_interrupts.insert(
            session,
            PendingInterrupt {
                press,
                deadline: Instant::now() + PENDING_INTERRUPT_TIMEOUT,
                epoch: self
                    .conversation
                    .snapshot
                    .as_deref()
                    .map(|snapshot| snapshot.epoch),
            },
        );
        press
    }

    /// Shows the outcome of interrupts awaiting confirmation.
    /// A pending interrupt confirms only when the snapshot
    /// shows its session no longer working with
    /// last_execution Interrupted (the server turn-ended
    /// outcome, projected). A turn that ended any other way
    /// is an error notice, plainly: the interrupt was not
    /// confirmed. While the session still works, or has
    /// reported no outcome yet, nothing is claimed and the
    /// entry stays pending.
    ///
    /// Expiry is silent except on deadline: an entry whose session
    /// is absent from a ready snapshot, whose press-time epoch no
    /// longer matches, or that outlives its deadline is removed so a
    /// stale press can never announce a later turn. A deadline expiry
    /// for the displayed session does claim "Interrupt not confirmed",
    /// because the user is still looking at the turn that never ended.
    pub(super) fn note_pending_interrupts(&mut self) {
        if self.permissions.pending_interrupts.is_empty() {
            return;
        }
        let now = Instant::now();
        // `None` settles silently (absent session, epoch change);
        // `Some` carries the notice a confirmed or expired press shows.
        let mut resolved: Vec<(SessionKey, Option<Notice>)> = Vec::new();
        let ready = self
            .conversation
            .snapshot
            .as_deref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready);
        for (key, pending) in &self.permissions.pending_interrupts {
            // Epoch, absence, and a confirmed outcome are judged
            // against a ready snapshot before the deadline: a press
            // from a stale epoch (or a session already gone) expires
            // silently, and a turn that did end Interrupted confirms,
            // even when the deadline has also passed in between.
            let Some(snapshot) = ready else {
                continue;
            };
            if pending.epoch.is_some_and(|epoch| epoch != snapshot.epoch) {
                resolved.push((key.clone(), None));
                continue;
            }
            let Some(summary) = snapshot.sessions.iter().find(|s| &s.key == key) else {
                // Absent from a ready catalog: the session is gone or
                // this snapshot is another server's. Drop the entry
                // silently instead of announcing a later turn.
                resolved.push((key.clone(), None));
                continue;
            };
            if summary.activity.is_working() {
                if now >= pending.deadline {
                    resolved.push((
                        key.clone(),
                        Some(Notice::error("Interrupt not confirmed".to_owned())),
                    ));
                }
                continue;
            }
            match summary.last_execution {
                Some(runtime::ExecutionResult::Interrupted) => {
                    resolved.push((key.clone(), Some(Notice::info("Interrupted".to_owned()))));
                }
                Some(_) => {
                    resolved.push((
                        key.clone(),
                        Some(Notice::error("Interrupt not confirmed".to_owned())),
                    ));
                }
                None => {
                    if now >= pending.deadline {
                        resolved.push((
                            key.clone(),
                            Some(Notice::error("Interrupt not confirmed".to_owned())),
                        ));
                    }
                }
            }
        }
        for (key, text) in resolved {
            self.permissions.pending_interrupts.remove(&key);
            if let Some(text) = text {
                if self.conversation.session.as_ref() == Some(&key) {
                    self.notice = text;
                }
            }
        }
    }

    /// Follows the open session's turn for the throbber and the done line.
    pub(super) fn track_turn(&mut self) {
        let connected = self
            .conversation
            .snapshot
            .as_deref()
            .is_none_or(|snap| snap.status == runtime::ConnectionStatus::Ready);
        if !connected {
            // Nobody is reporting on a turn that was still running, so it must
            // not count down to "Done". A finished turn keeps its line.
            if self.activity.done_line.is_none() {
                self.activity.started = None;
                self.activity.held = None;
                self.activity.idle_since = None;
            }
        } else if matches!(
            self.session_activity(),
            Some(SessionActivity::Busy | SessionActivity::Retry { .. })
        ) {
            if self
                .activity
                .idle_since
                .take()
                .is_some_and(|since| since.elapsed() > TURN_IDLE_GRACE)
            {
                self.activity.started = None;
                self.activity.held = None;
                self.activity.done_line = None;
            }
            if self.activity.started.is_none() {
                self.activity.last_progress = Some(Instant::now());
                self.activity.done_line = None;
            }
            self.activity.started.get_or_insert_with(Instant::now);
        } else {
            self.activity.idle_since.get_or_insert_with(Instant::now);
            if self
                .activity
                .idle_since
                .is_some_and(|since| since.elapsed() > TURN_IDLE_GRACE)
                && self.activity.started.is_some()
                && self.activity.done_line.is_none()
            {
                self.activity.done_line = self.make_done_line();
            }
        }
    }

    /// Done-line facts for the just-finished turn (C2-07); None without a start.
    pub(super) fn make_done_line(&self) -> Option<margarita_ui::throbber::Facts> {
        let instant = self.activity.started?;
        let started = self.turn_started_ms(instant);
        let elapsed = margarita_ui::throbber::now_ms().saturating_sub(started);
        let last = self
            .conversation
            .summary()
            .and_then(|summary| summary.last_execution);
        let (phase, _label_phase) = match last {
            Some(runtime::ExecutionResult::Interrupted) => {
                (margarita_ui::throbber::Phase::Interrupted, ())
            }
            Some(runtime::ExecutionResult::Failed) => (margarita_ui::throbber::Phase::Failed, ()),
            _ => (margarita_ui::throbber::Phase::Completed, ()),
        };
        let now = time::OffsetDateTime::now_local().ok();
        Some(margarita_ui::throbber::Facts {
            phase,
            started_at_ms: started,
            completed_label: Some(margarita_ui::throbber::done_label(phase, elapsed, now)),
            output_tokens: None,
            activity: None,
            seed: started as u64,
            reduced_motion: self.activity.reduced_motion,
            ascii: false,
            label_override: None,
            tone: margarita_ui::throbber::Tone::Accent,
            stall: 0,
        })
    }

    /// Turn start in local epoch ms: from the server's busy_ms when reported
    /// (converted through the refresh server clock), else the local instant.
    pub(super) fn turn_started_ms(&self, instant: Instant) -> u128 {
        let busy_ms = self
            .conversation
            .summary()
            .and_then(|summary| summary.busy_ms)
            .filter(|value| value.is_finite() && *value >= 0.0);
        if let (Some(busy), Some((server_now, at))) = (busy_ms, self.activity.server_clock) {
            // busy is the epoch-ms start of the turn, so the server-side
            // elapsed time is estimate - busy (as jobs::elapsed_label does).
            let server_estimate = server_now as f64 + at.elapsed().as_millis() as f64;
            let elapsed_since_start = (server_estimate - busy).max(0.0);
            let local_now = margarita_ui::throbber::now_ms() as f64;
            return (local_now - elapsed_since_start).max(0.0) as u128;
        }
        margarita_ui::throbber::now_ms().saturating_sub(instant.elapsed().as_millis())
    }

    pub(super) async fn stage_initial_prompt(
        &mut self,
        service: &mut ClientService,
        session: SessionKey,
        epoch: identity::ConnectionEpoch,
        text: String,
        literal: Interpretation,
    ) -> Result<()> {
        let literal = literal == Interpretation::Literal;
        let current = self
            .composer
            .drafts
            .get(&session)
            .context("The session draft is unavailable")?;
        anyhow::ensure!(
            !current.pending && current.editor.text().is_empty(),
            "The session already has a draft · initial prompt was not sent"
        );
        self.composer
            .edit_session(service, &mut self.persistence, &session, |editor| {
                editor.set_text(text);
                true
            });
        let revision = self
            .composer
            .drafts
            .get(&session)
            .context("The session draft is unavailable")?
            .revision;
        self.catalog.send_new_draft = Some(InitialPrompt {
            session,
            epoch,
            revision,
            literal,
        });
        Ok(())
    }

    pub(super) async fn send_new_prompt(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let Some(initial) = self.catalog.send_new_draft.as_ref() else {
            return Ok(());
        };
        if self.conversation.session.as_ref() != Some(&initial.session)
            || !matches!(self.screen.route, Route::Conversation)
        {
            self.catalog.send_new_draft = None;
            return Ok(());
        }
        let current = self
            .composer
            .drafts
            .get(&initial.session)
            .is_some_and(|draft| draft.revision == initial.revision && !draft.pending);
        if !current {
            self.catalog.send_new_draft = None;
            anyhow::bail!("Initial prompt kept in the draft · the composer changed");
        }
        let Some(snapshot) = self.conversation.snapshot.as_ref() else {
            return Ok(());
        };
        if snapshot.server != initial.session.server() || snapshot.epoch != initial.epoch {
            self.catalog.send_new_draft = None;
            anyhow::bail!("Initial prompt kept in the draft · the connection changed");
        }
        let ready = snapshot.status == runtime::ConnectionStatus::Ready
            && snapshot.active.as_ref().is_some_and(|active| {
                active.key == initial.session && !active.requires_reconciliation
            });
        if ready {
            let literal = initial.literal;
            let outcome = self
                .submit_with_intent(
                    service,
                    effects,
                    crate::app::shell::operations::Steering::Queue,
                    if literal {
                        crate::app::shell::operations::Interpretation::Literal
                    } else {
                        crate::app::shell::operations::Interpretation::Parsed
                    },
                )
                .await;
            // Submission either owns the captured revision, or its text is
            // still in the editor for a deliberate retry.
            self.catalog.send_new_draft = None;
            outcome?;
        }
        Ok(())
    }

    pub(super) fn record_child_listing(&mut self, root: &SessionKey, result: Result<(), String>) {
        match result {
            Ok(()) => self.connection.child_listing_failures = 0,
            Err(error) => {
                self.connection.child_listing_failures =
                    self.connection.child_listing_failures.saturating_add(1);
                let count = self.connection.child_listing_failures;
                if count == 1 || count.is_multiple_of(60) {
                    crate::log::append(&format!(
                        "list_children failed for {root:?}: {error} ({count} consecutive)"
                    ));
                }
            }
        }
    }

    fn wanted_child_root(&self) -> Option<SessionKey> {
        if super::draw::agent_rows_preview(&self.conversation).is_some() {
            self.conversation.root_session_key()
        } else {
            None
        }
    }

    fn queue_child_listing(&mut self, service: &ClientService, root: SessionKey) {
        if !self.child_listing_in_flight.insert(root.clone()) {
            return;
        }
        if let Some(handle) = service
            .coordinator()
            .servers()
            .handle(root.server())
            .cloned()
        {
            self.pending_effects
                .push(ShellEffect::ListChildren { handle, root });
        } else {
            self.child_listing_in_flight.remove(&root);
        }
    }

    pub(super) fn list_missing_children(&mut self, service: &ClientService) {
        let Some(root) = self.connection.watched_root.clone() else {
            return;
        };
        let Some(snapshot) = service.snapshot(root.server()) else {
            return;
        };
        let missing = self.conversation.root_jobs().jobs().iter().any(|job| {
            job.kind == "subagent"
                && job.child_session_id.as_deref().is_some_and(|child| {
                    !snapshot
                        .sessions
                        .iter()
                        .any(|summary| summary.key.session().as_str() == child)
                })
        });
        if !missing {
            return;
        }
        let due = self
            .connection
            .missing_children_listed_at
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
        if !due {
            return;
        }
        self.connection.missing_children_listed_at = Some(Instant::now());
        self.queue_child_listing(service, root);
    }

    /// Toggles A8 child watching for the current root (C3-04).
    pub(super) fn sync_child_watch(&mut self, service: &ClientService) {
        // One change at a time: the answer to the running one decides what is
        // watched, and the next refresh compares against that.
        if !self.child_watch_in_flight.is_empty() {
            return;
        }
        let want = self.wanted_child_root();
        if want == self.connection.watched_root {
            self.list_missing_children(service);
            // While a child is displayed, a sibling spawned after the
            // child was opened is invisible to every snapshot fact
            // (no summary, no child_activity entry) until the catalog
            // lists the root's children. Poll that listing, throttled,
            // so refresh_parent_jobs can reconcile the retained copy
            // with reality instead of freezing it at open time.
            if self.conversation.parent.is_some() {
                let due = self
                    .connection
                    .parent_children_listed_at
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
                if due {
                    self.connection.parent_children_listed_at = Some(Instant::now());
                    if let Some(root) = self.connection.watched_root.clone() {
                        self.queue_child_listing(service, root);
                    }
                }
            }
            return;
        }
        // Turn off old. A failed disable is logged and the old root
        // stays recorded, so the next refresh retries disabling it
        // instead of silently assuming the watch is off.
        if let Some(old_root) = self.connection.watched_root.clone() {
            if self.child_watch_in_flight.insert(old_root.clone()) {
                let handle = service
                    .coordinator()
                    .servers()
                    .handle(old_root.server())
                    .cloned();
                self.pending_effects.push(ShellEffect::WatchChildren {
                    handle,
                    root: old_root,
                    watching: ChildWatching::Unwatch,
                });
            }
            return;
        }
        // Record the new watch only once enabling it has succeeded.
        // A failed enable (no handle, or the supervisor refused the
        // command) leaves `watched_root` unset, so the early return
        // above does not fire and the next refresh retries instead of
        // assuming a watch that was never turned on.
        let Some(root) = want else {
            return;
        };
        let throttled = self
            .connection
            .child_watch_enable_failed_at
            .as_ref()
            .is_some_and(|(failed_root, at)| {
                failed_root == &root && at.elapsed() < Duration::from_secs(1)
            });
        if throttled {
            return;
        }
        if !self.child_watch_in_flight.insert(root.clone()) {
            return;
        }
        let handle = service
            .coordinator()
            .servers()
            .handle(root.server())
            .cloned();
        self.pending_effects.push(ShellEffect::WatchChildren {
            handle,
            root,
            watching: ChildWatching::Watch,
        });
    }

    fn complete_child_watch(
        &mut self,
        root: &SessionKey,
        watching: ChildWatching,
        result: Result<(), String>,
    ) {
        self.child_watch_in_flight.remove(root);
        match watching {
            ChildWatching::Unwatch => {
                if self.connection.watched_root.as_ref() != Some(root) {
                    return;
                }
                let mut watched_root = self.connection.watched_root.clone();
                settle_child_watch_disable(&mut watched_root, root, result);
                self.connection.watched_root = watched_root;
            }
            ChildWatching::Watch => {
                // Recorded even when another session is shown by now: the
                // server is watching this root, and only a recorded watch is
                // turned off again.
                match result {
                    Ok(()) => {
                        self.connection.child_watch_enable_failed_at = None;
                        self.connection.watched_root = Some(root.clone());
                    }
                    Err(error) => {
                        crate::log::append(&format!(
                            "enabling child watch for {root:?} failed: {error}"
                        ));
                        self.connection.child_watch_enable_failed_at =
                            Some((root.clone(), Instant::now()));
                    }
                }
            }
        }
    }

    fn complete_child_listing(&mut self, root: &SessionKey, result: Result<(), String>) {
        self.child_listing_in_flight.remove(root);
        if self.connection.watched_root.as_ref() != Some(root) {
            return;
        }
        self.record_child_listing(root, result);
    }

    pub(super) fn open_child_with_effects(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let Some(child) = self.conversation.jobs.selected_child() else {
            return Ok(());
        };
        let parent = self
            .conversation
            .session
            .clone()
            .context("select a parent session first")?;
        let child_key = SessionKey::new(parent.server(), SessionId::try_new(child)?);
        self.open_child_session_with_effects(service, effects, &child_key)
    }

    /// Opens a child session by qualified key (C3-04; no jobs-selection dependency).
    pub(super) fn open_child_session_with_effects(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        child: &SessionKey,
    ) -> Result<()> {
        let parent = if let Some(parent) = &self.conversation.parent {
            parent.session.clone()
        } else {
            self.conversation
                .session
                .clone()
                .context("select a parent session first")?
        };
        anyhow::ensure!(
            child != &parent,
            "the selected job points to the current session"
        );
        anyhow::ensure!(
            child.server() == parent.server(),
            "the child is on another server"
        );
        let previous_transcript = std::mem::take(&mut self.conversation.transcript);
        // Retain the root parent's jobs before opening the child switches
        // the snapshot (and with it the refreshed jobs) to the child.
        let retained_jobs = self.conversation.jobs.clone();
        // Viewing a sibling child: keep the root parent, swap transcript.
        let was_viewing_child = self.conversation.parent.is_some();
        if let Err(error) = self.open_with_effects(service, effects, child.clone()) {
            self.conversation.transcript = previous_transcript;
            return Err(error);
        }
        self.conversation.restoring_parent = None;
        if !was_viewing_child {
            self.conversation.parent = Some(ParentConversation {
                session: parent,
                transcript: previous_transcript,
                jobs: retained_jobs,
            });
        } else {
            // Keep root parent session; discard sibling transcript (root transcript retained).
            drop(previous_transcript);
        }
        Ok(())
    }

    pub(super) fn return_to_parent_with_effects(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let Some(parent) = self.conversation.parent.take() else {
            return Ok(());
        };
        if let Err(error) = self.open_with_effects(service, effects, parent.session.clone()) {
            self.conversation.parent = Some(parent);
            return Err(error);
        }
        self.conversation.restoring_parent = Some(parent);
        self.conversation.project(self.screen.detailed);
        Ok(())
    }

    /// Reconciles the retained parent jobs with the current snapshot.
    ///
    /// While a child is displayed, `ServerSnapshot.jobs` describes the
    /// child, so the parent view retained at open time would otherwise
    /// freeze: new sibling subagents never appear and finished ones
    /// still offer stop. The snapshot does carry the facts needed to
    /// reconcile it: each session summary names its parent and whether
    /// it is working, and `child_activity` (populated while the child
    /// watch is enabled for the root) keys exactly the running
    /// children. A summary that is present and not working marks its
    /// job finished; a working summary or a `child_activity` entry
    /// marks it running and synthesizes a row for a sibling the
    /// retained view predates. Absent summaries change nothing here;
    /// `list_missing_children` owns asking the server for them.
    pub(super) fn refresh_parent_jobs(&mut self) {
        let Some(parent) = &self.conversation.parent else {
            return;
        };
        let root = parent.session.clone();
        let Some(snapshot) = &self.conversation.snapshot else {
            return;
        };
        if snapshot.status != runtime::ConnectionStatus::Ready {
            return;
        }
        let mut running: Vec<(SessionKey, String)> = Vec::new();
        let mut finished: Vec<SessionKey> = Vec::new();
        for summary in snapshot.sessions.iter() {
            if summary.key == root || summary.parent.as_ref() != Some(root.session()) {
                continue;
            }
            if summary.activity.is_working() || snapshot.child_activity.contains_key(&summary.key) {
                running.push((summary.key.clone(), summary.title.clone()));
            } else if summary.activity != runtime::SessionActivity::Unknown {
                finished.push(summary.key.clone());
            }
        }
        // Watched running children whose summary the catalog has not
        // shown yet still belong in the parent list.
        for key in snapshot.child_activity.keys() {
            if key.server() == root.server()
                && key != &root
                && !running.iter().any(|(known, _)| known == key)
                && !finished.contains(key)
            {
                running.push((key.clone(), key.session().as_str().to_owned()));
            }
        }
        let Some(parent) = &mut self.conversation.parent else {
            return;
        };
        for child in &finished {
            parent
                .jobs
                .set_child_running(child.session().as_str(), false);
        }
        for (child, title) in &running {
            let child_id = child.session().as_str().to_owned();
            parent.jobs.set_child_running(&child_id, true);
            parent.jobs.ensure_child_job(runtime::JobInfo {
                id: format!("subagent:{child_id}"),
                session_id: Some(root.session().clone()),
                kind: "subagent".to_owned(),
                status: "running".to_owned(),
                title: Some(title.clone()),
                command: None,
                description: Some(title.clone()),
                shell_id: None,
                child_session_id: Some(child_id),
            });
        }
    }

    pub(super) fn refresh_jobs(&mut self) {
        let Some(session) = &self.conversation.session else {
            return;
        };
        let Some(snapshot) = &self.conversation.snapshot else {
            return;
        };
        if snapshot
            .active
            .as_ref()
            .is_some_and(|active| &active.key == session)
        {
            self.conversation
                .jobs
                .update(session, &snapshot.jobs, &snapshot.shell_outputs);
        } else {
            self.conversation
                .jobs
                .update(session, &JobsState::Unavailable, &[]);
        }
        // The Down handler reaches the agent list through here while a
        // child is displayed, so refreshing only the child's own view
        // must still reconcile the retained parent copy behind it.
        self.refresh_parent_jobs();
    }

    pub(super) fn background_tools(
        &mut self,
        service: &ClientService,
        effects: &mut Effects,
    ) -> Result<()> {
        let session = self
            .conversation
            .session
            .clone()
            .context("select a session first")?;
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::BackgroundTools)
        {
            self.notice_error(format!(
                "Background tools are not available on this harness · {reason}"
            ));
            return Ok(());
        }
        let access = service.coordinator().session_access(&session)?;
        effects.spawn(async move {
            let text = match access.background_tools().await {
                Ok(Ok(())) => Notice::info("Background requested".to_owned()),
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

    pub(super) fn form(&self) -> Option<&FormView> {
        self.conversation
            .snapshot
            .as_ref()?
            .forms
            .iter()
            .find(|form| {
                !form.stale && Some(form.target.session()) == self.conversation.session.as_ref()
            })
    }

    pub(super) fn permission(&self) -> Option<&PermissionView> {
        self.conversation
            .snapshot
            .as_ref()?
            .permissions
            .iter()
            .find(|permission| {
                !permission.stale
                    && Some(permission.target.session()) == self.conversation.session.as_ref()
            })
    }
}

#[cfg(test)]
impl App {
    /// Test shim for the composer edit helper, used by the app test modules.
    pub(super) fn edit(
        &mut self,
        service: &mut ClientService,
        edit: impl FnOnce(&mut Editor) -> bool,
    ) {
        self.composer.edit(
            self.conversation.session.as_ref(),
            service,
            &mut self.persistence,
            edit,
        );
    }

    /// Drives every pending, main and local effect to completion.
    pub(super) async fn drain_effects(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
    ) {
        loop {
            self.drain_pending_effects(effects);
            if effects.has_main() {
                match effects.join_next_with_id().await {
                    Some(Ok((task, completion))) => {
                        self.dispatches.take(task);
                        self.complete(service, completion).await;
                    }
                    Some(Err(error)) => self.task_failed(&error),
                    None => {}
                }
            } else if effects.has_local() {
                match effects.join_local_with_id().await {
                    Some(Ok((task, local))) => {
                        self.dispatches.take(task);
                        self.complete_local(service, effects, local).await;
                    }
                    Some(Err(error)) => self.task_failed(&error),
                    None => {}
                }
            } else {
                break;
            }
        }
    }

    /// Thin async wrapper for tests: opens and drives the background
    /// effect to completion so callers observe the recovered draft.
    pub(super) async fn open(
        &mut self,
        service: &mut ClientService,
        session: SessionKey,
    ) -> Result<()> {
        let mut effects = Effects::new();
        self.open_with_effects(service, &mut effects, session)?;
        self.drain_effects(service, &mut effects).await;
        Ok(())
    }

    pub(super) async fn open_child(&mut self, service: &mut ClientService) -> Result<()> {
        let mut effects = Effects::new();
        let result = self.open_child_with_effects(service, &mut effects);
        self.drain_effects(service, &mut effects).await;
        result
    }

    pub(super) async fn open_child_session(
        &mut self,
        service: &mut ClientService,
        child: &SessionKey,
    ) -> Result<()> {
        let mut effects = Effects::new();
        let result = self.open_child_session_with_effects(service, &mut effects, child);
        self.drain_effects(service, &mut effects).await;
        result
    }

    pub(super) async fn return_to_parent(&mut self, service: &mut ClientService) -> Result<()> {
        let mut effects = Effects::new();
        let result = self.return_to_parent_with_effects(service, &mut effects);
        self.drain_effects(service, &mut effects).await;
        result
    }
}
