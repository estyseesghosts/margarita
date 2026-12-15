#[cfg(test)]
mod amaretto_defer_tests;
mod compaction;
pub(crate) mod draw;
mod input;
mod layout;
#[cfg(test)]
mod live_tests;
mod operations;
pub(crate) mod overlay;
mod queue;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;

use anyhow::Result;
use client_core::draft_recovery;
use client_core::draft_recovery::ComposerCapture;
use client_core::draft_recovery::Recovery;
use client_core::draft_recovery::StoredComposer;
use client_core::DiffTicket;
use client_core::OperationOutcome;
use crossterm::cursor::Hide;
use crossterm::event::Event;
use crossterm::event::EventStream;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseButton;
use crossterm::event::MouseEventKind;
use crossterm::terminal::BeginSynchronizedUpdate;
use crossterm::terminal::EndSynchronizedUpdate;
use harness_api::PermissionReply;
use identity::LocationKey;
use identity::MessageId;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use ratatui::layout::Rect;
use ratatui::DefaultTerminal;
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
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::error::TryRecvError;
use tokio::task::JoinSet;

use crate::catalog::CatalogKind;

use crate::catalog::CatalogPicker;
use crate::changes::ChangesPanel;
use crate::draft_store;
use crate::editor::Editor;
use crate::jobs::JobsView;
use crate::question::QuestionAction;
use crate::question::QuestionView;
use crate::service::ClientService;
use crate::session_overview::OverviewAction;
use crate::session_overview::SessionOverviewView;
use harness_api::ModelRef;

use margarita_transcript::TranscriptView;

/// Frame cadence of the inline activity spinner (`margarita/src/domain/throbber.ts:8`).
const SPINNER_FRAME_MS: u64 = 150;

enum Route {
    Overview,
    Conversation,
    Help,
    Queue,
    Status,
    Usage,
    Search(Editor),
    Export(Editor),
    Jobs,
    Requests,
    Question(Box<QuestionView>),
    Catalog(Box<CatalogPicker>),
    History(Box<crate::history::HistoryView>),
    Plan(Box<crate::plan::PlanView>),
    Rewind(Box<crate::rewind::RewindView>),
    Review(Box<crate::review::ReviewPicker>),
    Permission(Box<PermissionScreen>),
}

/// The route a temporary bounded popup was opened over. Closing the popup
/// restores exactly this route, including a blank new session's focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OverlayBase {
    Conversation,
    Overview,
    Blank,
}

impl OverlayBase {
    /// The background route this base paints.
    const fn route(self) -> Route {
        match self {
            Self::Conversation => Route::Conversation,
            Self::Overview | Self::Blank => Route::Overview,
        }
    }
}

enum Completion {
    Prompt {
        result: Box<OperationOutcome<SubmissionOutcome>>,
        revision: u64,
    },
    Created {
        result: OperationOutcome<CreateSessionOutcome>,
        intent: client_core::NavigationIntent,
        draft: Option<NewDraft>,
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
    Queue {
        session: SessionKey,
        text: Notice,
        /// A cancelled prompt's text, to put back in the composer.
        recalled: Option<String>,
    },
    Interaction {
        session: SessionKey,
        result: OperationOutcome<InteractionReplyOutcome>,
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
    /// `/fork` or `/rename` finished.
    Mutation {
        result: OperationOutcome<runtime::SessionMutationOutcome>,
        intent: Option<client_core::NavigationIntent>,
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
    /// The account usage windows for the open session.
    UsageLimits {
        session: SessionKey,
        result: Result<Vec<harness_api::UsageLimit>, String>,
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
fn permission_choices(request: &harness_api::PermissionRequest) -> Vec<PermissionChoice> {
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
    fn new(view: PermissionView) -> Self {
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

/// One authoritative account usage-window read for the open session.
#[derive(Debug)]
pub(crate) struct UsageLimitView {
    pub(crate) session: SessionKey,
    pub(crate) result: Result<Vec<harness_api::UsageLimit>, String>,
}

/// Which staged-rewind request a completion answers.
#[derive(Clone, Debug, Eq, PartialEq)]
enum RevertStep {
    Stage(MessageId),
    Commit(MessageId),
    Clear,
}

/// Pastes longer than this are shown as a placeholder in the composer.
const PASTE_COLLAPSE_CHARS: usize = 10_000;

/// Formats a char count with thousands separators (`48,213`).
fn grouped_count(count: usize) -> String {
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
fn expand_pastes(text: &str, pastes: &BTreeMap<u32, String>) -> String {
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
fn paste_placeholder(number: u32, chars: usize) -> String {
    format!("[Pasted text #{number} · {} chars]", grouped_count(chars))
}

#[derive(Default)]
struct Draft {
    editor: Editor,
    /// Large pasted texts shown in the composer as a placeholder.
    pastes: BTreeMap<u32, String>,
    next_paste: u32,
    /// Local correlation counter for completion handling.
    revision: u64,
    /// Storage revision of the last persisted draft.
    storage_revision: u64,
    pending: bool,
    history: Option<client_core::PromptHistory>,
}

/// The session a settling dispatch holds pending, and whether it is a
/// compaction request (which also holds `compaction_requests`).
struct Settling {
    session: Option<SessionKey>,
    kind: SettlingKind,
}

/// What a spawned task holds while it runs, so a task that dies without
/// a completion releases exactly that instead of wedging the flag.
enum SettlingKind {
    /// A prompt/command dispatch holding its draft (and, for
    /// compaction, the session's compaction request).
    Draft { compaction: bool },
    /// Session creation in flight (`creating`).
    Creating,
    /// A queue mutation in flight (`queue_pending`).
    Queue,
    /// A permission/form reply in flight for its session
    /// (`interaction_pending`).
    Interaction,
    /// An older-history page load in flight (`loading_older`).
    LoadingOlder,
    /// A session open in flight (the opening flag holds its session).
    Opening,
    /// A rewind preview load in flight; the ticket settles its review.
    RewindPreview { ticket: client_core::DiffTicket },
    /// A rewind stage in flight (the view staging flag).
    RewindStage,
    /// A rewind commit in flight (the view committing flag).
    RewindCommit,
    /// A rewind clear in flight (the view clearing flag).
    RewindClear,
    /// A turn removal in flight (the view removing flag).
    RewindRemove,
    /// A goal change whose composer was cleared eagerly; the text
    /// rides here so a dead task can put it back.
    GoalChange { restore: Option<String> },
}

struct NewDraft {
    target: (LocationKey, ServerId),
    text: String,
    revision: u64,
    literal: bool,
}

/// A forked session waiting for the refreshed listing to name it.
/// Parked instead of polled inline: each refresh checks the listing
/// again and lands (or gives up) when it can.
struct PendingForkLanding {
    session: SessionKey,
    checks: u8,
}

/// Sessions already listed at `location` in `snapshot`, for the
/// Unknown-outcome create baseline. `None` (no snapshot for the
/// server) is an error, never an empty baseline: an empty guess
/// would let any pre-existing session at the location pass for the
/// newly created one.
fn create_baseline_from(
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
struct PendingUnknownCreate {
    baseline: BTreeSet<SessionKey>,
    intent: client_core::NavigationIntent,
    location: LocationKey,
    reason: String,
    sessions_revision: u64,
    listings_without_candidate: u8,
}

struct InitialPrompt {
    session: SessionKey,
    epoch: identity::ConnectionEpoch,
    revision: u64,
    literal: bool,
}

struct StoredSubmission {
    session: SessionKey,
    revision: u64,
}

struct NewEditor {
    editor: Editor,
    revision: u64,
    literal: bool,
}

/// Test-only operation counters for the responsiveness measurements. They are
/// compiled out of the shipped binary.
#[cfg(test)]
#[derive(Default)]
struct RuntimeCounters {
    refreshes: u64,
    projections: u64,
    renders: u64,
    welcome_rebuilds: u64,
}

struct WelcomeCache {
    key: (String, String, String, usize),
    lines: std::sync::Arc<[ratatui::text::Line<'static>]>,
}

/// How long a dispatched interrupt may wait for a snapshot to confirm
/// its outcome before the press expires unconfirmed. Confirmation is a
/// snapshot away in practice; half a minute only guards a wedged turn.
const PENDING_INTERRUPT_TIMEOUT: Duration = Duration::from_secs(30);

/// One in-flight interrupt press awaiting snapshot confirmation.
///
/// `press` distinguishes successive presses on one session: a dispatch
/// completion may only settle the press that spawned it, never a newer
/// press that has since replaced it. `deadline` bounds the wait so a
/// leaked or stale entry cannot announce an outcome for a later turn.
/// `epoch` is the connection generation observed at press time; a
/// reconnect on a new epoch expires the entry instead of confirming
/// against facts from the old connection.
#[derive(Clone, Copy, Debug)]
struct PendingInterrupt {
    press: u64,
    deadline: Instant,
    epoch: Option<identity::ConnectionEpoch>,
}

struct ParentConversation {
    session: SessionKey,
    transcript: TranscriptView,
    /// The parent session's jobs retained when the child was opened and
    /// reconciled against each new snapshot while the child is
    /// displayed. The agent list is rooted at the parent, so it reads
    /// these while a child is displayed instead of the child's own
    /// (usually empty) jobs.
    jobs: JobsView,
}

/// Clickable agent-list target (C3-04).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum AgentTarget {
    Main,
    Child(identity::SessionId),
}

/// See [`App::new_choice`].
#[derive(Clone, Debug, Default)]
struct NewChoice {
    model: Option<ModelRef>,
    agent: Option<String>,
    /// Whether the defaults were read for the current blank session.
    seeded: bool,
    model_source: NewModelSource,
    explicit_agent: bool,
    epoch: Option<identity::ConnectionEpoch>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum NewModelSource {
    #[default]
    ServerDefault,
    Inherited,
    Cli,
    Picker,
    /// A project or application pin from the shared preference store.
    Pin,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct NewLocationRead {
    server: ServerId,
    location: LocationKey,
    epoch: identity::ConnectionEpoch,
}

/// Server default and shared pin values read for one blank-session target.
struct NewLocationDefaults {
    server_default: Option<ModelRef>,
    project_pin: Option<client_core::SessionPreference>,
    application_pin: Option<client_core::SessionPreference>,
}

struct App {
    route: Route,
    /// Set while a bounded popup owns the foreground; it names the route the
    /// popup was opened over so Esc restores it exactly.
    overlay_base: Option<OverlayBase>,
    working_directory: String,
    session: Option<SessionKey>,
    initial: Option<SessionKey>,
    overview: SessionOverviewView,
    overview_editor: Editor,
    overview_revision: u64,
    overview_literal: bool,
    overview_project: Option<(LocationKey, ServerId)>,
    overview_focused: bool,
    /// Launched without a session: show a blank new session in the launch
    /// directory (welcome header and prompt) instead of the session list.
    /// The session is only created on the server when the first prompt is sent.
    fresh: bool,
    /// The agent and model a blank new session will start with: the last
    /// session's here (else on this server), or the server's own default
    /// when there is none. Changed with the usual keys before it exists.
    new_choice: NewChoice,
    new_choice_target: Option<(LocationKey, ServerId)>,
    new_choices: BTreeMap<(LocationKey, ServerId), NewChoice>,
    new_snapshot: Option<Arc<ServerSnapshot>>,
    new_location_reads: BTreeSet<NewLocationRead>,
    /// Scopes whose defaults read failed (error or timeout). Kept out of
    /// the active reads so a failure cannot hot-retry every tick, and
    /// retried when the new-session flow is re-entered for the scope.
    new_location_failed_reads: BTreeSet<NewLocationRead>,
    /// Whether the previous drive was inside the new-session flow, so a
    /// re-entry (not every tick) can retry a failed catalog slot.
    was_choosing_new: bool,
    /// The new-session target at the previous drive, for the same retry.
    last_new_target: Option<(LocationKey, ServerId)>,
    /// Sessions already listed for the pending creation target when the
    /// create was dispatched. An Unknown outcome may land only on a
    /// session outside this set: the daemon-created one, never a guess.
    create_baseline: Option<BTreeSet<SessionKey>>,
    /// An Unknown creation waiting for its reconciled listing to land.
    pending_unknown_create: Option<PendingUnknownCreate>,
    pending_fork: Option<PendingForkLanding>,
    new_editors: BTreeMap<(LocationKey, ServerId), NewEditor>,
    /// Where margarita was launched: the blank new session's home.
    home: Option<(LocationKey, ServerId)>,
    send_new_draft: Option<InitialPrompt>,
    jobs: JobsView,
    snapshot: Option<Arc<ServerSnapshot>>,
    /// The open session's independently subscribed detail stream, used for
    /// authoritative usage even while a popup or another route is shown.
    detail: Option<(
        SessionKey,
        tokio::sync::watch::Receiver<Arc<runtime::SessionViewSnapshot>>,
    )>,
    activity_started: Option<Instant>,
    /// Cached session header: last `(greeting, detail, directory, width)` and lines.
    welcome_cache: Option<WelcomeCache>,
    /// Last server progress (changed snapshot or usage change); drives the stall fade.
    last_progress: Option<Instant>,
    /// Last painted stall weight, smoothed toward the target over time.
    painted_stall: u64,
    /// When the stall weight was last painted, so smoothing is time-based
    /// rather than per-frame.
    last_stall_paint: Option<Instant>,
    /// Set by `refresh` when a painted-relevant snapshot field changed;
    /// the update arm consumes it instead of redrawing unconditionally.
    refresh_dirty: bool,
    /// Whether the terminal is focused; activity redraws pause unfocused.
    focused: bool,
    /// Whether the last painted frame showed the changes pane covering
    /// the conversation (recorded in `draw` from the painted geometry).
    changes_covering: bool,
    /// Cache for the draw path's slash-command list: the snapshot key it
    /// was built from and the commands themselves.
    slash_cache_key: u64,
    slash_cache: Vec<String>,
    /// Per-frame queued projection computed by the conversation paint,
    /// reused by the footer segment in the same frame.
    frame_queued: Option<crate::queues::QueueProjection>,
    /// Per-frame goal badge computed by the conversation paint, reused
    /// by the notice row in the same frame.
    frame_goal_badge: Option<Option<(String, bool)>>,
    /// `(server_now_ms, local Instant)` captured on every refresh, for busy_ms elapsed.
    server_clock: Option<(i64, Instant)>,
    /// Done-line facts kept after the turn ends until the next prompt/session.
    done_line: Option<margarita_ui::throbber::Facts>,
    reduced_motion: bool,
    drafts: BTreeMap<SessionKey, Draft>,
    /// Model or variant choices that apply with the session's next message,
    /// so a stray keypress never changes a turn already under way.
    pending_models: BTreeMap<SessionKey, ModelRef>,
    /// Sessions whose pending model choice changed and is not yet
    /// persisted. Flushed from the event loop like draft saves.
    pending_model_saves: BTreeSet<SessionKey>,
    /// Sessions with a pending-model write already in flight. A second
    /// flush for such a session waits, so writes cannot land out of order.
    pending_model_save_inflight: BTreeSet<SessionKey>,
    /// Sessions whose persisted pending model was already scheduled
    /// for a load this process.
    pending_model_loads: BTreeSet<SessionKey>,
    /// One stable greeting per session for the process lifetime, plus the
    /// recent picks it avoids repeating (`GreetingSelector`).
    greetings: BTreeMap<SessionKey, String>,
    recent_greetings: Vec<String>,
    /// The greeting for the not-yet-created session shown at launch.
    fresh_greeting: String,
    /// Highlighted slash-command candidate, and the draft text the list was
    /// dismissed for (Esc) so it stays closed until the text changes.
    completion_index: usize,
    completion_dismissed: Option<String>,
    /// The current drag selection and the last painted frame it reads from.
    selection: Option<crate::selection::Selection>,
    last_frame: Option<ratatui::buffer::Buffer>,
    /// Local revision to `(storage revision, operation)` for sent prompts whose
    /// admission has not been settled yet.
    submitted: BTreeMap<client_core::OperationId, StoredSubmission>,
    compaction_requests: BTreeSet<SessionKey>,
    /// Dispatches that hold a draft pending, by task. A task that fails
    /// without a completion cannot name its session, so this is the only way
    /// to release the draft it holds.
    settling: BTreeMap<tokio::task::Id, Settling>,
    #[cfg(test)]
    counters: RuntimeCounters,
    storage: Option<storage_redb::StorageHandle>,
    /// Pending permission and form presentation owned by the request inbox.
    requests: crate::requests::RequestInbox,
    transcript: TranscriptView,
    parent: Option<ParentConversation>,
    restoring_parent: Option<ParentConversation>,
    transcript_area: Rect,
    /// The bottom overlay rect painted this frame (C1-05), or zero-sized
    /// when no overlay is open. Mouse routing tests against it.
    overlay_area: Rect,
    /// Painted footer segments and the actions bound to them, rebuilt each
    /// frame after width degradation so a click only hits what is visible.
    footer_hits: Vec<(Rect, crate::footer::FooterAction)>,
    detailed: bool,
    search: String,
    changes: ChangesPanel,
    changes_open: bool,
    changes_focused: bool,
    creating: bool,
    interaction_pending: BTreeSet<SessionKey>,
    /// Sessions with an interrupt press dispatched but not yet
    /// confirmed by a snapshot, keyed by session with the press
    /// identity, deadline and press-time epoch. An entry is recorded
    /// only after `prepare_interrupt` succeeds and the dispatch is
    /// spawned. The success notice waits for the confirmed outcome;
    /// a dispatch failure settles only its own press. Entries expire
    /// on their deadline, on a session or server switch, when the
    /// session is absent from a ready snapshot, and on an epoch
    /// change, so a stale press can never announce a later turn.
    pending_interrupts: BTreeMap<SessionKey, PendingInterrupt>,
    /// Monotonic identity of the next interrupt press.
    interrupt_press: u64,
    queue_selection: Option<crate::queues::QueueIdentity>,
    queue_confirm: Option<crate::queues::QueueIdentity>,
    queue_pending: bool,
    /// The open location's last authoritative permission policy read.
    permission_policy: Option<PolicyView>,
    /// The open session's last authoritative account usage-window read.
    usage_limits: Option<UsageLimitView>,
    loading_older: bool,
    notice: Notice,
    /// The notice text being shown and when it appeared, so it can retire
    /// on the reference schedule instead of sitting on screen forever.
    notice_shown: Option<(String, Instant)>,
    /// The last server error already surfaced, so it is announced once.
    last_error_seen: Option<String>,
    /// When the session last stopped reporting busy. A short idle gap
    /// between agent steps is still the same turn.
    idle_since: Option<Instant>,
    /// The activity the throbber is showing and since when.
    held_activity: Option<HeldActivity>,
    /// The turn's start on the wall clock, fixed once per turn: it seeds
    /// the verb, so recomputing it each frame re-picked the word.
    activity_clock: Option<(Instant, u128)>,
    /// Focused agent-list row index (C3-04; replaces the ↓ jobs panel focus).
    /// `Some(i)` rows: 0 = main, 1.. = children in display order.
    agent_focus: Option<usize>,
    /// Painted agent-row hit rects (C3-04), rebuilt each frame.
    agent_hits: Vec<(Rect, AgentTarget)>,
    /// Root session currently watched for child activity (A8), if any.
    watched_root: Option<SessionKey>,
    /// Last throttled `list_children` poll for the retained parent
    /// while a child is displayed. The snapshot cannot name a sibling
    /// the catalog has not listed yet, so discovering one takes an
    /// explicit ask; this bounds how often refresh asks.
    parent_children_listed_at: Option<Instant>,
    /// Last throttled missing-child listing attempt, so a persistently
    /// missing child summary does not pay a `list_children` RPC on
    /// every refresh.
    missing_children_listed_at: Option<Instant>,
    /// Last failed child-watch enable (root, when), throttling its
    /// retry to once a second instead of one refused RPC per refresh.
    child_watch_enable_failed_at: Option<(SessionKey, Instant)>,
    /// Consecutive `list_children` failures for the watched root,
    /// reset on success (audit2 #109); logged on the first failure
    /// and every 60th after that so a persistently failing listing
    /// is visible without flooding the log.
    child_listing_failures: u32,
    /// Server files matching the `@reference` being typed: the query they
    /// answer, the query last asked for, and the entries.
    mention_files: (String, String, Vec<harness_api::FsEntry>),
    /// The in-flight debounced mention lookup, aborted by the next query.
    mention_lookup: Option<tokio::task::AbortHandle>,
    /// The last failed mention lookup: (query, message).
    mention_error: Option<(String, String)>,
    /// Drafts edited since their last save, and when each save is due.
    draft_saves: BTreeMap<SessionKey, Instant>,
    /// The session whose open is in flight in the background, if any.
    /// Keyed by session so a stale open completion for another
    /// session cannot hide this one's indicator.
    opening: Option<SessionKey>,
    /// Where the prompt cursor is painted this frame.
    soft_cursor: Option<ratatui::layout::Position>,
    /// The first idle Ctrl+C arms exit; only a second press quits.
    exit_armed: bool,
    /// When the first Esc armed draft-clearing; a second within 800 ms clears.
    esc_armed: Option<Instant>,
    /// Scroll offset of the help list.
    help_scroll: usize,
    /// Scroll offset of the status overlay body.
    status_scroll: usize,
    /// The composer input width recorded each frame, for visual-row caret
    /// movement between logical lines.
    composer_width: usize,
}

fn arc_ptr_eq<T: ?Sized>(left: &Arc<T>, right: &Arc<T>) -> bool {
    Arc::ptr_eq(left, right)
}

fn arc_opt_ptr_eq<T: ?Sized>(left: &Option<Arc<T>>, right: &Option<Arc<T>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

/// Whether two snapshots differ in any field the draw path paints.
/// `server_now_ms` and `publication_revision` move on every publish
/// without changing a cell, so they are excluded; everything else that
/// reaches the screen (revisions, catalogues, jobs, notices inputs)
/// counts. Arc fields compare by identity: a republished allocation is
/// conservatively a change, a cloned Arc is not.
fn snapshot_painted_changed(
    previous: &Option<Arc<ServerSnapshot>>,
    next: &Option<Arc<ServerSnapshot>>,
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
        || !arc_opt_ptr_eq(&previous.active, &next.active)
        || !arc_opt_ptr_eq(&previous.turn_work, &next.turn_work)
        || previous.queue != next.queue
        || previous.revert_phase != next.revert_phase
        || previous.jobs != next.jobs
        || previous.goal != next.goal
        || previous.live_revision != next.live_revision
        || !arc_opt_ptr_eq(&previous.live, &next.live)
        || previous.compaction != next.compaction
        || previous.capabilities != next.capabilities
        || previous.prompt_policy != next.prompt_policy
        || previous.child_activity != next.child_activity
}

/// Whether a terminal event can change what is painted. Pointer motion
/// alone must not redraw (any-motion tracking would burn CPU on every
/// move); presses, drags, wheel, keys, resizes and pastes do.
fn event_needs_draw(event: &Event) -> bool {
    match event {
        Event::Mouse(mouse) => mouse.kind != MouseEventKind::Moved,
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::FocusGained => true,
        Event::FocusLost => false,
        _ => true,
    }
}

/// Outcome for a closed update channel: a stopped client service is an
/// error, not a silent exit. `main` prints it after the terminal drops.
fn service_stopped_error() -> anyhow::Error {
    crate::log::append("event loop ended: update stream closed");
    anyhow::anyhow!("the client service stopped unexpectedly")
}

/// Applies a child-watch disable outcome: success clears the recorded
/// root and lets the caller proceed; failure keeps the old root recorded
/// (and logs), so the next refresh retries the disable. Returns whether
/// the caller may proceed.
fn settle_child_watch_disable(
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
fn select_launch_server(app: &mut App, service: &mut ClientService, server: ServerId) {
    if let Err(error) = service.coordinator_mut().select_server(server) {
        crate::log::append(&format!("launch server selection failed: {error}"));
        app.notice_error(format!(
            "Could not select the launch server · {error} (details in margarita.log)"
        ));
    }
}

/// Grace granted to the exit flush before effects are aborted
/// (audit2 #113): a 2-second base plus 50 ms per flushed draft/model
/// write, capped at 10 seconds. A write blocked on the storage
/// queue drains as the worker works through queued entries, so the
/// budget scales with how much was flushed instead of being a flat
/// 2 seconds that a full queue could outlast.
fn exit_flush_grace(flushed_writes: usize) -> Duration {
    let millis = 2_000u64
        .saturating_add((flushed_writes as u64).saturating_mul(50))
        .min(10_000);
    Duration::from_millis(millis)
}

/// Exit flush shared by every run-loop exit (normal, service stop,
/// draw/input failure): flush due drafts and pending-model saves
/// under a bounded grace before aborting remaining effects, so a
/// failure exit loses no more than a normal exit would.
async fn flush_on_exit(app: &mut App, effects: &mut JoinSet<Completion>) {
    let flushed_writes = app.draft_saves.len() + app.pending_model_saves.len();
    app.flush_due_drafts(effects, true);
    app.flush_pending_models(effects);
    let grace = exit_flush_grace(flushed_writes);
    let timed_out = tokio::time::timeout(grace, async {
        while effects.join_next().await.is_some() {}
    })
    .await
    .is_err();
    if timed_out && flushed_writes > 0 {
        crate::log::append(&format!(
            "exit flush timed out after {grace:?} with {flushed_writes} draft/model writes outstanding; aborting remaining effects"
        ));
    }
    effects.abort_all();
    while effects.join_next().await.is_some() {}
}

pub(crate) async fn run(
    terminal: &mut DefaultTerminal,
    service: &mut ClientService,
    server: ServerId,
    location: LocationKey,
    launch: crate::startup::Conversation,
    storage: storage_redb::StorageHandle,
) -> Result<()> {
    let mut app = App::new(launch.session.clone(), Some(storage));
    app.working_directory = location.as_str().to_owned();
    app.home = Some((location.clone(), server));
    app.new_choice_target = app.home.clone();
    // A blank launch still owns the selected server: overview creation and
    // restart recovery capture their navigation intent against it.
    if launch.overview {
        app.route = Route::Overview;
        app.fresh = false;
    }
    if let Some(notice) = launch.notice {
        app.notice_info(notice);
    }
    select_launch_server(&mut app, service, server);
    if let Some(model) = launch.model {
        if let Some(session) = &launch.session {
            app.pending_model_saves.insert(session.clone());
            app.pending_models.insert(session.clone(), model);
        } else {
            app.new_choice.model = Some(model);
            app.new_choice.model_source = NewModelSource::Cli;
        }
    }
    let mut events = EventStream::new();
    let mut updates = service.subscribe();
    let mut effects = JoinSet::new();
    run_loop(
        &mut app,
        terminal,
        service,
        server,
        location,
        launch.prompt.map(|prompt| (launch.session.clone(), prompt)),
        &mut events,
        &mut updates,
        &mut effects,
    )
    .await
}

/// The event loop behind `run`, over an injected event stream and
/// update receiver so tests can drive a real error exit (a closed
/// update channel) with a draft outstanding. `run` supplies the
/// terminal's crossterm event stream and the service subscription.
#[allow(clippy::too_many_arguments)]
async fn run_loop<B, E>(
    app: &mut App,
    terminal: &mut ratatui::Terminal<B>,
    service: &mut ClientService,
    server: ServerId,
    location: LocationKey,
    launched_prompt: Option<(Option<SessionKey>, String)>,
    events: &mut E,
    updates: &mut tokio::sync::broadcast::Receiver<Arc<ServerSnapshot>>,
    effects: &mut JoinSet<Completion>,
) -> Result<()>
where
    B: ratatui::backend::Backend + std::io::Write,
    B::Error: std::error::Error + Send + Sync + 'static,
    E: futures_util::StreamExt<Item = std::io::Result<Event>> + Unpin,
{
    app.refresh(service, server).await;
    let mut resumed_prompt = None;
    if let Some((session, prompt)) = launched_prompt {
        if let Some(session) = session {
            resumed_prompt = Some((session, prompt));
        } else {
            app.overview_editor.set_text(prompt);
            app.overview_literal = true;
            app.overview_focused = true;
            if let Err(error) = app
                .overview_key(
                    service,
                    effects,
                    server,
                    &location,
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                )
                .await
            {
                app.notice_error(error.to_string());
            }
        }
    }
    let mut needs_draw = true;
    let mut loop_reason = "user exit";
    let mut exit_error: Option<anyhow::Error> = None;
    loop {
        app.flush_due_drafts(effects, false);
        app.flush_pending_models(effects);
        app.drive_new_location(service, effects);
        if resumed_prompt
            .as_ref()
            .is_some_and(|(session, _)| app.session.as_ref() == Some(session))
        {
            if let Some((session, prompt)) = resumed_prompt.take() {
                if let Some(epoch) = app.snapshot.as_ref().map(|snapshot| snapshot.epoch) {
                    if let Err(error) = app
                        .stage_initial_prompt(service, session, epoch, prompt, true)
                        .await
                    {
                        app.notice_error(error.to_string());
                    }
                }
            }
        }
        if let Err(error) = app.send_new_prompt(service, effects).await {
            app.notice_error(error.to_string());
            needs_draw = true;
        }
        app.retire_notice();
        if std::mem::take(&mut needs_draw) {
            if let Err(error) = draw(terminal, app) {
                loop_reason = "draw failed";
                exit_error = Some(error);
                break;
            }
        }
        tokio::select! {
            () = live_redraw(app.next_wakeup()) => {
                needs_draw = true;
            }
            () = draft_deadline(app.next_draft_deadline()) => {
                // The loop top flushes due drafts; a draft deadline is
                // storage work, never a reason to repaint by itself.
            }
            event = events.next() => {
                let Some(event) = event else {
                    loop_reason = "input stream ended";
                    break;
                };
                let event = match event.context("read terminal input") {
                    Ok(event) => event,
                    Err(error) => {
                        loop_reason = "input read failed";
                        exit_error = Some(error);
                        break;
                    }
                };
                if event_needs_draw(&event) {
                    needs_draw = true;
                }
                match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                            match app.ctrl_c(service, effects).await {
                                Ok(CtrlC::Exit) => break,
                                Ok(CtrlC::Handled) => {}
                                Err(error) => app.notice_error(error.to_string()),
                            }
                            continue;
                        }
                        app.disarm_exit();
                        if let Err(error) = app.key(service, effects, server, &location, key).await {
                            app.notice_error(error.to_string());
                        }
                        app.request_mention_files(service, effects);
                    }
                    Event::Mouse(mouse) if mouse.kind != MouseEventKind::Moved => {
                        app.mouse(service, effects, mouse).await;
                    }
                    Event::Paste(text) => app.paste(service, &text).await,
                    Event::FocusGained => {
                        app.focused = true;
                        needs_draw = true;
                    }
                    Event::FocusLost => {
                        app.focused = false;
                    }
                    Event::Resize(..) => {
                        app.selection = None;
                    }
                    _ => {}
                }
            }
            update = updates.recv() => {
                match update {
                    Ok(_) | Err(RecvError::Lagged(_)) => {
                        // A streaming turn emits bursts of updates. Every one
                        // already queued describes state the next refresh
                        // reads anyway, so one refresh and one frame cover
                        // them all instead of a repaint per delta.
                        let mut closed = false;
                        loop {
                            match updates.try_recv() {
                                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                                Err(TryRecvError::Empty) => break,
                                Err(TryRecvError::Closed) => {
                                    closed = true;
                                    break;
                                }
                            }
                        }
                        if closed {
                            loop_reason = "update stream closed";
                            exit_error = Some(service_stopped_error());
                            break;
                        }
                        app.refresh(service, server).await;
                        if std::mem::take(&mut app.refresh_dirty) {
                            needs_draw = true;
                        }
                    }
                    Err(RecvError::Closed) => {
                        loop_reason = "update stream closed";
                        exit_error = Some(service_stopped_error());
                        break;
                    }
                }
            }
            Some(result) = effects.join_next_with_id(), if !effects.is_empty() => {
                match result {
                    Ok((task, completion)) => {
                        app.settling.remove(&task);
                        app.complete(service, completion).await;
                        needs_draw = true;
                    }
                    Err(error) => {
                        app.task_failed(error);
                        // A failed effect may only have changed the notice,
                        // but that notice must reach the screen.
                        needs_draw = true;
                    }
                }
                app.refresh(service, server).await;
            }
        }
    }
    crate::log::append(&format!("event loop ended: {loop_reason}"));
    // Flush pending drafts (bounded, so a quick exit cannot hang) before
    // retiring unfinished operations; the registry stops its client
    // workers after the terminal is restored. The grace scales with
    // the number of writes flushed (see `exit_flush_grace`); writes
    // already queued in storage survive an abort, but a write still
    // blocked on sending into a full queue does not, so a timeout
    // with writes outstanding is logged instead of silent. Every exit
    // reaches this flush, including failure exits carrying an error.
    flush_on_exit(app, effects).await;
    match exit_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// `strings.notices.session.exitHint('Ctrl+C')`.
const EXIT_HINT: &str = "Press Ctrl+C again to exit · sessions keep running";

/// Notice tone: errors paint red and linger; everything else is dim.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Tone {
    #[default]
    Info,
    Error,
}

/// A status notice: text plus explicit tone (never keyword-matched).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Notice {
    pub(crate) text: String,
    pub(crate) tone: Tone,
}

impl Notice {
    pub(crate) fn info(text: String) -> Self {
        Self {
            text,
            tone: Tone::Info,
        }
    }
    pub(crate) fn error(text: String) -> Self {
        Self {
            text,
            tone: Tone::Error,
        }
    }
    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    fn clear(&mut self) {
        self.text.clear();
        self.tone = Tone::Info;
    }
}

/// An idle gap shorter than this between agent steps is the same turn.
const TURN_IDLE_GRACE: Duration = Duration::from_secs(3);
/// The throbber keeps a named activity at least this long, so a burst of
/// short calls reads as one steady status instead of flickering wording.
const ACTIVITY_HOLD: Duration = Duration::from_secs(4);
/// How long typing must pause before the draft is written to disk.
const DRAFT_SAVE_DELAY: Duration = Duration::from_millis(300);

/// `showNotice` lifetimes from the reference controller.
const NOTICE_LIFETIME: Duration = Duration::from_millis(3500);
const ERROR_NOTICE_LIFETIME: Duration = Duration::from_secs(8);

/// The activity the throbber is currently naming.
#[derive(Clone, Copy, Debug)]
struct HeldActivity {
    activity: Option<margarita_ui::throbber::Activity>,
    since: Instant,
}

/// What one Ctrl+C press did.
enum CtrlC {
    /// The press interrupted, cleared or armed; the program keeps running.
    Handled,
    /// The second idle press: leave the program.
    Exit,
}

/// Paints one frame inside a synchronized update (DEC mode 2026), so the
/// terminal presents the whole frame at once instead of showing the cells
/// ratatui rewrites mid-frame. Terminals without the mode ignore it.
fn draw<B>(terminal: &mut ratatui::Terminal<B>, app: &mut App) -> Result<()>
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
    app.soft_cursor = None;
    let drawn = terminal
        .draw(|frame| {
            app.render(frame);
            if let Some(at) = app.soft_cursor {
                if let Some(cell) = frame.buffer_mut().cell_mut(at) {
                    cell.modifier.insert(ratatui::style::Modifier::REVERSED);
                }
            }
            if let Some(selection) = &app.selection {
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
            app.selection.is_some().then(|| frame.buffer.clone())
        });
    {
        let backend = terminal.backend_mut();
        crossterm::execute!(backend, EndSynchronizedUpdate)?;
    }
    let captured = drawn?;
    app.changes_covering = app.changes_open && app.transcript_area.is_empty();
    // Selected text is read back from exactly what was painted.
    app.last_frame = captured;
    Ok(())
}

/// Waits for the next draft-save deadline, or forever when none is due.
/// Kept separate from `live_redraw` so a storage deadline never forces
/// a repaint the way a visual wakeup does.
async fn draft_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
        None => std::future::pending().await,
    }
}

async fn live_redraw(interval: Option<Duration>) {
    match interval {
        Some(interval) => tokio::time::sleep(interval).await,
        None => std::future::pending().await,
    }
}

/// Maps a wheel event to the row direction used by `TranscriptView::scroll`.
/// Positive rows move toward older content, matching `PageUp`.
fn wheel_rows(kind: MouseEventKind) -> Option<i64> {
    match kind {
        MouseEventKind::ScrollUp => Some(3),
        MouseEventKind::ScrollDown => Some(-3),
        _ => None,
    }
}

impl App {
    fn new(initial: Option<SessionKey>, storage: Option<storage_redb::StorageHandle>) -> Self {
        let fresh = initial.is_none();
        Self {
            route: Route::Overview,
            overlay_base: None,
            working_directory: String::new(),
            session: None,
            initial,
            overview: SessionOverviewView::new(),
            overview_editor: Editor::new(),
            overview_revision: 0,
            overview_literal: false,
            overview_project: None,
            overview_focused: fresh,
            fresh,
            new_choice: NewChoice::default(),
            new_choice_target: None,
            new_choices: BTreeMap::new(),
            new_snapshot: None,
            new_location_reads: BTreeSet::new(),
            new_location_failed_reads: BTreeSet::new(),
            was_choosing_new: false,
            last_new_target: None,
            create_baseline: None,
            pending_unknown_create: None,
            pending_fork: None,
            new_editors: BTreeMap::new(),
            home: None,
            send_new_draft: None,
            jobs: JobsView::new(),
            snapshot: None,
            detail: None,
            activity_started: None,
            welcome_cache: None,
            last_progress: None,
            painted_stall: 0,
            last_stall_paint: None,
            refresh_dirty: false,
            focused: true,
            changes_covering: false,
            slash_cache_key: 0,
            slash_cache: Vec::new(),
            frame_queued: None,
            frame_goal_badge: None,
            server_clock: None,
            done_line: None,
            reduced_motion: std::env::var_os("MARGARITA_REDUCED_MOTION").is_some(),
            drafts: BTreeMap::new(),
            submitted: BTreeMap::new(),
            compaction_requests: BTreeSet::new(),
            settling: BTreeMap::new(),
            #[cfg(test)]
            counters: RuntimeCounters::default(),
            storage,
            requests: crate::requests::RequestInbox::default(),
            transcript: TranscriptView::new(),
            parent: None,
            restoring_parent: None,
            transcript_area: Rect::default(),
            overlay_area: Rect::default(),
            footer_hits: Vec::new(),
            detailed: false,
            search: String::new(),
            changes: ChangesPanel::new(),
            changes_open: false,
            changes_focused: false,
            creating: false,
            interaction_pending: BTreeSet::new(),
            pending_interrupts: BTreeMap::new(),
            interrupt_press: 0,
            queue_selection: None,
            queue_confirm: None,
            queue_pending: false,
            permission_policy: None,
            usage_limits: None,
            loading_older: false,
            notice: Notice::default(),
            exit_armed: false,
            esc_armed: None,
            help_scroll: 0,
            status_scroll: 0,
            composer_width: 0,
            notice_shown: None,
            pending_models: BTreeMap::new(),
            pending_model_saves: BTreeSet::new(),
            pending_model_save_inflight: BTreeSet::new(),
            pending_model_loads: BTreeSet::new(),
            greetings: BTreeMap::new(),
            recent_greetings: Vec::new(),
            fresh_greeting: margarita_ui::welcome::greeting(&[]),
            completion_index: 0,
            completion_dismissed: None,
            selection: None,
            last_frame: None,
            last_error_seen: None,
            idle_since: None,
            held_activity: None,
            activity_clock: None,
            soft_cursor: None,
            mention_files: (String::new(), String::new(), Vec::new()),
            mention_lookup: None,
            mention_error: None,
            draft_saves: BTreeMap::new(),
            opening: None,
            agent_focus: None,
            agent_hits: Vec::new(),
            watched_root: None,
            parent_children_listed_at: None,
            missing_children_listed_at: None,
            child_watch_enable_failed_at: None,
            child_listing_failures: 0,
        }
    }

    async fn refresh(&mut self, service: &mut ClientService, server: ServerId) {
        #[cfg(test)]
        {
            self.counters.refreshes = self.counters.refreshes.saturating_add(1);
        }
        let overview_changed = service.coordinator_mut().refresh_overview();
        for snapshot in service.coordinator().servers().snapshots() {
            self.overview
                .note_server_now(snapshot.server, snapshot.server_now_ms);
        }
        if overview_changed {
            self.overview.sync(service.coordinator().overview());
        }
        let display_server = self.session.as_ref().map_or(server, SessionKey::server);
        let next = service.snapshot(display_server);
        let changed = match (&self.snapshot, &next) {
            (Some(previous), Some(next)) => {
                previous.transcript_revision != next.transcript_revision
                    || previous.shell_output_revision != next.shell_output_revision
                    || previous.epoch != next.epoch
            }
            (None, None) => false,
            _ => true,
        };
        let painted_changed = overview_changed || snapshot_painted_changed(&self.snapshot, &next);
        if painted_changed {
            self.refresh_dirty = true;
            // Painted cells move under a live selection; drop it rather
            // than copy from a frame that no longer matches the screen.
            self.selection = None;
        }
        // A new epoch or a different server invalidates every press
        // recorded against the old snapshot. The disconnect-to-None
        // then reconnect-on-a-new-epoch gap (previous snapshot
        // missing here) is closed by the press-time epoch check in
        // note_pending_interrupts, which runs against the new
        // snapshot below.
        if self
            .snapshot
            .as_ref()
            .zip(next.as_ref())
            .is_some_and(|(previous, next)| {
                previous.epoch != next.epoch || previous.server != next.server
            })
        {
            self.pending_interrupts.clear();
            self.close_changes();
            self.close_overlay();
            self.queue_selection = None;
            self.queue_confirm = None;
        }
        if let Some(session) = &self.session {
            let previous = compaction::phase(self.snapshot.as_deref(), session);
            let current = compaction::phase(next.as_deref(), session);
            if previous != current {
                self.refresh_dirty = true;
            }
            if previous != current && matches!(self.route, Route::Conversation) {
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
        self.snapshot = next;
        self.note_pending_interrupts();
        self.refresh_parent_jobs();
        let resolved = match self.snapshot.as_deref() {
            Some(snapshot) => self.requests.sync(
                crate::requests::InboxSource {
                    sessions: &snapshot.sessions,
                    permissions: &snapshot.permissions,
                    forms: &snapshot.forms,
                    location_forms: &snapshot.location_forms,
                },
                self.session.as_ref(),
            ),
            None => self.requests.sync(
                crate::requests::InboxSource {
                    sessions: &[],
                    permissions: &[],
                    forms: &[],
                    location_forms: &[],
                },
                self.session.as_ref(),
            ),
        };
        if resolved {
            self.refresh_dirty = true;
        }
        if resolved && matches!(self.route, Route::Question(_) | Route::Permission(_)) {
            self.close_overlay();
        }
        // Present a foreground request when it first arrives, but never take
        // the reader out of a typed prompt or an open overlay.
        if !resolved
            && matches!(self.route, Route::Conversation)
            && self.overlay_base.is_none()
            && self.draft_is_empty()
        {
            if let Some(session) = self.session.clone() {
                if let Some(key) = self
                    .requests
                    .first_visible_for(&session)
                    .map(|request| request.key.clone())
                {
                    self.open_request(&key);
                }
            }
        }
        self.sync_new_location(service);
        // The server reports a brief idle between agent steps. Only a gap
        // longer than the grace period starts a new turn; otherwise the
        // throbber keeps its start time, seed and wording.
        if let Some(snap) = self.snapshot.as_deref() {
            self.server_clock = Some((snap.server_now_ms, Instant::now()));
        }
        let usage_changed = self
            .session
            .as_ref()
            .zip(self.snapshot.as_deref())
            .is_some_and(|(session, snap)| {
                snap.active.as_ref().is_some_and(|active| {
                    &active.key == session && active.usage.current_turn.is_some()
                })
            });
        if changed || usage_changed {
            self.last_progress = Some(Instant::now());
        }
        if matches!(
            self.session_activity(),
            Some(SessionActivity::Busy | SessionActivity::Retry { .. })
        ) {
            if self
                .idle_since
                .take()
                .is_some_and(|since| since.elapsed() > TURN_IDLE_GRACE)
            {
                self.activity_started = None;
                self.held_activity = None;
                self.done_line = None;
            }
            if self.activity_started.is_none() {
                self.last_progress = Some(Instant::now());
                self.done_line = None;
            }
            self.activity_started.get_or_insert_with(Instant::now);
        } else {
            self.idle_since.get_or_insert_with(Instant::now);
            if self
                .idle_since
                .is_some_and(|since| since.elapsed() > TURN_IDLE_GRACE)
                && self.activity_started.is_some()
                && self.done_line.is_none()
            {
                self.done_line = self.make_done_line();
            }
        }
        if matches!(self.route, Route::Jobs) {
            self.refresh_jobs();
        }
        self.sync_child_watch(service).await;
        if let Some(initial) = &self.initial {
            if self.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .any(|session| &session.key == initial)
                    || snapshot
                        .active
                        .as_ref()
                        .is_some_and(|active| &active.key == initial)
            }) {
                let initial = self.initial.take();
                if let Some(initial) = initial {
                    self.refresh_dirty = true;
                    if let Err(error) = self.open(service, initial).await {
                        self.notice_error(error.to_string());
                    }
                }
            }
        }
        // A parked Unknown creation resolves against reconciled
        // listings as they land here; never at outcome time alone.
        self.land_pending_unknown_create(service).await;
        self.land_pending_fork(service).await;
        if changed {
            self.project();
        }
    }

    /// Reference `key-router.ts`: Ctrl+C interrupts a running agent, else
    /// clears a non-empty composer, else arms exit; a second press exits.
    async fn ctrl_c(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<CtrlC> {
        let conversation = matches!(self.route, Route::Conversation);
        let running = conversation
            && matches!(
                self.session_activity(),
                Some(SessionActivity::Busy | SessionActivity::Retry { .. })
            );
        if running {
            self.exit_armed = false;
            if let Some(session) = self.session.clone() {
                self.interrupt(service, effects, session)?;
            }
            return Ok(CtrlC::Handled);
        }
        let has_draft = conversation
            && self
                .session
                .as_ref()
                .and_then(|session| self.drafts.get(session))
                .is_some_and(|draft| !draft.editor.text().is_empty());
        if has_draft {
            self.exit_armed = false;
            self.edit(service, |editor| {
                editor.set_text(String::new());
                true
            });
            return Ok(CtrlC::Handled);
        }
        if self.exit_armed {
            return Ok(CtrlC::Exit);
        }
        self.exit_armed = true;
        self.notice_info(EXIT_HINT);
        Ok(CtrlC::Handled)
    }

    /// Any other key disarms the exit and retires its hint.
    fn disarm_exit(&mut self) {
        self.esc_armed = None;
        if std::mem::take(&mut self.exit_armed) && self.notice.text == EXIT_HINT {
            self.notice.clear();
        }
    }

    /// Steadies the observed activity: a newly named activity shows at once,
    /// but whatever is shown stays for at least [`ACTIVITY_HOLD`].
    fn steady_activity(
        &mut self,
        observed: Option<margarita_ui::throbber::Activity>,
    ) -> Option<margarita_ui::throbber::Activity> {
        let now = Instant::now();
        let held = self.held_activity.get_or_insert(HeldActivity {
            activity: observed,
            since: now,
        });
        // A real activity is only ever replaced by another real one, and
        // only after it has been shown for a while; it never falls back to
        // a filler verb mid-turn.
        let switch = observed.is_some()
            && held.activity != observed
            && (held.activity.is_none() || held.since.elapsed() >= ACTIVITY_HOLD);
        if switch {
            *held = HeldActivity {
                activity: observed,
                since: now,
            };
        }
        held.activity
    }

    /// Announces a new server error once and retires every notice after
    /// the reference lifetime (errors linger longer).
    fn retire_notice(&mut self) {
        let error = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.last_error.clone());
        if error != self.last_error_seen {
            if let Some(text) = &error {
                self.notice_error(text.clone());
            }
            self.last_error_seen = error;
        }
        if self.notice.is_empty() {
            self.notice_shown = None;
            return;
        }
        let fresh = self
            .notice_shown
            .as_ref()
            .is_none_or(|(text, _)| text != &self.notice.text);
        if fresh {
            self.notice_shown = Some((self.notice.text.clone(), Instant::now()));
            return;
        }
        if self.notice_remaining().is_some_and(|left| left.is_zero()) {
            self.notice.clear();
            self.notice_shown = None;
            // A retired exit hint also disarms, as in the reference.
            self.exit_armed = false;
        }
    }

    fn notice_remaining(&self) -> Option<Duration> {
        let (_text, since) = self.notice_shown.as_ref()?;
        let lifetime = if self.notice.tone == Tone::Error {
            ERROR_NOTICE_LIFETIME
        } else {
            NOTICE_LIFETIME
        };
        Some(lifetime.saturating_sub(since.elapsed()))
    }

    /// The sooner of the next spinner frame and the current notice's expiry.
    /// Visual only: draft-save deadlines live in `next_draft_deadline` so
    /// storage work never forces a repaint.
    fn next_wakeup(&self) -> Option<Duration> {
        let wakeups = [self.activity_redraw(), self.notice_remaining()];
        wakeups.into_iter().flatten().min()
    }

    /// The next draft-save deadline, if any draft is waiting to be written.
    fn next_draft_deadline(&self) -> Option<Instant> {
        self.draft_saves.values().min().copied()
    }

    /// Rows the overlay body can show this frame (five fixed chrome rows
    /// around it); one before the first paint, so clamps stay safe.
    fn overlay_body_rows(&self) -> usize {
        usize::from(self.overlay_area.height.saturating_sub(5)).max(1)
    }

    /// Highest useful Help scroll offset: last line at the body's bottom.
    fn help_scroll_max(&self) -> usize {
        let commands = self
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
            .zip(self.session.as_ref())
            .and_then(|(snapshot, session)| snapshot.catalog_for(session))
            .and_then(|catalog| catalog.commands.loaded())
            .unwrap_or_default();
        let (hidden_commands, hidden_keys) = self.help_unavailable();
        let rows = crate::help::rows(
            commands,
            &crate::help::Unavailable {
                commands: &hidden_commands,
                keys: &hidden_keys,
            },
        );
        let width = if self.overlay_area.width > 0 {
            self.overlay_area.width
        } else {
            self.transcript_area.width
        };
        let lines = if width >= 80 {
            rows.len().div_ceil(3).max(1)
        } else {
            rows.len()
        };
        lines.saturating_sub(self.overlay_body_rows())
    }

    /// Highest useful Status scroll offset, from the same rows the
    /// status overlay paints (an upper bound for the MCP section).
    fn status_scroll_max(&self) -> usize {
        let Some(snapshot) = &self.snapshot else {
            return 0;
        };
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| Some(&summary.key) == self.session.as_ref())
        else {
            return 0;
        };
        let mut lines = 5
            + usize::from(summary.archived)
            + usize::from(!snapshot.children_of(&summary.key).is_empty())
            + usize::from(
                self.pending_models.contains_key(&summary.key) || summary.pending_model.is_some(),
            )
            + usize::from(summary.pending_agent.is_some())
            + usize::from(
                self.permission_policy
                    .as_ref()
                    .is_some_and(|policy| policy.session == summary.key),
            )
            + 2;
        lines += snapshot
            .catalog_for(&summary.key)
            .map_or(1, |catalog| catalog.mcp_servers.items.len() + 2)
            .max(1);
        if !snapshot.diagnostics.is_empty() {
            lines += 2 + snapshot.diagnostics.len();
        }
        lines.saturating_sub(self.overlay_body_rows())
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
    fn effective_pending_model(&self, session: &SessionKey) -> Option<ModelRef> {
        self.pending_models.get(session).cloned().or_else(|| {
            self.snapshot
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
    fn effective_pending_agent(&self, session: &SessionKey) -> Option<String> {
        self.snapshot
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
    fn task_failed(&mut self, error: tokio::task::JoinError) {
        // A dead dispatch never sends its completion, so release what it
        // held here; otherwise its guard flag stays set until restart.
        if let Some(Settling { session, kind }) = self.settling.remove(&error.id()) {
            match (kind, &session) {
                (SettlingKind::Draft { compaction }, Some(session)) => {
                    self.release_settling(session, compaction);
                }
                (SettlingKind::Creating, _) => self.creating = false,
                (SettlingKind::Queue, _) => self.queue_pending = false,
                (SettlingKind::Interaction, Some(session)) => {
                    self.interaction_pending.remove(session);
                }
                (SettlingKind::LoadingOlder, _) => self.loading_older = false,
                (SettlingKind::Opening, Some(session)) => {
                    if self.opening.as_ref() == Some(session) {
                        self.opening = None;
                    }
                }
                (SettlingKind::RewindPreview { ticket }, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.route {
                        if view.review().session() == session {
                            view.fail_preview(&ticket, "preview task failed".to_owned());
                        }
                    }
                }
                (SettlingKind::RewindStage, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.route {
                        if view.review().session() == session {
                            view.finish_stage();
                        }
                    }
                }
                (SettlingKind::RewindCommit, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.route {
                        if view.review().session() == session {
                            view.finish_commit();
                        }
                    }
                }
                (SettlingKind::RewindClear, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.route {
                        if view.review().session() == session {
                            view.finish_clear();
                        }
                    }
                }
                (SettlingKind::RewindRemove, Some(session)) => {
                    if let Route::Rewind(view) = &mut self.route {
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
                    if let Some(draft) = self.drafts.get_mut(session) {
                        let joined = if draft.editor.text().is_empty() {
                            restore
                        } else {
                            format!("{}\n{restore}", draft.editor.text())
                        };
                        draft.editor.set_text(joined);
                        draft.history = None;
                        draft.revision = draft.revision.wrapping_add(1);
                    }
                    self.schedule_draft_save(session.clone());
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
    fn release_settling(&mut self, session: &SessionKey, compaction: bool) {
        if compaction {
            self.compaction_requests.remove(session);
        }
        if let Some(draft) = self.drafts.get_mut(session) {
            draft.pending = false;
        }
    }

    /// Drops a background session's in-memory draft (and its greeting)
    /// once storage owns the disk copy, so visited sessions with large
    /// paste bodies do not accumulate for the process lifetime. The
    /// current session, a session with a save still due, and a session
    /// with a draft held pending are all kept; re-opening re-reads the
    /// stored draft.
    fn evict_saved_draft(&mut self, session: &SessionKey) {
        if self.session.as_ref() == Some(session) || self.draft_saves.contains_key(session) {
            return;
        }
        let evictable = self.drafts.get(session).is_some_and(|draft| !draft.pending);
        if evictable {
            self.drafts.remove(session);
            self.greetings.remove(session);
        }
    }

    /// Schedules a background draft save, taking the storage revision only
    /// when the save is flushed so a late write cannot beat a newer one.
    fn schedule_draft_save(&mut self, session: SessionKey) {
        if self.storage.is_some() {
            self.draft_saves
                .insert(session, Instant::now() + DRAFT_SAVE_DELAY);
        }
    }

    /// Spawns due (or, with `all`, every) pending draft saves. One pending
    /// save per session; the revision is taken here, at flush time.
    fn flush_due_drafts(&mut self, effects: &mut JoinSet<Completion>, all: bool) {
        let Some(storage) = self.storage.clone() else {
            self.draft_saves.clear();
            return;
        };
        let now = Instant::now();
        let due: Vec<SessionKey> = self
            .draft_saves
            .iter()
            .filter(|(_, due)| all || **due <= now)
            .map(|(session, _)| session.clone())
            .collect();
        for session in due {
            self.draft_saves.remove(&session);
            let Some(draft) = self.drafts.get_mut(&session) else {
                continue;
            };
            // The stored draft is the expanded text: a restart never
            // loses a collapsed paste.
            let text = expand_pastes(draft.editor.text(), &draft.pastes);
            let revision = storage.next_draft_revision();
            draft.storage_revision = revision;
            let scope = draft_store::scope(&session);
            let storage = storage.clone();
            effects.spawn(async move {
                let result = if text.is_empty() {
                    storage
                        .remove_draft(session.server(), scope.key(), revision)
                        .await
                        .map(|_| ())
                } else {
                    let record = draft_store::draft_record(&text, revision);
                    storage
                        .write_draft(session.server(), scope.key(), record)
                        .await
                        .map(|_| ())
                };
                Completion::DraftSaved {
                    session,
                    result: result.map_err(|error| error.to_string()),
                }
            });
        }
    }

    /// Pointer gestures, as in the reference app: a press starts a
    /// selection; a drag extends it and copies on release (auto-copy); a
    /// release without a drag is a click; a right click copies the
    /// selection, or pastes when nothing is selected. Wheels scroll.
    async fn mouse(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        mouse: crossterm::event::MouseEvent,
    ) {
        // C1-05 rect routing: while an overlay is open its rect owns the
        // pointer. Wheel over the transcript rect still scrolls it;
        // clicks/drags inside the overlay (and transcript clicks while
        // the overlay owns the base) never reach the conversation.
        let at = ratatui::layout::Position::new(mouse.column, mouse.row);
        let in_overlay = self.overlay_active()
            && !self.overlay_area.is_empty()
            && self.overlay_area.contains(at);
        if in_overlay {
            // C1-05: no row clicks yet (C3 adds them). Wheel inside the
            // overlay scrolls Help, the proving content.
            if let Some(rows) = wheel_rows(mouse.kind) {
                self.selection = None;
                if matches!(self.route, Route::Help) {
                    if rows > 0 {
                        self.help_scroll = self
                            .help_scroll
                            .saturating_add(rows as usize)
                            .min(self.help_scroll_max());
                    } else {
                        self.help_scroll = self
                            .help_scroll
                            .saturating_sub(rows.unsigned_abs() as usize);
                    }
                }
            }
            return;
        }
        if self.overlay_active() {
            // Outside the overlay: wheel over the transcript scrolls it;
            // clicks and drags on the transcript are ignored.
            if let Some(rows) = wheel_rows(mouse.kind) {
                let in_transcript =
                    !self.transcript_area.is_empty() && self.transcript_area.contains(at);
                if in_transcript && !self.changes_focused {
                    self.selection = None;
                    self.transcript.scroll(
                        rows,
                        self.transcript_area.width,
                        self.transcript_area.height,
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
                self.selection = Some(crate::selection::Selection::begin(at));
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(selection) = &mut self.selection {
                    selection.drag(at);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => match self.selection {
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
                    self.selection = None;
                }
                _ => {
                    self.selection = None;
                    self.click(service, effects, mouse.column, mouse.row).await;
                }
            },
            MouseEventKind::Down(MouseButton::Right) => {
                let text = self.selected_text();
                if text.trim().is_empty() {
                    match crate::clipboard::paste() {
                        Some(text) => self.paste(service, &text).await,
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
                    self.selection = None;
                }
            }
            kind => {
                if let Some(rows) = wheel_rows(kind) {
                    if matches!(self.route, Route::Conversation) && !self.changes_focused {
                        self.selection = None;
                        self.transcript.scroll(
                            rows,
                            self.transcript_area.width,
                            self.transcript_area.height,
                        );
                        if let Err(error) = self.maybe_load_older(service, effects) {
                            self.notice_error(error.to_string());
                        }
                    }
                }
            }
        }
    }

    fn selected_text(&self) -> String {
        match (&self.selection, &self.last_frame) {
            (Some(selection), Some(frame)) if selection.dragged() => selection.text(frame),
            _ => String::new(),
        }
    }

    /// A press and release in the same place: footer actions, the new-rows
    /// pill and transcript disclosure rows.
    async fn click(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        column: u16,
        row: u16,
    ) {
        let agent_target = self
            .agent_hits
            .iter()
            .find(|(rect, _)| rect.contains(ratatui::layout::Position::new(column, row)))
            .map(|(_, target)| target.clone());
        if let Some(target) = agent_target {
            match target {
                AgentTarget::Main => {
                    if let Err(error) = self.return_to_parent(service).await {
                        self.notice_error(error.to_string());
                    }
                }
                AgentTarget::Child(child_id) => {
                    let Some(root) = self.root_session_key() else {
                        return;
                    };
                    let child_key = SessionKey::new(root.server(), child_id);
                    if let Err(error) = self.open_child_session(service, &child_key).await {
                        self.notice_error(error.to_string());
                    }
                }
            }
            return;
        }
        let footer = self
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
        let area = self.transcript_area;
        let inside = column >= area.x
            && column < area.x.saturating_add(area.width)
            && row >= area.y
            && row < area.y.saturating_add(area.height);
        if matches!(self.route, Route::Conversation) && !self.changes_focused && inside {
            if self.transcript.pill_at(column, row) {
                self.transcript.jump_to_tail();
            } else {
                self.transcript.toggle_at(row);
            }
        }
    }

    /// Inserts pasted text into whatever is accepting text.
    async fn paste(&mut self, service: &mut ClientService, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text: String = text
            .chars()
            .filter(|&ch| !ch.is_control() || ch == '\n' || ch == '\t')
            .collect();
        match &mut self.route {
            Route::Search(editor) | Route::Export(editor) => {
                editor.insert(&text.replace(['\n', '\t'], " "));
            }
            Route::Catalog(picker) => picker.insert_query(&text),
            Route::History(view) => view.insert_query(&text),
            Route::Conversation if !self.changes_focused => {
                let chars = text.chars().count();
                if chars > PASTE_COLLAPSE_CHARS {
                    let session = self.session.clone();
                    if let Some(session) = session {
                        let placeholder = {
                            let draft = self.drafts.entry(session.clone()).or_default();
                            let number = draft.next_paste.max(1);
                            draft.next_paste = number.saturating_add(1);
                            draft.pastes.insert(number, text.clone());
                            paste_placeholder(number, chars)
                        };
                        self.edit_session(service, &session, |editor| editor.insert(&placeholder));
                        return;
                    }
                }
                self.edit(service, |editor| editor.insert(&text));
            }
            Route::Overview if !self.creating => {
                self.overview_focused = true;
                self.edit_overview(|editor| editor.insert(&text));
            }
            Route::Question(question) => {
                question.insert_text(&text);
            }
            _ => {}
        }
    }

    /// The open slash-command list for the current draft, if any.
    /// Whether typed `@` file references may search files on the
    /// visible harness. Agent mentions are a catalog surface, not file
    /// search, so they stay listed without it.
    fn file_search_supported(&self) -> bool {
        self.feature_reason(harness_api::Feature::FileSearch)
            .is_none()
    }

    pub(super) fn completion_items(&self) -> Vec<crate::completion::Item> {
        let Some(text) = self
            .session
            .as_ref()
            .and_then(|session| self.drafts.get(session))
            .map(|draft| draft.editor.text())
        else {
            return Vec::new();
        };
        if self.completion_dismissed.as_deref() == Some(text) {
            return Vec::new();
        }
        let server = self
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
            .zip(self.session.as_ref())
            .and_then(|(snapshot, session)| snapshot.catalog_for(session))
            .and_then(|catalog| catalog.commands.loaded())
            .unwrap_or_default();
        let cursor = self
            .session
            .as_ref()
            .and_then(|session| self.drafts.get(session))
            .map_or(text.len(), |draft| draft.editor.cursor());
        if client_core::file_reference::active_mention(text, cursor).is_some() {
            let agents = self
                .snapshot
                .as_ref()
                .zip(self.session.as_ref())
                .and_then(|(snapshot, session)| snapshot.catalog_for(session))
                .and_then(|catalog| catalog.agents.loaded())
                .map_or(&[][..], |agents| agents);
            let mention = client_core::file_reference::active_mention(text, cursor);
            let search_supported = self.file_search_supported();
            let files = if search_supported
                && mention
                    .as_ref()
                    .is_some_and(|mention| mention.path == self.mention_files.0)
            {
                &self.mention_files.2[..]
            } else {
                &[]
            };
            let mut items = crate::completion::mention_items(text, cursor, agents, files);
            if let Some(mention) = mention.as_ref().filter(|_| search_supported) {
                if mention.path == self.mention_files.1 && mention.path != self.mention_files.0 {
                    match &self.mention_error {
                        Some((query, message)) if *query == mention.path => {
                            items.push(crate::completion::Item {
                                label_match: None,
                                detail_match: None,
                                label: format!("File search failed: {message}"),
                                detail: String::new(),
                                insert: String::new(),
                                cursor: 0,
                                selectable: false,
                                is_path: false,
                            });
                        }
                        _ => items.push(crate::completion::Item {
                            label_match: None,
                            detail_match: None,
                            label: "Searching files…".to_owned(),
                            detail: String::new(),
                            insert: String::new(),
                            cursor: 0,
                            selectable: false,
                            is_path: false,
                        }),
                    }
                }
            }
            return items;
        }
        crate::completion::items(text, server)
    }

    /// Asks the server for files matching the `@reference` being typed,
    /// once per query, as Sandcat desktop does.
    fn request_mention_files(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let Some(draft) = self.drafts.get(&session) else {
            return;
        };
        let Some(mention) =
            client_core::file_reference::active_mention(draft.editor.text(), draft.editor.cursor())
        else {
            return;
        };
        if !self.file_search_supported() {
            return;
        }
        if mention.path.is_empty() || mention.path == self.mention_files.1 {
            return;
        }
        let Some(directory) = self
            .session_summary()
            .map(|summary| summary.location.clone())
        else {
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
        self.mention_files.1 = mention.path.clone();
        if let Some(previous) = self.mention_lookup.take() {
            previous.abort();
        }
        self.mention_error = None;
        let query = mention.path;
        let spawned = effects.spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let result = match handle.find_files(directory, query.clone()).await {
                Ok(Ok(entries)) => Ok(entries),
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.to_string()),
            };
            Completion::MentionFiles {
                session: session.clone(),
                query,
                result,
            }
        });
        self.mention_lookup = Some(spawned);
    }

    /// `routeCompletion`: Up/Down move, Tab or Enter accept, Esc dismisses.
    async fn completion_key(&mut self, service: &mut ClientService, key: KeyEvent) -> bool {
        let items = self.completion_items();
        if items.is_empty() {
            self.completion_index = 0;
            return false;
        }
        let selectable: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.selectable)
            .map(|(index, _)| index)
            .collect();
        let count = items.len();
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                if selectable.is_empty() {
                    return true;
                }
                let position = selectable
                    .iter()
                    .position(|index| *index >= self.completion_index.min(count - 1))
                    .unwrap_or(0);
                let next = if key.code == KeyCode::Up {
                    selectable[(position + selectable.len() - 1) % selectable.len()]
                } else {
                    selectable[(position + 1) % selectable.len()]
                };
                // Up from index 0 wraps via the position math above; when
                // the current row is the status row, Down lands on the
                // first selectable row.
                self.completion_index = next;
            }
            KeyCode::Esc => {
                self.completion_dismissed = self
                    .session
                    .as_ref()
                    .and_then(|session| self.drafts.get(session))
                    .map(|draft| draft.editor.text().to_owned());
            }
            KeyCode::Tab | KeyCode::Enter if plain => {
                let Some(item) = selectable
                    .iter()
                    .find_map(|index| {
                        items
                            .get(*index)
                            .filter(|_| *index >= self.completion_index || selectable.len() == 1)
                    })
                    .or_else(|| {
                        items
                            .get(self.completion_index.min(count - 1))
                            .filter(|item| item.selectable)
                    })
                else {
                    return true;
                };
                let insert = item.insert.clone();
                let caret = item.cursor;
                self.completion_index = 0;
                self.edit(service, |editor| {
                    *editor = Editor::new();
                    editor.insert(&insert);
                    editor.set_cursor(caret);
                    true
                });
            }
            _ => return false,
        }
        true
    }

    async fn steer(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        if self.draft_is_empty() && self.steer_next_queued(service, effects)? {
            return Ok(());
        }
        self.submit(service, effects, true).await
    }

    fn draft_ends_with_backslash(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|session| self.drafts.get(session))
            .is_some_and(|draft| {
                let text = draft.editor.text();
                let cursor = draft.editor.cursor();
                cursor > 0 && text[..cursor].ends_with('\\')
            })
    }

    fn draft_is_empty(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|session| self.drafts.get(session))
            .is_none_or(|draft| draft.editor.text().is_empty())
    }

    fn session_activity(&self) -> Option<&SessionActivity> {
        let session = self.session.as_ref()?;
        let snapshot = self.snapshot.as_ref()?;
        if snapshot.status != runtime::ConnectionStatus::Ready {
            return None;
        }
        snapshot
            .sessions
            .iter()
            .find(|summary| &summary.key == session)
            .map(|summary| &summary.activity)
    }

    /// Records a freshly dispatched interrupt press and returns its
    /// identity. The deadline and the snapshot epoch observed now
    /// bound and qualify the wait for confirmation.
    fn track_pending_interrupt(&mut self, session: SessionKey) -> u64 {
        self.interrupt_press = self.interrupt_press.wrapping_add(1);
        let press = self.interrupt_press;
        self.pending_interrupts.insert(
            session,
            PendingInterrupt {
                press,
                deadline: Instant::now() + PENDING_INTERRUPT_TIMEOUT,
                epoch: self.snapshot.as_deref().map(|snapshot| snapshot.epoch),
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
    fn note_pending_interrupts(&mut self) {
        if self.pending_interrupts.is_empty() {
            return;
        }
        let now = Instant::now();
        // `None` settles silently (absent session, epoch change);
        // `Some` carries the notice a confirmed or expired press shows.
        let mut resolved: Vec<(SessionKey, Option<Notice>)> = Vec::new();
        let ready = self
            .snapshot
            .as_deref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready);
        for (key, pending) in &self.pending_interrupts {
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
            self.pending_interrupts.remove(&key);
            if let Some(text) = text {
                if self.session.as_ref() == Some(&key) {
                    self.notice = text;
                }
            }
        }
    }

    /// Done-line facts for the just-finished turn (C2-07); None without a start.
    fn make_done_line(&self) -> Option<margarita_ui::throbber::Facts> {
        let instant = self.activity_started?;
        let started = self.turn_started_ms(instant);
        let elapsed = margarita_ui::throbber::now_ms().saturating_sub(started);
        let last = self
            .session_summary()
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
            reduced_motion: self.reduced_motion,
            ascii: false,
            label_override: None,
            stall: 0,
        })
    }

    /// Turn start in local epoch ms: from the server's busy_ms when reported
    /// (converted through the refresh server clock), else the local instant.
    fn turn_started_ms(&self, instant: Instant) -> u128 {
        let busy_ms = self
            .session_summary()
            .and_then(|summary| summary.busy_ms)
            .filter(|value| value.is_finite() && *value >= 0.0);
        if let (Some(busy), Some((server_now, at))) = (busy_ms, self.server_clock) {
            let server_estimate = server_now as f64 + at.elapsed().as_millis() as f64;
            let started_server = server_estimate - busy;
            let local_now = margarita_ui::throbber::now_ms() as f64;
            let elapsed_since_start = (server_estimate - started_server).max(0.0);
            return (local_now - elapsed_since_start).max(0.0) as u128;
        }
        margarita_ui::throbber::now_ms().saturating_sub(instant.elapsed().as_millis())
    }

    /// Current stall target and smoothed painted value (C2-07). The
    /// smoothing step scales with the time since the last stall paint,
    /// so a stalled frame rate cannot stall the fade itself.
    fn stall_now(&mut self) -> u64 {
        let target = self.last_progress.map_or(0, |since| {
            margarita_ui::throbber::stall_weight(since.elapsed().as_millis(), self.reduced_motion)
        });
        let now = Instant::now();
        let elapsed_ms = self
            .last_stall_paint
            .map_or(u128::from(SPINNER_FRAME_MS), |paint| {
                now.duration_since(paint).as_millis()
            });
        self.last_stall_paint = Some(now);
        self.painted_stall =
            margarita_ui::throbber::smooth_stall_elapsed(self.painted_stall, target, elapsed_ms);
        self.painted_stall
    }

    fn activity_redraw(&self) -> Option<Duration> {
        if !matches!(self.route, Route::Conversation)
            || !self.focused
            || self.changes_covering
            || self.permission().is_some()
            || self.form().is_some()
        {
            return None;
        }
        let elapsed = self.activity_started?.elapsed().as_millis();
        let step = if self.reduced_motion {
            1000
        } else {
            u128::from(SPINNER_FRAME_MS)
        };
        let until_next = step - elapsed % step;
        Some(Duration::from_millis(until_next as u64))
    }

    fn project(&mut self) {
        #[cfg(test)]
        {
            self.counters.projections = self.counters.projections.saturating_add(1);
        }
        let active = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_deref())
            .filter(|active| Some(&active.key) == self.session.as_ref());
        if let Some(active) = active {
            if self
                .restoring_parent
                .as_ref()
                .is_some_and(|parent| parent.session == active.key)
            {
                if let Some(parent) = self.restoring_parent.take() {
                    self.transcript = parent.transcript;
                }
            }
        }
        let outputs = self
            .snapshot
            .as_ref()
            .map_or(&[][..], |snapshot| &snapshot.shell_outputs);
        let _ = self.transcript.apply(active, self.detailed, outputs);
    }

    /// Synchronous part of opening a session: flush the draft being left,
    /// select the session (a local mailbox send), reset local view state,
    /// then spawn the subscription and storage reads in the background.
    async fn begin_open(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: SessionKey,
    ) -> Result<()> {
        if let Some(leaving) = &self.session {
            if leaving != &session {
                let leaving = leaving.clone();
                self.draft_saves.insert(leaving, Instant::now());
                self.flush_due_drafts(effects, false);
            }
        }
        if self.session.as_ref() != Some(&session) {
            self.activity_started = None;
            self.done_line = None;
            // A press left pending on the session being left expires
            // with the switch: switching away and back must not let
            // it announce an outcome for whatever turn runs then. A
            // server switch expires every press.
            if let Some(leaving) = &self.session {
                if leaving.server() != session.server() {
                    self.pending_interrupts.clear();
                } else {
                    self.pending_interrupts.remove(leaving);
                }
            }
        }
        self.agent_focus = None;
        // Mention results are resolved against the previous session's
        // server and directory; a switch drops the lookup and its cache.
        if let Some(lookup) = self.mention_lookup.take() {
            lookup.abort();
        }
        self.mention_files = (String::new(), String::new(), Vec::new());
        self.mention_error = None;
        if !self.drafts.contains_key(&session) {
            self.drafts.insert(session.clone(), Draft::default());
        }
        self.schedule_pending_model_load(effects, &session);
        service.select_session(&session).await?;
        self.detail = None;
        self.close_changes();
        self.snapshot = service.snapshot(session.server());
        self.session = Some(session.clone());
        self.search.clear();
        // Opening a session leaves any overlay behind, Jobs panel
        // included: a stale base would keep the mouse gated forever.
        self.overlay_base = None;
        self.route = Route::Conversation;
        self.transcript.reset();
        self.project();
        self.notice.clear();
        self.opening = None;

        let Some(storage) = self.storage.clone() else {
            // Without storage there are no reads, but the detail
            // subscription still runs in the background.
            let handle = service
                .coordinator()
                .servers()
                .handle(session.server())
                .cloned();
            self.opening = Some(session.clone());
            let settling_session = session.clone();
            let task = effects.spawn(async move {
                let (detail, detail_error) = match &handle {
                    Some(handle) => match handle.subscribe_session(session.clone()).await {
                        Ok(detail) => (Some(detail), None),
                        Err(error) => (None, Some(error.to_string())),
                    },
                    None => (None, Some("the server is not attached".to_owned())),
                };
                let session_key = session.clone();
                Completion::Opened {
                    session,
                    detail,
                    detail_error,
                    stored: Ok(StoredComposer {
                        draft: None,
                        submissions: Vec::new(),
                    }),
                    captured: ComposerCapture::new(session_key, 0, &String::new()),
                    awaiting: Vec::new(),
                }
            });
            self.settling.insert(
                task.id(),
                Settling {
                    session: Some(settling_session),
                    kind: SettlingKind::Opening,
                },
            );
            return Ok(());
        };
        let scope = draft_store::scope(&session);
        let generation = service.coordinator().drafts().generation(&session);
        let before = self
            .drafts
            .get(&session)
            .map_or(String::new(), |draft| draft.editor.text().to_owned());
        let captured = ComposerCapture::new(session.clone(), generation, &before);
        let awaiting = self
            .submitted
            .values()
            .filter(|submission| submission.session == session)
            .map(|submission| submission.revision)
            .collect::<Vec<_>>();
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned();
        self.opening = Some(session.clone());
        let settling_session = session.clone();
        let task = effects.spawn(async move {
            let (detail, detail_error) = match &handle {
                Some(handle) => match handle.subscribe_session(session.clone()).await {
                    Ok(detail) => (Some(detail), None),
                    Err(error) => (None, Some(error.to_string())),
                },
                None => (None, Some("the server is not attached".to_owned())),
            };
            let stored = async {
                let draft = storage.read_draft(session.server(), scope.key()).await?;
                let submissions = storage
                    .read_submissions(session.server(), scope.key())
                    .await?;
                Ok::<_, storage_redb::StorageError>(StoredComposer { draft, submissions })
            }
            .await
            .map_err(|error| error.to_string());
            Completion::Opened {
                session,
                detail,
                detail_error,
                stored,
                captured,
                awaiting,
            }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: Some(settling_session),
                kind: SettlingKind::Opening,
            },
        );
        Ok(())
    }

    /// Thin async wrapper for tests: opens and drives the background
    /// effect to completion so callers observe the recovered draft.
    async fn open(&mut self, service: &mut ClientService, session: SessionKey) -> Result<()> {
        let mut effects = JoinSet::new();
        self.begin_open(service, &mut effects, session).await?;
        while !effects.is_empty() {
            match effects.join_next().await {
                Some(Ok(completion)) => self.complete_opened(service, completion).await,
                Some(Err(error)) => self.task_failed(error),
                None => break,
            }
        }
        Ok(())
    }

    /// Applies a finished open: recovery rules unchanged, with the
    /// comparison capture rebuilt at completion time.
    async fn complete_opened(&mut self, service: &mut ClientService, completion: Completion) {
        let Completion::Opened {
            session,
            detail,
            detail_error,
            stored,
            captured,
            awaiting,
        } = completion
        else {
            return;
        };
        // Only the open this completion belongs to clears the flag; a
        // stale open for another session must not hide the current one.
        if self.opening.as_ref() == Some(&session) {
            self.opening = None;
        }
        if self.session.as_ref() != Some(&session) {
            return;
        }
        let has_detail = detail.is_some();
        if let Some(detail) = detail {
            self.detail = Some((session.clone(), detail));
        } else if let Some(error) = &detail_error {
            crate::log::append(&format!(
                "detail stream subscription failed for {session:?}: {error}"
            ));
        }
        // The subscription just completed may have loaded the active
        // conversation; re-read the snapshot so recovery and painting see it.
        self.snapshot = service.snapshot(session.server());
        self.project();
        let stored = match stored {
            Ok(stored) => stored,
            Err(error) => {
                self.notice_error(format!("Draft could not be read · {error}"));
                return;
            }
        };
        let generation = service.coordinator().drafts().generation(&session);
        let current = self
            .drafts
            .get(&session)
            .map_or(String::new(), |draft| draft.editor.text().to_owned());
        let now = ComposerCapture::new(session.clone(), generation, &current);
        let items = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .filter(|active| active.key == session)
            .map(|active| active.items.to_vec());
        let recovery = draft_recovery::decide_recovery(
            stored,
            &captured,
            &now,
            current.is_empty(),
            &awaiting,
            |sent| {
                items
                    .as_deref()
                    .is_some_and(|items| draft_recovery::shown_in_transcript(&session, sent, items))
            },
        );
        match recovery {
            Recovery::KeepCurrent | Recovery::Nothing => {}
            Recovery::Restore(draft) => {
                self.load_recovered(service, &session, draft.text, draft.revision);
            }
            Recovery::AlreadyConfirmed(sent) => {
                if let Some(storage) = self.storage.clone() {
                    let scope = draft_store::scope(&session);
                    if let Err(error) = storage
                        .settle_submission(
                            session.server(),
                            scope.key(),
                            sent.revision,
                            sent.operation,
                        )
                        .await
                    {
                        self.notice_error(format!("Sent prompt could not be cleared · {error}"));
                    }
                }
            }
            Recovery::RequiresReview(sent) => {
                self.load_recovered(service, &session, sent.text.clone(), 0);
                self.notice_info("A message was not confirmed as sent. Check the conversation before sending it again.");
                if let Some(storage) = self.storage.clone() {
                    let scope = draft_store::scope(&session);
                    let record =
                        draft_store::draft_record(&sent.text, storage.next_draft_revision());
                    if let Err(error) = storage
                        .recover_submission(
                            session.server(),
                            scope.key(),
                            sent.revision,
                            sent.operation,
                            record,
                        )
                        .await
                    {
                        self.notice_error(format!("Unsent prompt could not be restored · {error}"));
                    }
                }
            }
        }
        if !has_detail {
            if let Some(error) = detail_error {
                self.notice_error(format!("Session details unavailable · {error}"));
            }
        }
    }

    /// Loads stored text without counting as an edit, so a recovered draft has
    /// the generation it had when it was written.
    fn load_recovered(
        &mut self,
        service: &mut ClientService,
        session: &SessionKey,
        text: String,
        storage_revision: u64,
    ) {
        // The stored baseline keeps the full text so later comparisons and
        // generation checks see what was written; the editor shows a
        // collapsed placeholder for an over-limit draft.
        let shown = if text.chars().count() > PASTE_COLLAPSE_CHARS {
            self.collapse_recovered(session, text.clone())
        } else {
            text.clone()
        };
        if let Some(draft) = self.drafts.get_mut(session) {
            draft.editor.set_text(shown);
            draft.history = None;
            draft.storage_revision = storage_revision;
        }
        service
            .coordinator_mut()
            .drafts_mut()
            .baseline(session, &text);
    }

    /// Stores a restored over-limit text so it shows as one placeholder.
    fn collapse_recovered(&mut self, session: &SessionKey, text: String) -> String {
        let chars = text.chars().count();
        let draft = self.drafts.entry(session.clone()).or_default();
        let number = draft.next_paste.max(1);
        draft.next_paste = number.saturating_add(1);
        draft.pastes.insert(number, text);
        paste_placeholder(number, chars)
    }

    fn edit(&mut self, service: &mut ClientService, edit: impl FnOnce(&mut Editor) -> bool) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.edit_session(service, &session, edit);
    }

    fn edit_session(
        &mut self,
        service: &mut ClientService,
        session: &SessionKey,
        edit: impl FnOnce(&mut Editor) -> bool,
    ) {
        let emptied = if let Some(draft) = self.drafts.get_mut(session) {
            if edit(&mut draft.editor) {
                draft.history = None;
                draft.revision = draft.revision.wrapping_add(1);
                service.coordinator_mut().drafts_mut().edited(session);
                draft.editor.text().is_empty()
            } else {
                return;
            }
        } else {
            return;
        };
        if emptied {
            if let Some(draft) = self.drafts.get_mut(session) {
                draft.pastes.clear();
                draft.next_paste = 1;
            }
        }
        self.schedule_draft_save(session.clone());
    }

    fn move_cursor(&mut self, action: impl FnOnce(&mut Editor) -> bool) {
        if let Some(draft) = self
            .session
            .as_ref()
            .and_then(|session| self.drafts.get_mut(session))
        {
            action(&mut draft.editor);
        }
    }

    async fn overview_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        server: ServerId,
        location: &LocationKey,
        key: KeyEvent,
    ) -> Result<()> {
        self.sync_new_location(service);
        if !self.creating {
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
            self.overview_focused = !self.overview_focused;
            return Ok(());
        }
        if self.creating {
            return Ok(());
        }
        let send_prompt = self.overview_focused
            && key.code == KeyCode::Enter
            && !key.modifiers.contains(KeyModifiers::SHIFT)
            && !self.overview_editor.text().trim().is_empty();
        if key.code == KeyCode::F(7) || send_prompt {
            self.initial = None;
            let (location, server) = self
                .overview_project
                .as_ref()
                .map_or((location, server), |(directory, owner)| (directory, *owner));
            anyhow::ensure!(
                self.new_snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.server == server && snapshot.status == runtime::ConnectionStatus::Ready
                }),
                "The selected server is not ready"
            );
            let model = self.new_model_for_create(location)?;
            let agent = self.new_choice.agent.clone();
            let draft = send_prompt.then(|| NewDraft {
                target: (location.clone(), server),
                text: self.overview_editor.text().to_owned(),
                revision: self.overview_revision,
                literal: self.overview_literal,
            });
            let prepared = service
                .coordinator_mut()
                .prepare_create_session(server, location.clone(), model, None)?
                .with_agent(agent);
            let intent = prepared.navigation_intent().clone();
            self.pending_unknown_create = None;
            // Baseline for an Unknown outcome: sessions already listed
            // at this target are not the one this dispatch may have made.
            self.create_baseline = Some(create_baseline_from(
                service.snapshot(server).as_deref(),
                location,
            )?);
            self.creating = true;
            let task = effects.spawn(async move {
                Completion::Created {
                    result: prepared.dispatch().await,
                    intent,
                    draft,
                }
            });
            self.settling.insert(
                task.id(),
                Settling {
                    session: None,
                    kind: SettlingKind::Creating,
                },
            );
            return Ok(());
        }
        if self.overview_focused {
            match key.code {
                // `← overview`: leave the blank new session for the list.
                KeyCode::Left | KeyCode::Esc | KeyCode::Up
                    if self.fresh && self.overview_editor.text().is_empty() =>
                {
                    self.fresh = false;
                    self.overview_focused = false;
                }
                KeyCode::Esc | KeyCode::Up if !self.fresh => self.overview_focused = false,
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
                    self.overview_editor.move_left();
                }
                KeyCode::Right => {
                    self.overview_editor.move_right();
                }
                KeyCode::Home => {
                    self.overview_editor.home();
                }
                KeyCode::End => {
                    self.overview_editor.end();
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
        } else if key.code == KeyCode::Esc && self.session.is_some() {
            self.route = Route::Conversation;
        } else if let KeyCode::Char(character) = key.code {
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                self.overview_focused = true;
                self.edit_overview(|editor| editor.insert(character.encode_utf8(&mut [0; 4])));
            }
        } else {
            match self.overview.handle_key(key) {
                OverviewAction::Moved
                    if matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter) =>
                {
                    if self.overview_editor.text().is_empty() {
                        self.overview_project = self
                            .overview
                            .selected_location()
                            .map(|(location, server)| (location.clone(), server));
                    }
                }
                OverviewAction::Open(selection) => {
                    self.initial = None;
                    self.open(service, selection.session().clone()).await?;
                    self.parent = None;
                    self.restoring_parent = None;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn edit_overview(&mut self, edit: impl FnOnce(&mut Editor) -> bool) {
        if edit(&mut self.overview_editor) {
            self.overview_revision = self.overview_revision.wrapping_add(1);
        }
    }

    async fn stage_initial_prompt(
        &mut self,
        service: &mut ClientService,
        session: SessionKey,
        epoch: identity::ConnectionEpoch,
        text: String,
        literal: bool,
    ) -> Result<()> {
        let current = self
            .drafts
            .get(&session)
            .context("The session draft is unavailable")?;
        anyhow::ensure!(
            !current.pending && current.editor.text().is_empty(),
            "The session already has a draft · initial prompt was not sent"
        );
        self.edit_session(service, &session, |editor| {
            editor.set_text(text);
            true
        });
        let revision = self
            .drafts
            .get(&session)
            .context("The session draft is unavailable")?
            .revision;
        self.send_new_draft = Some(InitialPrompt {
            session,
            epoch,
            revision,
            literal,
        });
        Ok(())
    }

    async fn send_new_prompt(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        let Some(initial) = self.send_new_draft.as_ref() else {
            return Ok(());
        };
        if self.session.as_ref() != Some(&initial.session)
            || !matches!(self.route, Route::Conversation)
        {
            self.send_new_draft = None;
            return Ok(());
        }
        let current = self
            .drafts
            .get(&initial.session)
            .is_some_and(|draft| draft.revision == initial.revision && !draft.pending);
        if !current {
            self.send_new_draft = None;
            anyhow::bail!("Initial prompt kept in the draft · the composer changed");
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return Ok(());
        };
        if snapshot.server != initial.session.server() || snapshot.epoch != initial.epoch {
            self.send_new_draft = None;
            anyhow::bail!("Initial prompt kept in the draft · the connection changed");
        }
        let ready = snapshot.status == runtime::ConnectionStatus::Ready
            && snapshot.active.as_ref().is_some_and(|active| {
                active.key == initial.session && !active.requires_reconciliation
            });
        if ready {
            let literal = initial.literal;
            let outcome = self
                .submit_with_intent(service, effects, false, literal)
                .await;
            // Submission either owns the captured revision, or its text is
            // still in the editor for a deliberate retry.
            self.send_new_draft = None;
            outcome?;
        }
        Ok(())
    }

    fn browsing_history(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|session| self.drafts.get(session))
            .is_some_and(|draft| {
                draft
                    .history
                    .as_ref()
                    .is_some_and(|history| history.is_browsing(draft.editor.text()))
            })
    }

    /// Keys while the agent list is focused (C3-04).
    async fn agent_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        key: KeyEvent,
    ) -> Result<bool> {
        let Some(focused) = self.agent_focus else {
            return Ok(false);
        };
        let rows = self.agent_rows();
        let count = rows.len();
        if count == 0 {
            self.agent_focus = None;
            return Ok(false);
        }
        let focused = focused.min(count - 1);
        match key.code {
            KeyCode::Up => self.agent_focus = Some(focused.saturating_sub(1)),
            KeyCode::Down => self.agent_focus = Some((focused + 1).min(count - 1)),
            KeyCode::Esc => self.agent_focus = None,
            KeyCode::Enter => {
                self.agent_focus = None;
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
                    self.root_jobs_mut().select(&job_id);
                    self.stop_selected_child(service, effects)?;
                }
            }
            _ => {
                self.agent_focus = None;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Asks the runtime to list subagent jobs whose child the server catalog
    /// does not hold yet. Some harnesses list children only under their
    /// parent (Amaretto), and the runtime drops a listing that races a
    /// catalog refresh, so this asks again on each update until they appear.
    /// A harness that lists children in its main catalog never triggers it.
    /// Records one `list_children` outcome (audit2 #109). Failures are
    /// counted and logged on the first and every 60th consecutive
    /// failure; success resets the count. The listing is re-polled
    /// regardless, so this only adds visibility.
    fn record_child_listing(&mut self, root: &SessionKey, result: Result<(), String>) {
        match result {
            Ok(()) => self.child_listing_failures = 0,
            Err(error) => {
                self.child_listing_failures = self.child_listing_failures.saturating_add(1);
                let count = self.child_listing_failures;
                if count == 1 || count.is_multiple_of(60) {
                    crate::log::append(&format!(
                        "list_children failed for {root:?}: {error} ({count} consecutive)"
                    ));
                }
            }
        }
    }

    async fn list_missing_children(&mut self, service: &ClientService) {
        let Some(root) = self.watched_root.clone() else {
            return;
        };
        let Some(snapshot) = service.snapshot(root.server()) else {
            return;
        };
        let missing = self.root_jobs().jobs().iter().any(|job| {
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
            .missing_children_listed_at
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
        if !due {
            return;
        }
        self.missing_children_listed_at = Some(Instant::now());
        if let Some(handle) = service
            .coordinator()
            .servers()
            .handle(root.server())
            .cloned()
        {
            let result = handle
                .list_children(root.clone())
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            self.record_child_listing(&root, result);
        }
    }

    /// Toggles A8 child watching for the current root (C3-04).
    async fn sync_child_watch(&mut self, service: &mut ClientService) {
        let want = if self.agent_rows_preview().is_some() {
            self.root_session_key()
        } else {
            None
        };
        if want == self.watched_root {
            self.list_missing_children(service).await;
            // While a child is displayed, a sibling spawned after the
            // child was opened is invisible to every snapshot fact
            // (no summary, no child_activity entry) until the catalog
            // lists the root's children. Poll that listing, throttled,
            // so refresh_parent_jobs can reconcile the retained copy
            // with reality instead of freezing it at open time.
            if self.parent.is_some() {
                let due = self
                    .parent_children_listed_at
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
                if due {
                    self.parent_children_listed_at = Some(Instant::now());
                    if let Some(root) = self.watched_root.clone() {
                        if let Some(handle) = service
                            .coordinator()
                            .servers()
                            .handle(root.server())
                            .cloned()
                        {
                            let result = handle
                                .list_children(root.clone())
                                .await
                                .map(|_| ())
                                .map_err(|error| error.to_string());
                            self.record_child_listing(&root, result);
                        }
                    }
                }
            }
            return;
        }
        let server = want.as_ref().map_or_else(
            || self.session.as_ref().map(SessionKey::server),
            |k| Some(k.server()),
        );
        // Turn off old. A failed disable is logged and the old root
        // stays recorded, so the next refresh retries disabling it
        // instead of silently assuming the watch is off.
        if let Some(old_root) = self.watched_root.clone() {
            let result = match service
                .coordinator()
                .servers()
                .handle(old_root.server())
                .cloned()
            {
                Some(handle) => handle
                    .watch_children(old_root.clone(), false)
                    .await
                    .map_err(|error| error.to_string()),
                // No attached handle: nothing is watching server-side.
                None => Ok(()),
            };
            if !settle_child_watch_disable(&mut self.watched_root, &old_root, result) {
                return;
            }
        }
        // Record the new watch only once enabling it has succeeded.
        // A failed enable (no handle, or the supervisor refused the
        // command) leaves `watched_root` unset, so the early return
        // above does not fire and the next refresh retries instead of
        // assuming a watch that was never turned on.
        if let (Some(root), Some(server)) = (want, server) {
            let throttled =
                self.child_watch_enable_failed_at
                    .as_ref()
                    .is_some_and(|(failed_root, at)| {
                        failed_root == &root && at.elapsed() < Duration::from_secs(1)
                    });
            if throttled {
                return;
            }
            let result = match service.coordinator().servers().handle(server).cloned() {
                Some(handle) => handle
                    .watch_children(root.clone(), true)
                    .await
                    .map_err(|error| error.to_string()),
                None => Err("no attached server handle".to_owned()),
            };
            match result {
                Ok(()) => {
                    self.child_watch_enable_failed_at = None;
                    self.watched_root = Some(root);
                }
                Err(error) => {
                    crate::log::append(&format!(
                        "enabling child watch for {root:?} failed: {error}"
                    ));
                    self.child_watch_enable_failed_at = Some((root, Instant::now()));
                }
            }
        }
    }

    async fn history(&mut self, older: bool) -> Result<()> {
        let Some(session) = self.session.clone() else {
            return Ok(());
        };
        let mut changed = false;
        if let Some(draft) = self.drafts.get_mut(&session) {
            let active = self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .filter(|active| active.key == session);
            let history = draft.history.get_or_insert_with(|| {
                let input = active
                    .into_iter()
                    .flat_map(|active| active.items.iter().rev())
                    .filter(|item| {
                        item.kind == projection::ItemKind::UserText && !item.body.trim().is_empty()
                    })
                    .take(100)
                    .map(|item| item.body.clone());
                let mut entries = input.collect::<Vec<_>>();
                entries.reverse();
                client_core::PromptHistory::new(entries)
            });
            let next = if older {
                history.back(draft.editor.text())
            } else if history.is_browsing(draft.editor.text()) {
                history.forward()
            } else {
                None
            };
            if let Some(text) = next {
                draft.editor.set_text(text);
                draft.revision = draft.revision.wrapping_add(1);
                changed = true;
            }
        }
        if changed {
            self.schedule_draft_save(session);
        }
        Ok(())
    }

    fn find(&mut self, reverse: bool) {
        if self.search.trim().is_empty() {
            return;
        }
        if self.transcript.find_next(&self.search, reverse) {
            self.notice.clear();
        } else {
            self.notice_info(format!("No match in loaded transcript · {}", self.search));
        }
    }

    async fn open_child(&mut self, service: &mut ClientService) -> Result<()> {
        let Some(child) = self.jobs.selected_child() else {
            return Ok(());
        };
        let parent = self
            .session
            .clone()
            .context("select a parent session first")?;
        let child_key = SessionKey::new(parent.server(), SessionId::try_new(child)?);
        self.open_child_session(service, &child_key).await
    }

    /// Opens a child session by qualified key (C3-04; no jobs-selection dependency).
    async fn open_child_session(
        &mut self,
        service: &mut ClientService,
        child: &SessionKey,
    ) -> Result<()> {
        let parent = if let Some(parent) = &self.parent {
            parent.session.clone()
        } else {
            self.session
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
        let previous_transcript = std::mem::take(&mut self.transcript);
        // Retain the root parent's jobs before opening the child switches
        // the snapshot (and with it the refreshed jobs) to the child.
        let retained_jobs = self.jobs.clone();
        // Viewing a sibling child: keep the root parent, swap transcript.
        let was_viewing_child = self.parent.is_some();
        if let Err(error) = self.open(service, child.clone()).await {
            self.transcript = previous_transcript;
            return Err(error);
        }
        self.restoring_parent = None;
        if !was_viewing_child {
            self.parent = Some(ParentConversation {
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

    async fn return_to_parent(&mut self, service: &mut ClientService) -> Result<()> {
        let Some(parent) = self.parent.take() else {
            return Ok(());
        };
        if let Err(error) = self.open(service, parent.session.clone()).await {
            self.parent = Some(parent);
            return Err(error);
        }
        self.restoring_parent = Some(parent);
        self.project();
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
    fn refresh_parent_jobs(&mut self) {
        let Some(parent) = &self.parent else {
            return;
        };
        let root = parent.session.clone();
        let Some(snapshot) = &self.snapshot else {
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
        let Some(parent) = &mut self.parent else {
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

    fn refresh_jobs(&mut self) {
        let Some(session) = &self.session else { return };
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        if snapshot
            .active
            .as_ref()
            .is_some_and(|active| &active.key == session)
        {
            self.jobs
                .update(session, &snapshot.jobs, &snapshot.shell_outputs);
        } else {
            self.jobs.update(session, &JobsState::Unavailable, &[]);
        }
        // The Down handler reaches the agent list through here while a
        // child is displayed, so refreshing only the child's own view
        // must still reconcile the retained parent copy behind it.
        self.refresh_parent_jobs();
    }

    fn background_tools(
        &mut self,
        service: &ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<()> {
        let session = self.session.clone().context("select a session first")?;
        if let Some(reason) = self.feature_reason(harness_api::Feature::BackgroundTools) {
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

    fn form(&self) -> Option<&FormView> {
        self.snapshot
            .as_ref()?
            .forms
            .iter()
            .find(|form| !form.stale && Some(form.target.session()) == self.session.as_ref())
    }

    fn question_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        key: KeyEvent,
    ) -> Result<()> {
        let Route::Question(question) = &mut self.route else {
            return Ok(());
        };
        let action = question.handle_key(key);
        let request_key = crate::requests::question_key(question);
        let session_view = question.session_view().cloned();
        let location_view = question.location_view().cloned();
        match action {
            QuestionAction::DismissRequested => {
                let Route::Question(question) =
                    std::mem::replace(&mut self.route, Route::Conversation)
                else {
                    return Ok(());
                };
                self.requests.stash_question(request_key, *question);
                // Dismissing closes the overlay like Esc on a permission:
                // leaving the overlay base set would keep overlay_active
                // true over the conversation and gate the mouse.
                self.close_overlay();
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
                if self.interaction_pending.contains(&session) {
                    return Ok(());
                }
                let displayed = Self::ownership_anchor(
                    self.snapshot
                        .as_ref()
                        .map_or(&[], |snapshot| &snapshot.sessions),
                    &session,
                );
                if let Some(form) = &session_view {
                    let prepared = service
                        .coordinator_mut()
                        .prepare_form_cancel(&displayed, form)?;
                    self.interaction_pending.insert(session.clone());
                    self.close_overlay();
                    self.requests.close();
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.settling.insert(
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
                    self.interaction_pending.insert(session.clone());
                    self.close_overlay();
                    self.requests.close();
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.settling.insert(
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
                if self.interaction_pending.contains(&session) {
                    return Ok(());
                }
                let displayed = Self::ownership_anchor(
                    self.snapshot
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
                    self.interaction_pending.insert(session.clone());
                    self.notice_info("Submitting answer…");
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.settling.insert(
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
                    self.interaction_pending.insert(session.clone());
                    self.notice_info("Submitting answer…");
                    let guard_session = session.clone();
                    let task = effects.spawn(async move {
                        Completion::Interaction {
                            session,
                            result: prepared.dispatch().await,
                        }
                    });
                    self.settling.insert(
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

    fn permission(&self) -> Option<&PermissionView> {
        self.snapshot
            .as_ref()?
            .permissions
            .iter()
            .find(|permission| {
                !permission.stale && Some(permission.target.session()) == self.session.as_ref()
            })
    }

    /// Opens the request picker's selected row in the editor matching its
    /// kind. A dismissed question keeps the edits it had when it was put away.
    fn open_request(&mut self, key: &crate::requests::RequestKey) {
        self.requests.open_key(key);
        let permission = self.requests.permission(key).cloned();
        let form = self.requests.form(key).cloned();
        let location = self.requests.location_form(key).cloned();
        if let Some(permission) = permission {
            self.base_for_overlay();
            self.route = Route::Permission(Box::new(PermissionScreen::new(permission)));
        } else if let Some(form) = form {
            self.base_for_overlay();
            let question = self
                .requests
                .take_question(key)
                .unwrap_or_else(|| QuestionView::new(form));
            self.route = Route::Question(Box::new(question));
        } else if let Some(location) = location {
            self.base_for_overlay();
            let question = self
                .requests
                .take_question(key)
                .unwrap_or_else(|| QuestionView::for_location(location));
            self.route = Route::Question(Box::new(question));
        }
    }

    /// Keys owned by the request picker.
    fn requests_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc | KeyCode::F(4) => {
                self.requests.close();
                self.close_overlay();
            }
            KeyCode::Up => self.requests.move_selection(self.session.as_ref(), -1),
            KeyCode::Down => self.requests.move_selection(self.session.as_ref(), 1),
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(selected) = self
                    .requests
                    .selected_request(self.session.as_ref())
                    .map(|row| row.key.clone())
                {
                    self.open_request(&selected);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn permission_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        key: KeyEvent,
    ) -> Result<()> {
        if key.code == KeyCode::Esc {
            let Route::Permission(permission) = &self.route else {
                return Ok(());
            };
            let key = crate::requests::permission_key(&permission.view);
            self.close_overlay();
            self.requests.dismiss_key(key);
            return Ok(());
        }
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return Ok(());
        }
        let Some(session) = self.session.clone() else {
            return Ok(());
        };
        if self.interaction_pending.contains(&session) {
            return Ok(());
        }
        let Route::Permission(permission) = &mut self.route else {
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
        if !self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.permissions.iter().any(|current| {
                !current.stale && current.target == view.target && current.request == view.request
            })
        }) {
            self.close_overlay();
            anyhow::bail!("Permission request changed");
        }
        let anchor = Self::ownership_anchor(
            self.snapshot
                .as_ref()
                .map_or(&[], |snapshot| &snapshot.sessions),
            view.target.session(),
        );
        let prepared = service
            .coordinator_mut()
            .prepare_permission_reply(&anchor, &view, reply)?;
        self.interaction_pending.insert(session.clone());
        self.close_overlay();
        self.requests.close();
        let guard_session = session.clone();
        let task = effects.spawn(async move {
            Completion::Interaction {
                session,
                result: prepared.dispatch().await,
            }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: Some(guard_session),
                kind: SettlingKind::Interaction,
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
