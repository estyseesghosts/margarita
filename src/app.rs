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

use crate::transcript::TranscriptView;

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
            fresh_greeting: crate::welcome::greeting(&[]),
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
mod tests {
    // MA-02#12: service.shutdown().await sits on the success path of
    // most async tests, so an earlier panic skips it. That is accepted
    // here: on panic the tokio test runtime is dropped, which aborts
    // the detached supervisor/storage tasks and the fake server task, so
    // teardown relies on runtime drop rather than a shutdown guard (a
    // guard cannot await the consuming shutdown(self) from Drop).
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crossterm::event::MouseButton;
    use crossterm::event::MouseEventKind;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use fake_opencode::server::{FakeConfig, MessageGate};
    use fake_opencode::FakeServer;
    use identity::{LocationKey, ServerId, SessionId, SessionKey};
    use profiles::{ServerEndpoint, TransportSecurity};
    use runtime::SessionActivity;
    use tokio::task::JoinSet;

    use super::event_needs_draw;
    use super::wheel_rows;
    use harness_api::PermissionReply;

    use super::{App, Completion, Draft, Route};
    use crate::draft_store;
    use crate::editor::Editor;
    use crate::service::ClientService;

    fn connect_fake(fake: &FakeServer) -> (tempfile::TempDir, ClientService, SessionKey) {
        let state = tempfile::tempdir().expect("isolated Margarita state");
        let mut service = ClientService::try_new(
            state.path().join("margarita.redb"),
            storage_redb::StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        let session = SessionKey::new(server, SessionId::try_new("ses_long").expect("fixture ID"));
        service
            .register_server(
                server,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("fake endpoint"),
                None,
                Some(session.clone()),
                client_core::ServerLocality::Local,
            )
            .expect("register fake server");
        (state, service, session)
    }

    async fn submit_text(
        app: &mut App,
        service: &mut ClientService,
        effects: &mut JoinSet<super::Completion>,
        text: &str,
    ) {
        app.edit(service, |editor| {
            editor.set_text(text.to_owned());
            true
        });
        app.submit(service, effects, false)
            .await
            .expect("submit local command");
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, row: u16) -> String {
        (0..buffer.area.width)
            .filter_map(|column| buffer.cell((column, row)))
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    /// Resident bytes of this test process for the manual measurement. No
    /// unsafe code or extra dependency is needed.
    #[cfg(windows)]
    fn resident_bytes() -> Option<u64> {
        let pid = std::process::id();
        let script = format!("(Get-Process -Id {pid}).WorkingSet64");
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    #[cfg(unix)]
    fn resident_bytes() -> Option<u64> {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages.saturating_mul(4096))
    }

    #[cfg(not(any(windows, unix)))]
    fn resident_bytes() -> Option<u64> {
        None
    }

    #[tokio::test]
    async fn catalog_popup_keeps_the_conversation_and_restores_it_on_escape() {
        let mut config = FakeConfig::long(1);
        config.models = vec![serde_json::json!({
            "modelID": "deepseek-4.1", "providerID": "opencode", "name": "DeepSeek",
            "type": "chat", "enabled": true, "variants": [{"id": "high"}]
        })];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        service
            .load_catalogs(server, location.clone())
            .await
            .expect("load fixture catalogs");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.active.as_ref())
                    .is_some()
                {
                    break;
                }
                updates.recv().await.expect("active conversation update");
            }
        })
        .await
        .expect("the active conversation publishes");
        app.edit(&mut service, |editor| {
            editor.set_text("a draft stays behind the popup".to_owned());
            true
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.catalog_for(&session))
                    .is_some_and(|catalog| catalog.models.loaded().is_some())
                {
                    break;
                }
                updates.recv().await.expect("catalog snapshot");
            }
        })
        .await
        .expect("models publish");

        app.open_catalog(crate::catalog::CatalogKind::Model)
            .expect("open bounded model picker");
        assert_eq!(app.overlay_base, Some(super::OverlayBase::Conversation));
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24))
            .expect("test backend");
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw popup");
        let buffer = terminal.backend().buffer();
        // Pane rule row: exactly one full-width ▔ row, title directly under it.
        let rule_row = (0..24)
            .find(|row| row_text(buffer, *row).trim_end() == "▔".repeat(100))
            .expect("overlay rule row");
        assert!(
            row_text(buffer, rule_row + 1).contains("Select model"),
            "title row: {:?}",
            row_text(buffer, rule_row + 1)
        );
        assert!(
            rule_row == 17,
            "pane height 5+2 body rows at 100x24: rule row {rule_row}"
        );
        assert!(
            row_text(buffer, 23).contains("esc to cancel"),
            "hints byline on last row: {:?}",
            row_text(buffer, 23)
        );
        assert!(
            row_text(buffer, 23).contains("enter to apply"),
            "hints byline on last row: {:?}",
            row_text(buffer, 23)
        );
        assert!(
            (0..24).any(|row| row_text(buffer, row).contains("DeepSeek")),
            "the bounded picker paints its rows"
        );
        assert!(app.footer_hits.is_empty(), "footer clicks are disabled");

        let mut tiny = ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8))
            .expect("tiny backend");
        tiny.draw(|frame| app.render(frame)).expect("tiny popup");
        let tiny_buffer = tiny.backend().buffer();
        let tiny_text: String = (0..8)
            .map(|row| row_text(tiny_buffer, row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            tiny_text.contains("esc to") || tiny_text.contains("↑/↓ to select"),
            "a tiny terminal keeps an escape hint: {tiny_text}"
        );
        assert_eq!(
            row_text(tiny_buffer, 7).trim_end(),
            "  ↑/↓ to select · enter"
        );

        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let mut effects = JoinSet::new();
        app.key(&mut service, &mut effects, server, &location, escape)
            .await
            .expect("dismiss picker");
        assert!(matches!(app.route, Route::Conversation));
        assert_eq!(app.overlay_base, None);
        assert_eq!(
            app.drafts.get(&session).expect("draft").editor.text(),
            "a draft stays behind the popup"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn refusing_a_permission_targets_the_exact_request_without_a_prompt() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child)
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.permission().is_some() {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the child permission publishes");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("focus the permission");
        assert!(
            matches!(app.route, Route::Permission(_)),
            "the request needs deliberate focus"
        );
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        )
        .await
        .expect("refuse the permission");
        assert!(matches!(app.route, Route::Conversation));
        let interaction = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("permission settles")
            .expect("permission effect")
            .expect("permission task");
        app.complete(&mut service, interaction).await;
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(
                state.permission_replies,
                vec![("perm_1".to_owned(), "reject".to_owned())]
            );
            assert!(
                state.admitted_prompts.is_empty(),
                "refusing a permission is not a prompt"
            );
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn dismissing_a_form_sends_no_answer_and_keeps_the_composer() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child)
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.form().is_some() {
                    break;
                }
                updates.recv().await.expect("form update");
            }
        })
        .await
        .expect("the child form publishes");
        let form = app.form().cloned().expect("form");
        assert!(!form.stale);
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("focus the form");
        assert!(
            matches!(app.route, Route::Question(_)),
            "the form needs deliberate focus"
        );
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .await
        .expect("dismiss the form");
        assert!(matches!(app.route, Route::Conversation));
        assert!(effects.is_empty(), "dismissing sends nothing");
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.form_replies.is_empty());
        assert!(state.admitted_prompts.is_empty());
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_dismissed_form_reopens_from_f4_with_its_edits() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, _session) = connect_fake(&fake);
        let server = _session.server();
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child)
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Question(_)) {
                    break;
                }
                updates.recv().await.expect("form update");
            }
        })
        .await
        .expect("the first arrival presents the form");
        if let Route::Question(question) = &mut app.route {
            question.insert_text("kept");
        }
        app.overlay_base = Some(super::OverlayBase::Conversation);
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .await
        .expect("dismiss the form");
        assert!(matches!(app.route, Route::Conversation));
        assert_eq!(
            app.overlay_base, None,
            "dismissing a question form must not leak the overlay base"
        );
        assert!(effects.is_empty(), "dismissing sends nothing");

        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("open the request picker");
        assert!(matches!(app.route, Route::Requests));
        let form_index = app
            .requests
            .pending()
            .iter()
            .position(|request| {
                request.session.session().as_str() == "ses_child_idle"
                    && request.kind == crate::requests::RequestKind::Form
            })
            .expect("the child form is in the picker");
        app.requests.select(form_index);
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("reopen the dismissed form");
        let Route::Question(question) = &app.route else {
            panic!("the dismissed form reopens");
        };
        assert_eq!(
            question.text_input("reason"),
            "kept",
            "a dismissal is presentation-only and keeps safe edits"
        );
        assert!(effects.is_empty(), "reopening sends nothing");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn f4_lists_a_child_permission_and_dismissal_is_per_instance() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, _session) = connect_fake(&fake);
        let server = _session.server();
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child)
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Permission(_)) {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the first arrival presents the permission");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .await
        .expect("dismiss the permission");
        assert!(matches!(app.route, Route::Conversation));
        let permission_index = app
            .requests
            .pending()
            .iter()
            .position(|request| request.kind == crate::requests::RequestKind::Permission)
            .expect("the child permission is in the inbox");
        assert!(
            app.requests.pending()[permission_index].child,
            "the request is identified with its child owner"
        );

        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("the picker keeps a dismissed request actionable");
        assert!(matches!(app.route, Route::Requests));
        app.requests.select(permission_index);
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("reopen the dismissed permission");
        assert!(matches!(app.route, Route::Permission(_)));
        assert!(effects.is_empty(), "reviewing sends nothing");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn ctrl_x_cancels_the_exact_form_without_sending_an_answer() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, _session) = connect_fake(&fake);
        let server = _session.server();
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child.clone())
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Question(_)) {
                    break;
                }
                updates.recv().await.expect("form update");
            }
        })
        .await
        .expect("the first arrival presents the form");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        )
        .await
        .expect("cancel the form");
        assert!(matches!(app.route, Route::Conversation));
        assert!(app.interaction_pending.contains(&child));
        let interaction = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("the cancel settles")
            .expect("one interaction effect")
            .expect("the interaction task");
        app.complete(&mut service, interaction).await;
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(
            state.form_cancels,
            vec![("ses_child_idle".to_owned(), "form_1".to_owned())],
            "the exact form is cancelled"
        );
        assert!(state.form_replies.is_empty(), "cancelling is not an answer");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_failed_shell_stop_is_reported_not_claimed_as_killed() {
        let mut config = FakeConfig::long(1);
        config.session_jobs.insert(
            "ses_long".to_owned(),
            vec![serde_json::json!({
                "id": "job_1", "sessionID": "ses_long", "kind": "shell", "status": "running",
                "command": "cargo test", "shellID": "sh_live"
            })],
        );
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session)
            .await
            .expect("open the fixture conversation");
        app.route = Route::Jobs;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.jobs.selected_job().is_some() {
                    break;
                }
                updates.recv().await.expect("job update");
            }
        })
        .await
        .expect("the shell job publishes");
        let job = app.jobs.selected_job().cloned().expect("running shell");
        fake.shutdown();
        let mut effects = JoinSet::new();
        app.kill_shell(&service, &mut effects, &job)
            .expect("dispatch the stop");
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("stop settles")
            .expect("stop effect")
            .expect("stop task");
        app.complete(&mut service, completion).await;
        assert_eq!(
            app.notice.tone,
            super::Tone::Error,
            "a failed stop reports an error notice, not silence"
        );
        assert!(
            !app.notice.text.is_empty() && app.notice.text != "Shell killed",
            "a failed stop names its failure instead of claiming success: {:?}",
            app.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_catalog_completion_for_an_old_epoch_is_ignored() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.home = Some((location.clone(), server));
        app.new_choice_target = app.home.clone();
        app.refresh(&mut service, server).await;
        app.new_choice.model = None;
        app.new_choice.model_source = super::NewModelSource::ServerDefault;
        app.new_choice.seeded = false;
        let model = harness_api::ModelRef {
            provider_id: "opencode".to_owned(),
            id: "deepseek-4.1".to_owned(),
            variant: None,
        };
        let epoch = service.snapshot(server).expect("ready snapshot").epoch;
        app.complete(
            &mut service,
            super::Completion::NewLocationRead {
                scope: super::NewLocationRead {
                    server,
                    location: location.clone(),
                    epoch: identity::ConnectionEpoch::new(epoch.get().saturating_add(1)),
                },
                result: Ok(super::NewLocationDefaults {
                    server_default: Some(model.clone()),
                    project_pin: None,
                    application_pin: None,
                }),
            },
        )
        .await;
        assert!(
            app.new_choice.model.is_none(),
            "an old epoch must not seed the blank session"
        );
        app.complete(
            &mut service,
            super::Completion::NewLocationRead {
                scope: super::NewLocationRead {
                    server,
                    location,
                    epoch,
                },
                result: Ok(super::NewLocationDefaults {
                    server_default: Some(model.clone()),
                    project_pin: None,
                    application_pin: None,
                }),
            },
        )
        .await;
        assert_eq!(
            app.new_choice.model,
            Some(model),
            "the current epoch still applies the server default"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    /// A settled revert that committed and forked into `fork`.
    fn revert_forking(fork: SessionKey) -> runtime::RevertOutcome {
        let mut outcome = runtime::RevertOutcome::new(runtime::CommandOutcome::Succeeded);
        outcome.forked = Some(fork);
        outcome
    }

    #[tokio::test]
    async fn a_committed_fork_rewind_lands_in_the_fork() {
        let mut config = FakeConfig::long(1);
        let mut second = config.sessions[0].clone();
        second["id"] = serde_json::json!("ses_second");
        second["title"] = serde_json::json!("Second session");
        config.sessions.push(second);
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open the source");
        let fork = SessionKey::new(
            server,
            SessionId::try_new("ses_second").expect("fork session"),
        );
        let boundary = identity::MessageId::try_new("msg_boundary").expect("boundary message");

        app.complete(
            &mut service,
            Completion::Revert {
                session: session.clone(),
                step: super::RevertStep::Commit(boundary),
                result: client_core::OperationOutcome::new(
                    client_core::OperationId::new(1),
                    client_core::OperationKind::Revert,
                    Some(session.clone()),
                    Ok(revert_forking(fork.clone())),
                ),
            },
        )
        .await;
        // Parking lands on the next refresh, never inline in complete.
        assert_eq!(app.session, Some(session.clone()));
        app.refresh(&mut service, server).await;
        assert_eq!(
            app.session,
            Some(fork),
            "a committed rewind that forked lands in the fork"
        );
        assert_eq!(app.notice.text, "Forked into a new session");
    }

    #[tokio::test]
    async fn a_revert_fork_does_not_steal_a_newer_navigation() {
        let mut config = FakeConfig::long(1);
        let mut second = config.sessions[0].clone();
        second["id"] = serde_json::json!("ses_second");
        second["title"] = serde_json::json!("Second session");
        config.sessions.push(second);
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open the source");
        let other = SessionKey::new(
            server,
            SessionId::try_new("ses_second").expect("other session"),
        );
        app.open(&mut service, other.clone())
            .await
            .expect("navigate away before the rewind settles");
        let boundary = identity::MessageId::try_new("msg_boundary").expect("boundary message");
        let fork = SessionKey::new(server, SessionId::try_new("ses_fork").expect("fork"));

        app.complete(
            &mut service,
            Completion::Revert {
                session: session.clone(),
                step: super::RevertStep::Commit(boundary),
                result: client_core::OperationOutcome::new(
                    client_core::OperationId::new(2),
                    client_core::OperationKind::Revert,
                    Some(session),
                    Ok(revert_forking(fork)),
                ),
            },
        )
        .await;
        assert_eq!(
            app.session,
            Some(other),
            "the later navigation keeps the visible session"
        );
        assert_ne!(app.notice.text, "Forked into a new session");
    }

    #[tokio::test]
    async fn a_fork_completion_does_not_open_over_a_newer_navigation() {
        let mut config = FakeConfig::long(1);
        let mut second = config.sessions[0].clone();
        second["id"] = serde_json::json!("ses_second");
        second["title"] = serde_json::json!("Second session");
        config.sessions.push(second);
        config.request_delay = Some(Duration::from_millis(200));
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open the source conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot
                        .sessions
                        .iter()
                        .any(|summary| summary.key.session().as_str() == "ses_second")
                }) {
                    break;
                }
                updates.recv().await.expect("second session update");
            }
        })
        .await
        .expect("both sessions publish");
        app.edit(&mut service, |editor| {
            editor.insert("/fork");
            true
        });
        let mut effects = JoinSet::new();
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("dispatch the fork");
        let second = SessionKey::new(
            server,
            SessionId::try_new("ses_second").expect("second session"),
        );
        app.open(&mut service, second.clone())
            .await
            .expect("navigate to the other conversation");
        let mutation = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("fork settles")
            .expect("fork effect")
            .expect("fork task");
        app.complete(&mut service, mutation).await;
        assert_eq!(
            app.session,
            Some(second),
            "the later navigation owns the visible session"
        );
        assert_ne!(
            app.notice.text, "Forked into a new session",
            "a stale fork must not claim navigation"
        );
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.config.sessions.len(), 3, "the server still forked");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn queue_mutation_refuses_a_row_that_is_no_longer_pending() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let accept = SessionKey::new(
            server,
            SessionId::try_new("ses_accept").expect("acceptance session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, accept)
            .await
            .expect("open the acceptance conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.snapshot.as_ref().is_some_and(|snapshot| {
                    !snapshot.inbox.is_empty()
                        && snapshot
                            .active
                            .as_ref()
                            .is_some_and(|active| Some(&active.key) == app.session.as_ref())
                }) {
                    break;
                }
                updates.recv().await.expect("inbox update");
            }
        })
        .await
        .expect("the queue publishes");
        app.open_queue();
        assert!(matches!(app.route, Route::Queue));
        let stale = crate::queues::QueueIdentity::Server(
            identity::MessageId::try_new("msg_gone").expect("stale id"),
        );
        app.queue_selection = Some(stale.clone());
        let mut effects = JoinSet::new();
        let steal = app.queue_key(
            &mut service,
            &mut effects,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
        );
        assert!(steal.is_err(), "a vanished row cannot be steered");
        assert!(effects.is_empty(), "nothing was dispatched");
        assert!(!app.queue_pending);
        app.queue_confirm = Some(stale);
        let cancel = app.queue_key(
            &mut service,
            &mut effects,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        );
        assert!(cancel.is_err(), "a vanished row cannot be cancelled");
        assert!(effects.is_empty(), "nothing was dispatched");
        assert!(!app.queue_pending);
        {
            let state = fake.state();
            let state = state.lock().await;
            assert!(state.admitted_prompts.is_empty());
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn busy_enter_queues_and_f6_steers_explicitly() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let snapshot = service
            .ready_snapshot(server)
            .await
            .expect("ready fake session");
        let mut snapshot = (*snapshot).clone();
        let summary = Arc::make_mut(&mut snapshot.sessions)
            .iter_mut()
            .find(|summary| summary.key == session)
            .expect("fixture session summary");
        summary.activity = SessionActivity::Busy;

        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(Arc::new(snapshot));
        app.drafts.insert(session.clone(), Draft::default());
        let mut effects = JoinSet::new();

        submit_text(&mut app, &mut service, &mut effects, "queued follow-up").await;
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("the queued prompt settles")
            .expect("one prompt task")
            .expect("prompt completion");
        app.complete(&mut service, completion).await;

        if let Some(draft) = app.drafts.get_mut(&session) {
            draft.editor.set_text("steer this now".to_owned());
            draft.pending = false;
        }
        app.submit(&mut service, &mut effects, true)
            .await
            .expect("submit explicit steer");
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("the steered prompt settles")
            .expect("one prompt task")
            .expect("prompt completion");
        app.complete(&mut service, completion).await;

        let state = fake.state();
        let state = state.lock().await;
        let deliveries: Vec<&str> = state
            .admitted_prompts
            .iter()
            .filter_map(|prompt| prompt["delivery"].as_str())
            .collect();
        assert_eq!(
            deliveries,
            ["queue", "steer"],
            "a busy Enter queues while the explicit steer key steers"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_dead_dispatch_releases_its_draft_so_enter_sends_again() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let snapshot = service
            .ready_snapshot(session.server())
            .await
            .expect("ready fake session");

        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(snapshot);
        app.drafts.insert(session.clone(), Draft::default());
        let mut effects: JoinSet<Completion> = JoinSet::new();

        // A dispatch that dies never sends its completion.
        let task = effects.spawn(async move { panic!("dispatch died before settling") });
        app.track_settling(task.id(), &session, false);
        assert!(app.drafts[&session].pending, "the dispatch holds the draft");

        let Some(Err(error)) = effects.join_next_with_id().await else {
            panic!("the panicking dispatch fails its join");
        };
        app.task_failed(error);
        assert!(
            !app.drafts[&session].pending,
            "a dead dispatch must not hold the draft pending"
        );
        assert!(app.settling.is_empty(), "the failed task is forgotten");
        assert_eq!(
            app.notice.text, "An operation failed unexpectedly · details in margarita.log",
            "the failure surfaces through the existing notice"
        );

        if let Some(draft) = app.drafts.get_mut(&session) {
            draft.editor.set_text("send after the failure".to_owned());
        }
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("submit after the failure");
        assert_eq!(
            effects.len(),
            1,
            "Enter dispatches again instead of silently doing nothing"
        );
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("the retried prompt settles")
            .expect("one prompt task")
            .expect("prompt completion");
        app.complete(&mut service, completion).await;
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn busy_server_command_takes_the_composer_delivery_and_client_commands_run_now() {
        let mut config = FakeConfig::long(1);
        config.commands = vec![serde_json::json!({
            "name": "review",
            "description": "Review the change"
        })];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        service
            .load_catalogs(server, location)
            .await
            .expect("request precise location catalog");
        let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(snapshot) = service.snapshot(server) {
                    if snapshot
                        .catalog_for(&session)
                        .is_some_and(|catalog| catalog.commands.loaded().is_some())
                    {
                        break snapshot;
                    }
                }
                updates.recv().await.expect("next fake server snapshot");
            }
        })
        .await
        .expect("location catalog publishes");
        let mut snapshot = (*snapshot).clone();
        let summary = Arc::make_mut(&mut snapshot.sessions)
            .iter_mut()
            .find(|summary| summary.key == session)
            .expect("fixture session summary");
        summary.activity = SessionActivity::Busy;

        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(Arc::new(snapshot));
        app.drafts.insert(session.clone(), Draft::default());
        let mut effects = JoinSet::new();

        // A busy Enter on a server command queues it behind the turn.
        submit_text(&mut app, &mut service, &mut effects, "/review now").await;
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("the queued command settles")
            .expect("one command task")
            .expect("command completion");
        app.complete(&mut service, completion).await;

        // The explicit steer key steers the same command into the turn.
        if let Some(draft) = app.drafts.get_mut(&session) {
            draft.editor.set_text("/review later".to_owned());
            draft.pending = false;
        }
        app.submit(&mut service, &mut effects, true)
            .await
            .expect("submit explicit steer of a command");
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("the steered command settles")
            .expect("one command task")
            .expect("command completion");
        app.complete(&mut service, completion).await;

        // A client-side command never reaches the server, busy or not.
        let detailed_before = app.detailed;
        if let Some(draft) = app.drafts.get_mut(&session) {
            draft.editor.set_text("/transcript".to_owned());
            draft.pending = false;
        }
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("submit a client-side command while busy");
        assert_ne!(app.detailed, detailed_before, "/transcript toggles at once");

        let state = fake.state();
        let state = state.lock().await;
        let runs: Vec<(&str, &str)> = state
            .command_runs
            .iter()
            .map(|body| {
                (
                    body["delivery"].as_str().unwrap_or("none"),
                    body["name"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            runs,
            [("queue", "review"), ("steer", "review")],
            "a busy Enter queues the command and the steer key steers it"
        );
        assert!(
            state.admitted_prompts.is_empty(),
            "client-side and server commands are not prompts"
        );
        drop(state);
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn pending_permission_never_replaces_a_typed_draft() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, _session) = connect_fake(&fake);
        let server = _session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child.clone())
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Permission(_)) {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the first arrival presents the permission");

        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &identity::LocationKey::try_new("/home/terezi/workdir/acceptance")
                .expect("fixture directory"),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .await
        .expect("dismiss the permission");
        assert!(matches!(app.route, Route::Conversation));
        if let Some(draft) = app.drafts.get_mut(&child) {
            draft.editor.set_text("half-written prompt".to_owned());
        }

        for _ in 0..3 {
            app.refresh(&mut service, server).await;
        }
        assert!(
            matches!(app.route, Route::Conversation),
            "a typed draft keeps the request out of the foreground"
        );
        assert_eq!(
            app.drafts.get(&child).expect("draft").editor.text(),
            "half-written prompt",
            "the request never overwrites the draft"
        );
        assert!(app.requests.needs_input(Some(&child)));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn child_permission_auto_presents_while_parent_is_displayed() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let parent = SessionKey::new(
            server,
            SessionId::try_new("ses_accept").expect("parent session"),
        );
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child session"),
        );
        let mut app = App::new(None, None);
        // Seed the child's request into the inbox the way a live
        // PermissionAsked event would: visit the child with a typed draft
        // held, so the request is known but not yet presented, then go
        // back to the parent and let the draft go.
        app.open(&mut service, child.clone())
            .await
            .expect("open the child conversation");
        if let Some(draft) = app.drafts.get_mut(&child) {
            draft.editor.set_text("hold the prompt".to_owned());
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.requests.needs_input(Some(&child)) {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the child's permission publishes");
        assert!(
            matches!(app.route, Route::Conversation),
            "a typed draft keeps the request out of the foreground"
        );
        if let Some(draft) = app.drafts.get_mut(&child) {
            draft.editor.set_text(String::new());
        }
        app.open(&mut service, parent.clone())
            .await
            .expect("open the parent conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Permission(_)) {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the child's permission presents over the parent");
        assert_eq!(app.session, Some(parent.clone()));
        assert!(app.requests.needs_input(Some(&parent)));
        assert!(app.requests.needs_input(Some(&child)));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn child_permission_auto_presents_while_child_is_displayed() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let parent = SessionKey::new(
            server,
            SessionId::try_new("ses_accept").expect("parent session"),
        );
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, parent)
            .await
            .expect("open the parent conversation");
        app.open_child_session(&mut service, &child)
            .await
            .expect("open the child conversation");
        assert_eq!(app.session, Some(child.clone()));
        assert!(app.parent.is_some(), "viewing the child keeps its parent");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Permission(_)) {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the child's permission presents over the child");
        assert_eq!(app.session, Some(child));
        service.shutdown().await.expect("shut down fixture client");
    }

    /// Visits `session` with a typed draft held so its pending request is
    /// known to the inbox but never presented, then clears the draft.
    /// The fake server only reads pending lists for the active session,
    /// so this is how a request enters the inbox the way a live event
    /// would deliver it.
    async fn seed_request_for(
        app: &mut App,
        service: &mut ClientService,
        server: identity::ServerId,
        session: &SessionKey,
    ) {
        app.open(service, session.clone())
            .await
            .expect("open the seeding session");
        if let Some(draft) = app.drafts.get_mut(session) {
            draft.editor.set_text("hold the prompt".to_owned());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            app.refresh(service, server).await;
            if app
                .requests
                .pending()
                .iter()
                .any(|request| &request.session == session)
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out seeding a request for {session}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if let Some(draft) = app.drafts.get_mut(session) {
            draft.editor.set_text(String::new());
        }
    }

    fn acceptance_without_tree_prompts() -> FakeConfig {
        let mut config = FakeConfig::acceptance(1_700_000_000_000);
        config.permissions.remove("ses_child_running");
        config.forms.remove("ses_child_idle");
        config
    }

    fn add_permission(config: &mut FakeConfig, session: &str, id: &str) {
        config.permissions.insert(
            session.to_owned(),
            vec![serde_json::json!({
                "id": id, "sessionID": session,
                "action": "shell", "resources": ["/tmp"],
                "save": ["once"], "message": "Proceed?"
            })],
        );
    }

    #[tokio::test]
    async fn parent_permission_auto_presents_while_a_child_is_displayed() {
        let mut config = acceptance_without_tree_prompts();
        add_permission(&mut config, "ses_accept", "perm_parent");
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let parent = SessionKey::new(server, SessionId::try_new("ses_accept").expect("parent"));
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child"),
        );
        let mut app = App::new(None, None);
        seed_request_for(&mut app, &mut service, server, &parent).await;
        app.open_child_session(&mut service, &child)
            .await
            .expect("open the child");
        let mut updates = service.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Permission(_)) {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the parent permission presents over the child");
        assert_eq!(app.session, Some(child));
        let Route::Permission(screen) = &app.route else {
            panic!("a permission is presented")
        };
        assert_eq!(screen.view.request.session_id.as_str(), "ses_accept");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn sibling_form_auto_presents_while_a_child_is_displayed() {
        let mut config = acceptance_without_tree_prompts();
        config.forms.insert(
            "ses_child_idle".to_owned(),
            vec![serde_json::json!({
                "id": "form_1", "sessionID": "ses_child_idle",
                "title": "Which cache should the workflow keep?",
                "fields": [
                    {"key": "reason", "type": "string", "title": "Reason", "required": true},
                    {"key": "include_target", "type": "boolean", "title": "Cache target/"},
                    {"key": "scope", "type": "string", "title": "Scope", "required": true,
                     "options": [{"value": "lock", "label": "Lockfile"}, {"value": "all", "label": "Whole workspace"}, {"value": "none", "label": "No cache"}]},
                    {"key": "notes", "type": "multiselect", "title": "Notes",
                     "options": [{"value": "linux", "label": "Linux"}, {"value": "windows", "label": "Windows"}, {"value": "macos", "label": "macOS"}]}
                ]
            })],
        );
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let idle = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("sibling"),
        );
        let running = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child"),
        );
        let mut app = App::new(None, None);
        seed_request_for(&mut app, &mut service, server, &idle).await;
        app.open(&mut service, running.clone())
            .await
            .expect("open the running child");
        let mut updates = service.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Question(_)) {
                    break;
                }
                updates.recv().await.expect("form update");
            }
        })
        .await
        .expect("the sibling form presents over the child");
        assert_eq!(app.session, Some(running));
        let Route::Question(question) = &app.route else {
            panic!("a form is presented")
        };
        assert_eq!(question.form().session_id.as_str(), "ses_child_idle");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn sibling_form_double_submit_dispatches_once() {
        let mut config = acceptance_without_tree_prompts();
        config.forms.insert(
            "ses_child_idle".to_owned(),
            vec![serde_json::json!({
                "id": "form_1", "sessionID": "ses_child_idle",
                "title": "Which cache should the workflow keep?",
                "fields": [
                    {"key": "reason", "type": "string", "title": "Reason", "required": true},
                    {"key": "include_target", "type": "boolean", "title": "Cache target/"},
                    {"key": "scope", "type": "string", "title": "Scope", "required": true,
                     "options": [{"value": "lock", "label": "Lockfile"}, {"value": "all", "label": "Whole workspace"}, {"value": "none", "label": "No cache"}]},
                    {"key": "notes", "type": "multiselect", "title": "Notes",
                     "options": [{"value": "linux", "label": "Linux"}, {"value": "windows", "label": "Windows"}, {"value": "macos", "label": "macOS"}]}
                ]
            })],
        );
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let idle = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("sibling"),
        );
        let running = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child"),
        );
        let mut app = App::new(None, None);
        seed_request_for(&mut app, &mut service, server, &idle).await;
        app.open(&mut service, running.clone())
            .await
            .expect("open the running child");
        let mut updates = service.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Question(_)) {
                    break;
                }
                updates.recv().await.expect("form update");
            }
        })
        .await
        .expect("the sibling form presents over the child");
        assert_eq!(app.session, Some(running.clone()));
        let Route::Question(question) = &mut app.route else {
            panic!("a form is presented");
        };
        question.insert_text("because cache");
        // Tab past the boolean to the scope select, then pick an option.
        question.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        question.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        question.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let mut effects = JoinSet::new();
        let submit = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
        app.question_key(&mut service, &mut effects, submit)
            .expect("first submit dispatches");
        assert!(
            app.interaction_pending.contains(&idle),
            "the form session is pending after the first submit"
        );
        app.question_key(&mut service, &mut effects, submit)
            .expect("second submit is a no-op while pending");
        assert_eq!(
            effects.len(),
            1,
            "a second submit while the first is in flight dispatches nothing"
        );
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("reply settles")
            .expect("one interaction effect")
            .expect("the interaction task");
        app.complete(&mut service, completion).await;
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(
                state.form_replies.len(),
                1,
                "exactly one form reply is sent"
            );
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn foreign_tree_request_never_presents_or_counts_for_this_tree() {
        let mut config = acceptance_without_tree_prompts();
        add_permission(&mut config, "ses_old_one", "perm_foreign");
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let foreign = SessionKey::new(server, SessionId::try_new("ses_old_one").expect("foreign"));
        let parent = SessionKey::new(server, SessionId::try_new("ses_accept").expect("parent"));
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child"),
        );
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut app = App::new(None, None);
        seed_request_for(&mut app, &mut service, server, &foreign).await;
        app.open(&mut service, child.clone())
            .await
            .expect("open the child");
        for _ in 0..10 {
            app.refresh(&mut service, server).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            matches!(app.route, Route::Conversation),
            "the foreign prompt never presents"
        );
        assert!(!app.requests.needs_input(Some(&child)));
        assert!(!app.requests.needs_input(Some(&parent)));
        assert!(app.requests.needs_input(Some(&foreign)));
        assert!(app.requests.needs_input(None), "retained for the overview");
        assert!(app.requests.first_visible_for(&child).is_none());
        assert!(app.requests.pending_for_tree(Some(&child)).is_empty());
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("f4 with only a foreign request");
        assert!(
            matches!(app.route, Route::Conversation),
            "f4 does not list another tree"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn f4_lists_only_the_displayed_trees_requests() {
        let mut config = FakeConfig::acceptance(1_700_000_000_000);
        add_permission(&mut config, "ses_old_one", "perm_foreign");
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let foreign = SessionKey::new(server, SessionId::try_new("ses_old_one").expect("foreign"));
        let running = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("running child"),
        );
        let idle = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("idle child"),
        );
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut app = App::new(None, None);
        seed_request_for(&mut app, &mut service, server, &foreign).await;
        seed_request_for(&mut app, &mut service, server, &running).await;
        seed_request_for(&mut app, &mut service, server, &idle).await;
        app.open(&mut service, running.clone())
            .await
            .expect("open the running child");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("open the picker");
        assert!(matches!(app.route, Route::Requests));
        let listed: Vec<SessionKey> = app
            .requests
            .pending_for_tree(app.session.as_ref())
            .iter()
            .map(|r| r.session.clone())
            .collect();
        assert_eq!(listed.len(), 3, "only this tree is listed: {listed:?}");
        assert!(listed.contains(&running) && listed.contains(&idle));
        assert!(!listed.contains(&foreign));
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        )
        .await
        .expect("move within the tree list");
        let selected = app
            .requests
            .selected_request(app.session.as_ref())
            .expect("a tree row is selected");
        assert!(
            selected.session == running || selected.session == idle,
            "selection stays in the tree"
        );
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("open the selected tree request");
        assert!(
            matches!(app.route, Route::Permission(_) | Route::Question(_)),
            "a tree request opens"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn queue_overlay_cancels_the_exact_second_entry() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let accept = SessionKey::new(
            server,
            SessionId::try_new("ses_accept").expect("acceptance session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, accept)
            .await
            .expect("open the acceptance conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.inbox.len() == 2
                        && snapshot
                            .active
                            .as_ref()
                            .is_some_and(|active| Some(&active.key) == app.session.as_ref())
                }) {
                    break;
                }
                updates.recv().await.expect("inbox update");
            }
        })
        .await
        .expect("both queued prompts publish");

        app.open_queue();
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &identity::LocationKey::try_new("/home/terezi/workdir/acceptance")
                .expect("fixture directory"),
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        )
        .await
        .expect("select the second entry");
        assert_eq!(
            app.queue_selection,
            Some(crate::queues::QueueIdentity::Server(
                identity::MessageId::try_new("msg_queue_2").expect("second id")
            )),
            "navigation selects the second row exactly"
        );
        let location = identity::LocationKey::try_new("/home/terezi/workdir/acceptance")
            .expect("fixture directory");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        )
        .await
        .expect("ask to cancel");
        assert!(app.queue_confirm.is_some());
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        )
        .await
        .expect("cancel the selected entry");
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("the cancel settles")
            .expect("one queue task")
            .expect("queue completion");
        app.complete(&mut service, completion).await;

        let state = fake.state();
        let state = state.lock().await;
        let remaining: Vec<&str> = state
            .config
            .inbox
            .get("ses_accept")
            .expect("fixture inbox")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(
            remaining,
            ["msg_queue_1"],
            "only the selected second entry was cancelled"
        );
        assert!(app.queue_confirm.is_none());
        assert!(!app.queue_pending);
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_refused_goal_change_puts_the_typed_command_back() {
        let state = tempfile::tempdir().expect("isolated state");
        let mut service = ClientService::try_new(
            state.path().join("margarita.redb"),
            storage_redb::StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_goal").expect("session"),
        );
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.drafts.insert(session.clone(), Draft::default());
        // The composer was cleared when `/goal` was sent; the refusal comes back.
        app.complete(
            &mut service,
            super::Completion::GoalChange {
                session: session.clone(),
                text: super::Notice::error("Goal not changed · rejected".to_owned()),
                restore: Some("/goal ship it".to_owned()),
            },
        )
        .await;
        assert_eq!(
            app.drafts.get(&session).expect("draft").editor.text(),
            "/goal ship it",
            "the refused command is back in the composer"
        );
        assert!(app.notice.text.contains("Goal not changed"));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_recall_updates_the_captured_session_after_a_route_switch() {
        let state = tempfile::tempdir().expect("isolated state");
        let mut service = ClientService::try_new(
            state.path().join("margarita.redb"),
            storage_redb::StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        let visible = SessionKey::new(server, SessionId::try_new("ses_visible").expect("session"));
        let captured =
            SessionKey::new(server, SessionId::try_new("ses_captured").expect("session"));
        let mut app = App::new(None, None);
        app.session = Some(visible.clone());
        app.drafts.insert(visible.clone(), Draft::default());
        app.drafts.insert(captured.clone(), Draft::default());
        app.complete(
            &mut service,
            super::Completion::Queue {
                session: captured.clone(),
                text: super::Notice::info("Recalled the queued prompt".to_owned()),
                recalled: Some("held prompt".to_owned()),
            },
        )
        .await;
        assert_eq!(
            app.drafts
                .get(&captured)
                .expect("captured draft")
                .editor
                .text(),
            "held prompt",
            "the capture, not the visible route, owns the recalled text"
        );
        assert_eq!(
            app.drafts
                .get(&visible)
                .expect("visible draft")
                .editor
                .text(),
            "",
            "switching routes never borrow another session's recall"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_stale_permission_policy_never_replaces_the_visible_session() {
        let state = tempfile::tempdir().expect("isolated state");
        let mut service = ClientService::try_new(
            state.path().join("margarita.redb"),
            storage_redb::StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        let visible = SessionKey::new(server, SessionId::try_new("ses_visible").expect("session"));
        let child = SessionKey::new(server, SessionId::try_new("ses_child").expect("session"));
        let mut app = App::new(None, None);
        app.session = Some(visible.clone());
        app.complete(
            &mut service,
            super::Completion::PermissionPolicy {
                session: child,
                location: "/srv/child".to_owned(),
                result: Ok(harness_api::PermissionPolicy::new(
                    harness_api::ApprovalPolicy::Never,
                    harness_api::SandboxPolicy::DangerFullAccess,
                )),
            },
        )
        .await;
        assert!(
            app.permission_policy.is_none(),
            "a child read never describes the visible session"
        );
        app.complete(
            &mut service,
            super::Completion::PermissionPolicy {
                session: visible,
                location: "/srv/visible".to_owned(),
                result: Ok(harness_api::PermissionPolicy::new(
                    harness_api::ApprovalPolicy::OnRequest,
                    harness_api::SandboxPolicy::WorkspaceWrite,
                )),
            },
        )
        .await;
        let policy = app.permission_policy.as_ref().expect("visible policy");
        assert_eq!(policy.location, "/srv/visible");
        assert!(matches!(
            policy.result,
            Ok(harness_api::PermissionPolicy {
                approval: harness_api::ApprovalPolicy::OnRequest,
                sandbox: harness_api::SandboxPolicy::WorkspaceWrite,
                ..
            })
        ));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn an_unsupported_native_review_explains_itself() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let snapshot = service
            .ready_snapshot(server)
            .await
            .expect("ready fake session");
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(snapshot);
        app.drafts.insert(
            session,
            Draft {
                editor: Editor::with_text("/review".to_owned()),
                ..Draft::default()
            },
        );
        let mut effects = JoinSet::new();
        let error = app
            .submit(&mut service, &mut effects, false)
            .await
            .expect_err("native review is refused");
        assert!(
            error.to_string().contains("native review is unavailable"),
            "{error}"
        );
        assert!(effects.is_empty());
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn review_falls_back_to_an_advertised_server_command() {
        let mut config = FakeConfig::long(1);
        config.commands = vec![serde_json::json!({"name": "review", "description": "Review"})];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        service
            .load_catalogs(server, location)
            .await
            .expect("request precise location catalog");
        let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(snapshot) = service.snapshot(server) {
                    if snapshot
                        .catalog_for(&session)
                        .is_some_and(|catalog| catalog.commands.loaded().is_some())
                    {
                        break snapshot;
                    }
                }
                updates.recv().await.expect("next fake server snapshot");
            }
        })
        .await
        .expect("location catalog publishes");
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(snapshot);
        app.drafts.insert(
            session,
            Draft {
                editor: Editor::with_text("/review".to_owned()),
                ..Draft::default()
            },
        );
        let mut effects = JoinSet::new();
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("fall through to the advertised command");
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("review command settles")
            .expect("one command effect")
            .expect("command task");
        app.complete(&mut service, completion).await;
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty());
        assert_eq!(state.command_runs.len(), 1);
        assert_eq!(state.command_runs[0]["name"], "review");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn two_pending_interactions_settle_out_of_order_by_session() {
        let mut config = FakeConfig::acceptance(1_700_000_000_000);
        config.permissions.insert(
            "ses_child_idle".to_owned(),
            vec![serde_json::json!({
                "id": "perm_2", "sessionID": "ses_child_idle",
                "action": "shell", "resources": ["/tmp"],
                "save": ["once"], "message": "Second request?"
            })],
        );
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let running = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("running child"),
        );
        let idle = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("idle child"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, running.clone())
            .await
            .expect("open the running child");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.permission().is_some() {
                    break;
                }
                updates.recv().await.expect("first permission");
            }
        })
        .await
        .expect("the first permission publishes");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("focus the first permission");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        )
        .await
        .expect("refuse the first permission");
        assert!(app.interaction_pending.contains(&running));
        app.open(&mut service, idle.clone())
            .await
            .expect("open the idle child");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.permission().is_some() {
                    break;
                }
                updates.recv().await.expect("second permission");
            }
        })
        .await
        .expect("the second permission publishes");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("focus the second permission");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        )
        .await
        .expect("refuse the second permission");
        assert!(app.interaction_pending.contains(&idle));
        let mut completions = Vec::new();
        for _ in 0..2 {
            completions.push(
                tokio::time::timeout(Duration::from_secs(5), effects.join_next())
                    .await
                    .expect("interaction settles")
                    .expect("interaction effect")
                    .expect("interaction task"),
            );
        }
        let mut idle_completion = None;
        let mut running_completion = None;
        for completion in completions {
            match &completion {
                super::Completion::Interaction { session, .. } if *session == idle => {
                    idle_completion = Some(completion);
                }
                super::Completion::Interaction { session, .. } if *session == running => {
                    running_completion = Some(completion);
                }
                _ => panic!("unexpected interaction completion"),
            }
        }
        let idle_completion = idle_completion.expect("idle completion");
        let running_completion = running_completion.expect("running completion");
        app.notice.clear();
        app.complete(&mut service, idle_completion).await;
        assert_eq!(app.notice.text, "Reply recorded");
        assert!(
            app.interaction_pending.contains(&running),
            "the other session's reply is still pending"
        );
        app.complete(&mut service, running_completion).await;
        assert!(
            app.interaction_pending.is_empty(),
            "both replies have settled"
        );
        assert_eq!(
            app.notice.text, "Reply recorded",
            "the later completion for another session does not clear this notice"
        );
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.permission_replies.len(), 2);
            for id in ["perm_1", "perm_2"] {
                assert!(
                    state
                        .permission_replies
                        .contains(&(id.to_owned(), "reject".to_owned())),
                    "{id} was answered"
                );
            }
            assert!(state.admitted_prompts.is_empty());
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_cross_host_child_is_refused_rather_than_opened_on_the_wrong_host() {
        let mut config_a = FakeConfig::long(1);
        config_a.session_jobs.insert(
            "ses_long".to_owned(),
            vec![serde_json::json!({
                "id": "job_cross", "sessionID": "ses_long", "kind": "subagent",
                "status": "running", "title": "child on the other host",
                "childSessionID": "ses_cross"
            })],
        );
        let mut config_b = FakeConfig::long(1);
        config_b.sessions[0]["id"] = serde_json::json!("ses_cross");
        config_b.sessions[0]["title"] = serde_json::json!("Cross-host child");
        let first_fake = FakeServer::start(config_a)
            .await
            .expect("first fake server");
        let second_fake = FakeServer::start(config_b)
            .await
            .expect("second fake server");
        let state = tempfile::tempdir().expect("temporary Margarita state");
        let mut service = ClientService::try_new(
            state.path().join("margarita.redb"),
            storage_redb::StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let first_server = ServerId::new();
        let second_server = ServerId::new();
        for (server, fake) in [(first_server, &first_fake), (second_server, &second_fake)] {
            service
                .register_server(
                    server,
                    ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                        .expect("fake endpoint"),
                    None,
                    None,
                    client_core::ServerLocality::Local,
                )
                .expect("register fake server");
            service
                .ready_snapshot(server)
                .await
                .expect("fake server ready");
        }
        let parent = SessionKey::new(
            first_server,
            SessionId::try_new("ses_long").expect("parent session"),
        );
        let cross = SessionKey::new(
            second_server,
            SessionId::try_new("ses_cross").expect("cross-host child"),
        );
        let mut updates = service.subscribe();
        let mut app = App::new(None, None);
        app.open(&mut service, parent.clone())
            .await
            .expect("open the parent");
        app.route = Route::Jobs;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, first_server).await;
                if app.jobs.selected_job().is_some() {
                    break;
                }
                updates.recv().await.expect("job update");
            }
        })
        .await
        .expect("the cross-host job publishes");
        let error = app
            .open_child(&mut service)
            .await
            .expect_err("a child on another host is not silently opened here");
        let message = format!("{error:#}");
        assert!(
            message.contains("not in the server snapshot"),
            "the refusal names the missing local session: {message}"
        );
        assert_eq!(app.session, Some(parent), "the parent stays visible");
        assert!(
            service.snapshot(second_server).is_some_and(|snapshot| {
                snapshot.sessions.iter().any(|summary| summary.key == cross)
            }),
            "the child really exists on the other host"
        );
        assert!(
            service.snapshot(first_server).is_some_and(|snapshot| {
                !snapshot
                    .sessions
                    .iter()
                    .any(|summary| summary.key.session() == cross.session())
            }),
            "the parent host does not list the child"
        );
        service.shutdown().await.expect("shut down fixture client");
        first_fake.shutdown();
        second_fake.shutdown();
    }

    /// Amaretto subagents over the fake daemon: they appear in the jobs
    /// panel with their lifecycle word, open as their own session, and
    /// follow spawn, progress, failure and cancel through the same
    /// re-read the OpenCode subagents use.
    #[cfg(unix)]
    mod amaretto_subagents {
        use std::time::Duration;

        use amaretto_proto::client::CorePresence;
        use amaretto_proto::client::SessionMeta;
        use amaretto_proto::client::SessionState;
        use amaretto_proto::client::TurnState;
        use fake_amaretto::assistant_message_event;
        use fake_amaretto::session_meta;
        use fake_amaretto::turn_ended_event;
        use fake_amaretto::user_message_event;
        use fake_amaretto::FakeDaemon;
        use fake_amaretto::Scenario;
        use fake_amaretto::SessionScenario;
        use identity::{ServerId, SessionId, SessionKey};
        use serde_json::json;
        use tokio::task::JoinSet;

        use super::{App, Route};
        use crate::service::ClientService;

        const PARENT: &str = "ses_amaretto_parent";
        /// Spawned mid-session, after the parent is already open.
        const SPAWNED: &str = "ses_child_spawned";
        const CANCEL: &str = "ses_child_cancel";
        const DONE: &str = "ses_child_done";
        const FAILED: &str = "ses_child_failed";
        const CUT: &str = "ses_child_cut";
        const FINAL_ANSWER: &str = "The log has three errors.";

        /// The parent and five children, one per lifecycle the panel shows:
        /// two still running, one completed with a final answer, one failed,
        /// and one interrupted.
        fn scenario() -> Scenario {
            Scenario::default()
                .with_session(
                    SessionScenario::new(session_meta(PARENT))
                        .event(user_message_event(
                            1,
                            "index the docs and summarize the log",
                        ))
                        .event(assistant_message_event(2, "Two agents are working.")),
                )
                .with_session(
                    SessionScenario::new(child_meta(CANCEL, "scan the cache"))
                        .state(state(TurnState::Running))
                        .active_turn("t-cancel"),
                )
                .with_session(
                    SessionScenario::new(child_meta(DONE, "summarize the log"))
                        .event(user_message_event(1, "summarize the log"))
                        .event(assistant_message_event(2, FINAL_ANSWER))
                        .event(turn_ended_event(3, "t-done", "end_turn")),
                )
                .with_session(
                    SessionScenario::new(child_meta(FAILED, "run the migration"))
                        .event(user_message_event(1, "run the migration"))
                        .event(turn_ended_event(2, "t-failed", "error")),
                )
                .with_session(
                    SessionScenario::new(child_meta(CUT, "walk the tree"))
                        .event(user_message_event(1, "walk the tree"))
                        .event(turn_ended_event(2, "t-cut", "interrupted")),
                )
        }

        fn child_meta(id: &str, label: &str) -> SessionMeta {
            let mut meta = session_meta(id);
            meta.kind = "subagent".to_owned();
            meta.parent_id = Some(PARENT.to_owned());
            meta.label = Some(label.to_owned());
            meta
        }

        fn state(turn: TurnState) -> SessionState {
            SessionState {
                core: CorePresence::Ready,
                turn,
            }
        }

        /// A parent with a registered Amaretto profile, the same way the
        /// service tests register one.
        fn service_for(
            directory: &std::path::Path,
            socket: &std::path::Path,
        ) -> (ClientService, ServerId, SessionKey) {
            let store =
                storage_redb::Store::open(&directory.join("profiles.redb")).expect("profile store");
            let server = profiles::add_amaretto_profile(&store, socket, directory)
                .expect("saved Amaretto profile");
            let connector = profiles::amaretto_connector(&store, server)
                .expect("read the Amaretto connector")
                .expect("the saved profile has a connector");
            let parent = SessionKey::new(
                server,
                SessionId::try_new(PARENT).expect("valid fake Amaretto session id"),
            );
            let mut service = ClientService::try_new(
                directory.join("margarita.redb"),
                storage_redb::StorageConfig::default(),
                tokio::runtime::Handle::current(),
            )
            .expect("create Margarita service");
            service
                .register_connector(
                    server,
                    connector,
                    Some(parent.clone()),
                    client_core::ServerLocality::Local,
                )
                .expect("register the Amaretto profile");
            (service, server, parent)
        }

        fn child_key(server: ServerId, child: &str) -> SessionKey {
            SessionKey::new(server, SessionId::try_new(child).expect("child session id"))
        }

        /// Reads the jobs panel until `ready` accepts it, refreshing after
        /// each snapshot. Fails after five seconds with what was listed.
        async fn jobs_until(
            app: &mut App,
            service: &mut ClientService,
            server: ServerId,
            ready: impl Fn(&[runtime::JobInfo]) -> bool,
        ) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                app.refresh(service, server).await;
                if ready(app.jobs.jobs()) {
                    return;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for the jobs panel: {:?}",
                    app.jobs
                        .jobs()
                        .iter()
                        .map(|job| (job.id.as_str(), job.status.as_str()))
                        .collect::<Vec<_>>()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        /// Refreshes the app until the server snapshot lists `key`, as the event
        /// loop does on each update. Fails after five seconds.
        async fn wait_for_session(
            app: &mut App,
            service: &mut ClientService,
            server: ServerId,
            key: &SessionKey,
        ) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                app.refresh(service, server).await;
                let listed = service.snapshot(server).is_some_and(|snapshot| {
                    snapshot.sessions.iter().any(|summary| summary.key == *key)
                });
                if listed {
                    return;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for {key} in the server snapshot"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        fn lists_status(jobs: &[runtime::JobInfo], id: &str, status: &str) -> bool {
            jobs.iter()
                .any(|job| job.id == id && job.kind == "subagent" && job.status == status)
        }

        /// A child the parent starts while it is open: running from its first read.
        fn spawned_child() -> SessionScenario {
            SessionScenario::new(child_meta(SPAWNED, "index the docs"))
                .state(state(TurnState::Running))
                .active_turn("t-spawn")
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn subagents_list_as_jobs_and_open_their_child() {
            let directory = tempfile::tempdir().expect("temporary Margarita state");
            let daemon = FakeDaemon::start(scenario())
                .await
                .expect("bind fake daemon");
            let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
            service
                .ready_snapshot(server)
                .await
                .expect("the Amaretto profile becomes ready");
            let mut app = App::new(None, None);
            app.open(&mut service, parent.clone())
                .await
                .expect("open the parent");
            app.route = Route::Jobs;

            jobs_until(&mut app, &mut service, server, |jobs| {
                lists_status(jobs, CANCEL, "running")
                    && lists_status(jobs, DONE, "completed")
                    && lists_status(jobs, FAILED, "error")
                    && lists_status(jobs, CUT, "cancelled")
            })
            .await;
            let listed = app.jobs.jobs();
            let done = listed.iter().find(|job| job.id == DONE).expect("done");
            assert_eq!(done.title.as_deref(), Some("summarize the log"));
            assert_eq!(done.child_session_id.as_deref(), Some(DONE));
            assert_eq!(done.shell_id, None);

            // The child reaches the session catalog through the parent watch,
            // which is a separate read from the jobs list.
            wait_for_session(&mut app, &mut service, server, &child_key(server, DONE)).await;

            // Opening the completed child moves into the child's own session,
            // whose transcript holds its final answer.
            app.jobs.select(DONE);
            app.open_child(&mut service)
                .await
                .expect("open the completed child");
            assert_eq!(app.session, Some(child_key(server, DONE)));
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let answered = service.snapshot(server).is_some_and(|snapshot| {
                    snapshot.active.as_ref().is_some_and(|active| {
                        active.key == child_key(server, DONE)
                            && active.items.iter().any(|item| item.body == FINAL_ANSWER)
                    })
                });
                if answered {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the opened child never showed its final answer"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            service.shutdown().await.expect("shut down fixture client");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn subagent_spawn_progress_and_cancel_reach_the_jobs_panel() {
            let directory = tempfile::tempdir().expect("temporary Margarita state");
            let daemon = FakeDaemon::start(scenario())
                .await
                .expect("bind fake daemon");
            let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
            service
                .ready_snapshot(server)
                .await
                .expect("the Amaretto profile becomes ready");
            let mut app = App::new(None, None);
            app.open(&mut service, parent.clone())
                .await
                .expect("open the parent");
            app.route = Route::Jobs;
            jobs_until(&mut app, &mut service, server, |jobs| {
                lists_status(jobs, CANCEL, "running")
            })
            .await;

            // Spawn: the parent starts a child mid-session. The child exists
            // only from here on, and the parent's child-start event is what
            // makes the adapter re-read the parent's jobs.
            daemon.add_session(&spawned_child());
            daemon
                .append_event(
                    PARENT,
                    amaretto_proto::events::RESOURCE_STARTED,
                    json!({"kind": "child", "id": SPAWNED, "name": "index the docs"}),
                )
                .expect("child spawn event");
            jobs_until(&mut app, &mut service, server, |jobs| {
                lists_status(jobs, SPAWNED, "running")
            })
            .await;

            // Progress: the spawned child finishes and the panel follows.
            daemon
                .append_event(
                    SPAWNED,
                    amaretto_proto::events::TURN_ENDED,
                    json!({"turn_id": "t-spawn", "reason": "end_turn"}),
                )
                .expect("child turn ends");
            daemon.broadcast_state(SPAWNED, state(TurnState::Idle));
            daemon
                .append_event(
                    PARENT,
                    amaretto_proto::events::RESOURCE_ENDED,
                    json!({"kind": "child", "id": SPAWNED}),
                )
                .expect("child end event");
            jobs_until(&mut app, &mut service, server, |jobs| {
                lists_status(jobs, SPAWNED, "completed")
            })
            .await;

            // Cancel: stopping the selected running child interrupts that
            // child session, and the panel shows it cancelled.
            wait_for_session(&mut app, &mut service, server, &child_key(server, CANCEL)).await;
            app.jobs.select(CANCEL);
            let mut effects = JoinSet::new();
            app.stop_selected_child(&service, &mut effects)
                .expect("stop the selected child");
            effects
                .join_next()
                .await
                .expect("the stop was started")
                .expect("the stop task finishes");
            let interrupted = daemon
                .received_of_type(amaretto_proto::client::SESSION_INTERRUPT)
                .iter()
                .any(|frame| frame.sid.as_deref() == Some(CANCEL));
            assert!(interrupted, "the child received an interrupt");
            jobs_until(&mut app, &mut service, server, |jobs| {
                lists_status(jobs, CANCEL, "cancelled")
            })
            .await;
            service.shutdown().await.expect("shut down fixture client");
        }

        /// Opens the running CANCEL child from its parent, with the parent
        /// jobs panel read first, the way the agent list is reached.
        async fn open_running_child(
            app: &mut App,
            service: &mut ClientService,
            server: ServerId,
            parent: &SessionKey,
        ) -> SessionKey {
            let child = child_key(server, CANCEL);
            app.open(service, parent.clone())
                .await
                .expect("open the parent");
            app.route = Route::Jobs;
            jobs_until(app, service, server, |jobs| {
                lists_status(jobs, CANCEL, "running")
            })
            .await;
            wait_for_session(app, service, server, &child).await;
            app.open_child_session(service, &child)
                .await
                .expect("open the running child");
            assert_eq!(app.session, Some(child.clone()));
            child
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn esc_stops_a_busy_child_without_returning() {
            let directory = tempfile::tempdir().expect("temporary Margarita state");
            let daemon = FakeDaemon::start(scenario())
                .await
                .expect("bind fake daemon");
            let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
            service
                .ready_snapshot(server)
                .await
                .expect("the Amaretto profile becomes ready");
            let mut app = App::new(None, None);
            let child = open_running_child(&mut app, &mut service, server, &parent).await;
            // The child must be working, or Esc would take the idle path
            // and return to the parent.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .session_activity()
                    .is_some_and(runtime::SessionActivity::is_working)
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for the child to report busy"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let location =
                identity::LocationKey::try_new("/srv/child-esc").expect("fixture directory");
            let mut effects = JoinSet::new();
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Esc,
                    crossterm::event::KeyModifiers::NONE,
                ),
            )
            .await
            .expect("esc in the busy child");
            assert_eq!(
                app.session,
                Some(child.clone()),
                "esc in a working child stops it and stays in the child"
            );
            assert!(app.parent.is_some(), "the parent is still retained");
            let completion = effects
                .join_next()
                .await
                .expect("the interrupt was started")
                .expect("the interrupt task finishes");
            let crate::app::Completion::Notice { session, text } = completion else {
                panic!("the child's esc completes as the child interrupt notice");
            };
            assert_eq!(session, Some(child.clone()), "the notice names the child");
            assert_eq!(text.text, "Child interrupt requested");
            let interrupted = daemon
                .received_of_type(amaretto_proto::client::SESSION_INTERRUPT)
                .iter()
                .any(|frame| frame.sid.as_deref() == Some(CANCEL));
            assert!(interrupted, "the working child received an interrupt");
            service.shutdown().await.expect("shut down fixture client");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn esc_returns_from_an_idle_child_to_its_parent() {
            let directory = tempfile::tempdir().expect("temporary Margarita state");
            let daemon = FakeDaemon::start(scenario())
                .await
                .expect("bind fake daemon");
            let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
            service
                .ready_snapshot(server)
                .await
                .expect("the Amaretto profile becomes ready");
            let mut app = App::new(None, None);
            app.open(&mut service, parent.clone())
                .await
                .expect("open the parent");
            app.route = Route::Jobs;
            jobs_until(&mut app, &mut service, server, |jobs| {
                lists_status(jobs, DONE, "completed")
            })
            .await;
            let child = child_key(server, DONE);
            wait_for_session(&mut app, &mut service, server, &child).await;
            app.open_child_session(&mut service, &child)
                .await
                .expect("open the idle child");
            assert_eq!(app.session, Some(child));
            let location =
                identity::LocationKey::try_new("/srv/child-idle-esc").expect("fixture directory");
            let mut effects = JoinSet::new();
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Esc,
                    crossterm::event::KeyModifiers::NONE,
                ),
            )
            .await
            .expect("esc in the idle child");
            assert_eq!(
                app.session,
                Some(parent),
                "esc in an idle child returns to the parent"
            );
            assert!(app.parent.is_none(), "no longer viewing a child");
            assert!(effects.is_empty(), "an idle child dispatches no interrupt");
            service.shutdown().await.expect("shut down fixture client");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn down_in_a_child_shows_the_agent_menu_with_its_main_row() {
            let directory = tempfile::tempdir().expect("temporary Margarita state");
            let daemon = FakeDaemon::start(scenario())
                .await
                .expect("bind fake daemon");
            let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
            service
                .ready_snapshot(server)
                .await
                .expect("the Amaretto profile becomes ready");
            let mut app = App::new(None, None);
            let child = open_running_child(&mut app, &mut service, server, &parent).await;
            let location =
                identity::LocationKey::try_new("/srv/child-menu").expect("fixture directory");
            let mut effects = JoinSet::new();
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Down,
                    crossterm::event::KeyModifiers::NONE,
                ),
            )
            .await
            .expect("down in the child");
            assert_eq!(app.agent_focus, Some(0), "down focuses the agent list");
            let rows = app.agent_rows();
            assert!(
                matches!(rows.first(), Some(crate::app::draw::AgentRowData::Main)),
                "the menu renders with its Main row: {rows:?}"
            );
            assert!(
                rows.iter().any(|row| matches!(
                    row,
                    crate::app::draw::AgentRowData::Child { child_key, .. } if *child_key == child
                )),
                "the menu still lists the running child: {rows:?}"
            );
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                ),
            )
            .await
            .expect("enter on the Main row");
            assert_eq!(app.session, Some(parent), "Main returns to the parent");
            service.shutdown().await.expect("shut down fixture client");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn parent_jobs_reconcile_while_a_child_is_displayed() {
            let directory = tempfile::tempdir().expect("temporary Margarita state");
            let daemon = FakeDaemon::start(scenario())
                .await
                .expect("bind fake daemon");
            let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
            service
                .ready_snapshot(server)
                .await
                .expect("the Amaretto profile becomes ready");
            let mut app = App::new(None, None);
            let viewed = open_running_child(&mut app, &mut service, server, &parent).await;
            assert!(
                app.parent.is_some(),
                "the retained parent view must exist while viewing a child"
            );

            // A new sibling starts while the first child is displayed.
            // The retained parent jobs must pick it up instead of
            // staying frozen at the moment the child was opened.
            daemon.add_session(&spawned_child());
            daemon
                .append_event(
                    PARENT,
                    amaretto_proto::events::RESOURCE_STARTED,
                    json!({"kind": "child", "id": SPAWNED, "name": "index the docs"}),
                )
                .expect("child spawn event");
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                app.refresh(&mut service, server).await;
                let spawned_running = app.root_jobs().jobs().iter().any(|job| {
                    job.child_session_id.as_deref() == Some(SPAWNED) && job.status == "running"
                });
                if spawned_running {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the new sibling never appeared in the retained parent jobs: {:?}",
                    app.root_jobs()
                        .jobs()
                        .iter()
                        .map(|job| (job.id.as_str(), job.status.as_str()))
                        .collect::<Vec<_>>()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                app.agent_rows().iter().any(|row| matches!(
                    row,
                    crate::app::draw::AgentRowData::Child { child_key, .. }
                        if child_key.session().as_str() == SPAWNED
                )),
                "the agent list shows the new sibling"
            );

            // Both children finish while the first is still displayed:
            // neither may keep showing as running or offer stop.
            for (child, turn) in [(CANCEL, "t-cancel"), (SPAWNED, "t-spawn")] {
                daemon
                    .append_event(
                        child,
                        amaretto_proto::events::TURN_ENDED,
                        json!({"turn_id": turn, "reason": "end_turn"}),
                    )
                    .expect("child turn ends");
                daemon.broadcast_state(child, state(TurnState::Idle));
                daemon
                    .append_event(
                        PARENT,
                        amaretto_proto::events::RESOURCE_ENDED,
                        json!({"kind": "child", "id": child}),
                    )
                    .expect("child end event");
            }
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                app.refresh(&mut service, server).await;
                let still_running = app
                    .root_jobs()
                    .jobs()
                    .iter()
                    .filter(|job| {
                        matches!(
                            job.child_session_id.as_deref(),
                            Some(CANCEL) | Some(SPAWNED)
                        )
                    })
                    .any(|job| job.status == "running");
                if !still_running {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "finished children still show running in the retained parent jobs: {:?}",
                    app.root_jobs()
                        .jobs()
                        .iter()
                        .map(|job| (job.id.as_str(), job.status.as_str()))
                        .collect::<Vec<_>>()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                !app.agent_rows().iter().any(|row| matches!(
                    row,
                    crate::app::draw::AgentRowData::Child { child_key, .. }
                        if child_key.session().as_str() == CANCEL
                            || child_key.session().as_str() == SPAWNED
                )),
                "finished children leave the agent list: {:?}",
                app.agent_rows()
            );
            // And the finished child's row no longer offers stop.
            app.root_jobs_mut().select(CANCEL);
            let mut effects = JoinSet::new();
            app.stop_selected_child(&service, &mut effects)
                .expect("stop on a finished child is a no-op");
            assert!(
                effects.is_empty(),
                "a finished child spawns no stop dispatch"
            );
            assert_eq!(app.session, Some(viewed));
            service.shutdown().await.expect("shut down fixture client");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn switching_away_expires_a_pending_interrupt() {
            let directory = tempfile::tempdir().expect("temporary Margarita state");
            let daemon = FakeDaemon::start(scenario())
                .await
                .expect("bind fake daemon");
            let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
            service
                .ready_snapshot(server)
                .await
                .expect("the Amaretto profile becomes ready");
            let mut app = App::new(None, None);
            app.open(&mut service, parent.clone())
                .await
                .expect("open the parent");
            app.route = Route::Jobs;
            jobs_until(&mut app, &mut service, server, |jobs| {
                lists_status(jobs, DONE, "completed") && lists_status(jobs, CANCEL, "running")
            })
            .await;
            wait_for_session(&mut app, &mut service, server, &child_key(server, DONE)).await;

            // An interrupt press on the parent is in flight when the
            // user switches away to a child and back. The press must
            // expire at the switch, not announce the parent's next
            // turn whenever it happens to end.
            app.track_pending_interrupt(parent.clone());
            app.jobs.select(DONE);
            app.open_child(&mut service)
                .await
                .expect("open the completed child");
            assert_eq!(app.session, Some(child_key(server, DONE)));
            assert!(
                app.pending_interrupts.is_empty(),
                "switching away expires the parent press"
            );
            app.return_to_parent(&mut service)
                .await
                .expect("return to the parent");
            assert_eq!(app.session, Some(parent));
            app.notice.clear();
            app.refresh(&mut service, server).await;
            assert!(
                app.pending_interrupts.is_empty(),
                "switching back does not resurrect the press"
            );
            assert_ne!(
                app.notice.text, "Interrupted",
                "an expired press announces nothing on return"
            );
            service.shutdown().await.expect("shut down fixture client");
        }
    }

    #[tokio::test]
    async fn usage_popup_reads_the_subscribed_detail_over_the_conversation() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.usage_now().is_some() {
                    break;
                }
                updates.recv().await.expect("detail snapshot");
            }
        })
        .await
        .expect("usage detail publishes");
        let mut effects = JoinSet::new();
        app.open_usage(&service, &mut effects)
            .expect("open usage popup");
        while let Some(completion) =
            tokio::time::timeout(Duration::from_secs(5), effects.join_next())
                .await
                .expect("usage limits settle")
        {
            app.complete(&mut service, completion.expect("usage limit task"))
                .await;
        }
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24))
            .expect("test backend");
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw usage");
        let buffer = terminal.backend().buffer();
        let painted: String = (0..24)
            .map(|row| row_text(buffer, row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(painted.contains("Context"), "usage context: {painted}");
        assert!(
            painted.contains("Input") && painted.contains("Cost"),
            "usage totals: {painted}"
        );
        assert!(
            painted.contains("Limits"),
            "usage windows are read and named: {painted}"
        );
        assert!(
            painted.contains("esc to close"),
            "hints byline visible: {painted}"
        );
        let mut tiny = ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8))
            .expect("tiny usage backend");
        tiny.draw(|frame| app.render(frame)).expect("tiny usage");
        let tiny_text: String = (0..8)
            .map(|row| row_text(tiny.backend().buffer(), row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            tiny_text.contains("Usage"),
            "tiny usage keeps a title: {tiny_text}"
        );
        assert!(
            tiny_text.contains("esc to close"),
            "tiny usage keeps an escape hint: {tiny_text}"
        );
        assert_eq!(
            row_text(tiny.backend().buffer(), 7).trim_end(),
            "  esc to close"
        );
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let mut effects = JoinSet::new();
        app.key(&mut service, &mut effects, server, &location, escape)
            .await
            .expect("dismiss usage");
        assert!(matches!(app.route, Route::Conversation));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    #[ignore = "manual performance measurement on this machine"]
    async fn measure_long_session_draw_latency() {
        let fake = FakeServer::start(FakeConfig::long(300))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open long conversation");
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.items.len() > 100)
                {
                    break;
                }
                updates.recv().await.expect("long history update");
            }
        })
        .await
        .expect("long history loads");
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36))
            .expect("benchmark backend");
        for _ in 0..5 {
            terminal.draw(|frame| app.render(frame)).expect("warmup");
        }
        // Streaming samples: mutate the scroll position between draws so
        // every sample paints changed rows instead of re-presenting the
        // identical frame through warm caches.
        let mut samples = Vec::with_capacity(100);
        for index in 0..100 {
            let shift = if index % 2 == 0 { 3 } else { -3 };
            app.transcript
                .scroll(shift, app.transcript_area.width, app.transcript_area.height);
            let started = std::time::Instant::now();
            terminal
                .draw(|frame| app.render(frame))
                .expect("benchmark draw");
            samples.push(started.elapsed());
        }
        samples.sort_unstable();
        let at = |percent: usize| samples[samples.len() * percent / 100];
        // Cold samples: a fresh backend per draw, first paint included.
        let mut cold_samples = Vec::with_capacity(20);
        for index in 0..20 {
            let shift = if index % 2 == 0 { -3 } else { 3 };
            app.transcript
                .scroll(shift, app.transcript_area.width, app.transcript_area.height);
            let mut fresh = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36))
                .expect("cold benchmark backend");
            let started = std::time::Instant::now();
            fresh.draw(|frame| app.render(frame)).expect("cold draw");
            cold_samples.push(started.elapsed());
        }
        cold_samples.sort_unstable();
        let cold_at = |percent: usize| cold_samples[cold_samples.len() * percent / 100];
        let row_count = app
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .map_or(0, |active| active.items.len());
        // Key+draw together: the latency a keystroke actually costs,
        // repaint included.
        let mut input_samples = Vec::with_capacity(80);
        let mut effects = JoinSet::new();
        let location = LocationKey::try_new("/srv/long").expect("location");
        for _ in 0..80 {
            let started = std::time::Instant::now();
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            )
            .await
            .expect("benchmark key");
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            )
            .await
            .expect("benchmark backspace");
            terminal
                .draw(|frame| app.render(frame))
                .expect("benchmark key draw");
            input_samples.push(started.elapsed());
        }
        input_samples.sort_unstable();
        let input_at = |percent: usize| input_samples[input_samples.len() * percent / 100];
        println!(
            "margarita long-session streaming draw ({row_count} rows, 120x36): p50={:?} p95={:?}",
            at(50),
            at(95)
        );
        println!(
            "margarita long-session cold draw ({row_count} rows, 120x36): p50={:?} p95={:?}",
            cold_at(50),
            cold_at(95)
        );
        println!(
            "margarita long-session key+draw latency: p50={:?} p95={:?}",
            input_at(50),
            input_at(95)
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn expand_pastes_keeps_unknown_placeholders_literal() {
        let mut pastes = std::collections::BTreeMap::new();
        pastes.insert(1, "stored text".to_owned());
        assert_eq!(
            super::expand_pastes("[Pasted text #1 · 11 chars] rest", &pastes),
            "stored text rest"
        );
        assert_eq!(
            super::expand_pastes("[Pasted text #99 · 11 chars]", &pastes),
            "[Pasted text #99 · 11 chars]",
            "a hand-typed placeholder with an unknown number is sent literally"
        );
        assert_eq!(
            super::expand_pastes(
                "[Pasted text #x later [Pasted text #1 · 11 chars] end",
                &pastes
            ),
            "[Pasted text #x later stored text end",
            "a malformed fragment is literal and scanning continues to a real paste"
        );
        assert_eq!(
            super::expand_pastes(
                "[Pasted text #7 unfinished [Pasted text #1 · 11 chars]",
                &pastes
            ),
            "[Pasted text #7 unfinished stored text",
            "digits with no closing bracket of their own do not swallow a later paste"
        );
    }

    #[tokio::test]
    async fn a_service_stop_exit_flushes_the_outstanding_draft() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.paste(&mut service, "draft kept by the exit flush")
            .await;
        assert!(
            !app.draft_saves.is_empty(),
            "the paste schedules a draft save that is not yet due"
        );
        // Drive the real event loop with a never-yielding input stream
        // and an update channel whose sender is already dropped: the
        // closed channel is the service-stop error exit, taken while
        // the draft save is still outstanding. A fixed-size viewport
        // keeps the terminal off the real stdout and its size query.
        let mut terminal = ratatui::Terminal::with_options(
            ratatui::backend::CrosstermBackend::new(std::io::sink()),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 100, 24)),
            },
        )
        .expect("test terminal");
        let (sender, mut updates) =
            tokio::sync::broadcast::channel::<Arc<runtime::ServerSnapshot>>(1);
        drop(sender);
        let mut events =
            futures_util::stream::pending::<std::io::Result<crossterm::event::Event>>();
        let mut effects = JoinSet::new();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            super::run_loop(
                &mut app,
                &mut terminal,
                &mut service,
                session.server(),
                location,
                None,
                &mut events,
                &mut updates,
                &mut effects,
            ),
        )
        .await
        .expect("the loop exits when the update channel closes");
        let error = result.expect_err("a closed update channel is an error exit");
        assert!(
            error.to_string().contains("client service stopped"),
            "the exit is the service-stop error, not a clean quit: {error}"
        );
        let scope = draft_store::scope(&session);
        let stored = service
            .storage()
            .read_draft(session.server(), scope.key())
            .await
            .expect("read stored draft")
            .expect("the error exit from the loop stores the outstanding draft");
        assert_eq!(stored.text, "draft kept by the exit flush");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_large_paste_shows_a_placeholder_and_submits_the_full_text() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let big = "x".repeat(50_000);
        app.paste(&mut service, &big).await;
        let shown = app
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text()
            .to_owned();
        assert_eq!(shown, "[Pasted text #1 · 50,000 chars]");
        // The stored draft holds the full text, not the placeholder.
        let mut effects = JoinSet::new();
        app.flush_due_drafts(&mut effects, true);
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("draft save settles")
        {
            app.complete(&mut service, done.expect("draft save effect"))
                .await;
        }
        let scope = draft_store::scope(&session);
        let stored = service
            .storage()
            .read_draft(session.server(), scope.key())
            .await
            .expect("read stored draft")
            .expect("stored draft");
        assert_eq!(stored.text, big, "the stored draft holds the full text");
        // Submitting sends the full text whole.
        let mut effects = JoinSet::new();
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("submit the collapsed paste");
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("prompt settles")
        {
            app.complete(&mut service, done.expect("prompt effect"))
                .await;
        }
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.admitted_prompts.len(), 1);
            assert_eq!(state.admitted_prompts[0]["payload"]["text"], big);
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn mouse_motion_does_not_need_a_redraw() {
        use crossterm::event::Event;
        use crossterm::event::MouseEvent;
        let moved = MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        assert!(!event_needs_draw(&Event::Mouse(moved)));
        let down = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        assert!(event_needs_draw(&Event::Mouse(down)));
        let drag = MouseEvent {
            kind: crossterm::event::MouseEventKind::Drag(MouseButton::Left),
            column: 5,
            row: 6,
            modifiers: KeyModifiers::NONE,
        };
        assert!(event_needs_draw(&Event::Mouse(drag)));
        let wheel = MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        assert!(event_needs_draw(&Event::Mouse(wheel)));
        assert!(event_needs_draw(&Event::Resize(80, 24)));
        let mut release = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        release.kind = crossterm::event::KeyEventKind::Release;
        assert!(!event_needs_draw(&Event::Key(release)));
    }

    #[tokio::test]
    async fn a_panicking_task_sets_a_notice_instead_of_exiting() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        let mut effects = JoinSet::new();
        effects.spawn(async {
            panic!("intentional task panic for the failure-handling test");
            #[allow(unreachable_code)]
            Completion::DraftSaved {
                session: SessionKey::new(ServerId::new(), SessionId::try_new("ses_x").expect("id")),
                result: Ok(()),
            }
        });
        let failed = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("task settles")
            .expect("task result");
        let error = match failed {
            Ok(_) => panic!("the task panicked"),
            Err(e) => e,
        };
        app.task_failed(error);
        assert!(
            app.notice.text.contains("details in margarita.log"),
            "notice: {:?}",
            app.notice
        );
        // A cancelled task is expected and stays silent.
        let mut effects = JoinSet::new();
        // The JoinSet owns the task; its AbortHandle is discarded on
        // purpose because dropping a handle does not abort the task.
        // `abort_all` below is what cancels it.
        effects.spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Completion::DraftSaved {
                session: session.clone(),
                result: Ok(()),
            }
        });
        effects.abort_all();
        let cancelled = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("cancel settles")
            .expect("cancel result");
        let before = app.notice.clone();
        app.task_failed(match cancelled {
            Ok(_) => panic!("the task was aborted"),
            Err(e) => e,
        });
        assert_eq!(app.notice, before, "cancellation sets no notice");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_draft_save_error_for_another_session_keeps_the_visible_notice() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.session = Some(session.clone());
        app.notice_error("visible notice".to_owned());
        let other = SessionKey::new(
            session.server(),
            SessionId::try_new("ses_other").expect("session id"),
        );
        app.complete(
            &mut service,
            Completion::DraftSaved {
                session: other,
                result: Err("disk full".to_owned()),
            },
        )
        .await;
        assert_eq!(app.notice.text, "visible notice");
        app.complete(
            &mut service,
            Completion::DraftSaved {
                session: session.clone(),
                result: Err("disk full".to_owned()),
            },
        )
        .await;
        assert!(
            app.notice.text.contains("Draft could not be saved"),
            "{}",
            app.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_failed_agent_switch_keeps_the_typed_command() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.session = Some(session.clone());
        let mut draft = Draft::default();
        draft.editor.set_text("/agent plan".to_owned());
        draft.revision = 7;
        draft.pending = true;
        app.drafts.insert(session.clone(), draft);
        app.complete(
            &mut service,
            Completion::AgentSwitch {
                session: session.clone(),
                revision: 7,
                text: super::Notice::error("no such agent".to_owned()),
                succeeded: false,
            },
        )
        .await;
        let kept = app.drafts.get(&session).expect("draft");
        assert_eq!(kept.editor.text(), "/agent plan");
        assert!(!kept.pending);
        app.complete(
            &mut service,
            Completion::AgentSwitch {
                session: session.clone(),
                revision: 7,
                text: super::Notice::info("Selection applied".to_owned()),
                succeeded: true,
            },
        )
        .await;
        let kept = app.drafts.get(&session).expect("draft");
        assert_eq!(
            kept.editor.text(),
            "",
            "a successful switch clears the command"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_revert_completion_for_another_session_leaves_the_open_picker_alone() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open the source");
        let boundary = identity::MessageId::try_new("msg_boundary").expect("boundary");
        let review = client_core::RewindReview::new(
            session.clone(),
            vec![client_core::Boundary {
                session: session.clone(),
                message: boundary.clone(),
                text: "turn".to_owned(),
                created_ms: 1,
            }],
        )
        .expect("review");
        let mut view = crate::rewind::RewindView::new(review, crate::rewind::RewindMode::Staged);
        view.confirm_staged(boundary.clone());
        view.begin_commit();
        app.overlay_base = Some(super::OverlayBase::Conversation);
        app.route = Route::Rewind(Box::new(view));
        let other = SessionKey::new(server, SessionId::try_new("ses_other").expect("session id"));
        app.complete(
            &mut service,
            Completion::Revert {
                session: other.clone(),
                step: super::RevertStep::Commit(boundary.clone()),
                result: client_core::OperationOutcome::new(
                    client_core::OperationId::new(3),
                    client_core::OperationKind::Revert,
                    Some(other),
                    Ok(runtime::RevertOutcome::new(
                        runtime::CommandOutcome::Rejected {
                            reason: "foreign refund".to_owned(),
                        },
                    )),
                ),
            },
        )
        .await;
        let Route::Rewind(view) = &app.route else {
            panic!("the picker stays open");
        };
        assert!(
            view.committing(),
            "a foreign commit must not re-arm the keys"
        );
        assert_eq!(view.staged(), Some(&boundary));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_settled_question_clears_the_overlay_base() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child.clone())
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if matches!(app.route, Route::Question(_)) {
                    break;
                }
                updates.recv().await.expect("form update");
            }
        })
        .await
        .expect("the form presents");
        app.overlay_base = Some(super::OverlayBase::Conversation);
        app.complete(
            &mut service,
            Completion::Interaction {
                session: child.clone(),
                result: client_core::OperationOutcome::new(
                    client_core::OperationId::new(4),
                    client_core::OperationKind::FormReply,
                    Some(child.clone()),
                    Ok(runtime::InteractionReplyOutcome::Settled),
                ),
            },
        )
        .await;
        assert!(
            app.overlay_base.is_none(),
            "settling must leave no overlay base"
        );
        assert!(matches!(app.route, Route::Conversation));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn exit_flush_grace_scales_with_flushed_writes() {
        assert_eq!(super::exit_flush_grace(0), Duration::from_secs(2));
        assert_eq!(super::exit_flush_grace(20), Duration::from_secs(3));
        assert_eq!(
            super::exit_flush_grace(usize::MAX),
            Duration::from_secs(10),
            "the grace is capped so a quick exit still cannot hang"
        );
    }

    #[test]
    fn child_listing_failures_are_counted_and_reset() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_listing").expect("fixture id"),
        );
        let mut app = App::new(None, None);
        app.record_child_listing(&session, Err("boom".to_owned()));
        app.record_child_listing(&session, Err("boom".to_owned()));
        assert_eq!(app.child_listing_failures, 2);
        app.record_child_listing(&session, Ok(()));
        assert_eq!(app.child_listing_failures, 0, "success resets the count");
    }

    #[tokio::test]
    async fn a_closed_update_channel_is_reported_not_silent() {
        // Drive the real update channel closed: subscribe on the
        // fixture service, then shut it down. Dropping the registry
        // drops its broadcast sender, so `recv` must eventually yield
        // `Closed` (after any buffered snapshots) rather than hanging
        // or staying silently open. The event loop maps exactly that
        // `Closed` outcome to `service_stopped_error`.
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        let mut updates = service.subscribe();
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        service.shutdown().await.expect("shut down fixture client");
        let drained = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match updates.recv().await {
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                }
            }
        })
        .await;
        assert!(
            drained.is_ok(),
            "the service update channel closes after shutdown instead of hanging"
        );
        let error = super::service_stopped_error();
        assert_eq!(error.to_string(), "the client service stopped unexpectedly");
    }

    #[tokio::test]
    async fn opening_a_then_b_quickly_ignores_the_late_completion() {
        let mut config = FakeConfig::long(1);
        let mut second = config.sessions[0].clone();
        second["id"] = serde_json::json!("ses_second");
        second["title"] = serde_json::json!("Second session");
        config.sessions.push(second);
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let other = SessionKey::new(server, SessionId::try_new("ses_second").expect("id"));
        let mut app = App::new(None, Some(service.storage()));
        let mut effects = JoinSet::new();
        // Open A, then B before A's background work finishes.
        app.begin_open(&mut service, &mut effects, session.clone())
            .await
            .expect("begin open A");
        assert_eq!(app.opening, Some(session.clone()), "opening A is in flight");
        assert_eq!(app.drafts.get(&session).expect("A draft").editor.text(), "");
        // Typing is not blocked while opening.
        app.edit(&mut service, |editor| {
            editor.insert("typed during open");
            true
        });
        app.begin_open(&mut service, &mut effects, other.clone())
            .await
            .expect("begin open B");
        while !effects.is_empty() {
            match tokio::time::timeout(Duration::from_secs(5), effects.join_next()).await {
                Ok(Some(Ok(completion))) => app.complete(&mut service, completion).await,
                Ok(Some(Err(error))) => app.task_failed(error),
                Ok(None) => break,
                Err(_) => panic!("open effects settle"),
            }
        }
        assert_eq!(app.session.as_ref(), Some(&other));
        assert_eq!(
            app.opening, None,
            "no open remains in flight after completions"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn up_moves_within_the_draft_before_recalling_history() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.composer_width = 80;
        app.edit(&mut service, |editor| {
            editor.set_text("first\nsecond\nthird".to_owned());
            true
        });
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        let draft = |app: &App| app.drafts.get(&session).expect("draft").editor.clone();
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        app.key(&mut service, &mut effects, server, &location, up)
            .await
            .expect("up once");
        assert_eq!(draft(&app).text(), "first\nsecond\nthird");
        assert_eq!(draft(&app).cursor(), 11, "column 5 kept on the second line");
        app.key(&mut service, &mut effects, server, &location, up)
            .await
            .expect("up twice");
        assert_eq!(draft(&app).cursor(), "first".len());
        // Third Up is at the first row: falls through to history (the
        // fixture has no user prompts loaded, so the text stays).
        app.key(&mut service, &mut effects, server, &location, up)
            .await
            .expect("up at first row");
        assert_eq!(draft(&app).text(), "first\nsecond\nthird");
        // Up on an empty composer still recalls (no crash, text stays empty
        // when nothing is queued or in history).
        app.edit(&mut service, |editor| {
            editor.set_text(String::new());
            true
        });
        app.key(&mut service, &mut effects, server, &location, up)
            .await
            .expect("up on empty");
        assert_eq!(draft(&app).text(), "");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn readline_keys_edit_and_move_by_word() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        let press = |code: KeyCode, modifiers: KeyModifiers| KeyEvent::new(code, modifiers);
        let text = |app: &App| {
            app.drafts
                .get(&session)
                .expect("draft")
                .editor
                .text()
                .to_owned()
        };
        app.edit(&mut service, |editor| {
            editor.set_text("hello brave world".to_owned());
            true
        });
        // Ctrl+A / Ctrl+E move within the line.
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('a'), KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+a");
        assert_eq!(app.drafts.get(&session).expect("draft").editor.cursor(), 0);
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('e'), KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+e");
        assert_eq!(app.drafts.get(&session).expect("draft").editor.cursor(), 17);
        // Ctrl+W deletes the last word.
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('w'), KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+w");
        assert_eq!(text(&app), "hello brave ");
        // Alt+B moves by word; Alt+D deletes forward.
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('b'), KeyModifiers::ALT),
        )
        .await
        .expect("alt+b");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('d'), KeyModifiers::ALT),
        )
        .await
        .expect("alt+d");
        assert_eq!(text(&app), "hello  ", "Alt+D deletes the word at the caret");
        // Ctrl+K kills to line end, Ctrl+U kills to line start.
        app.edit(&mut service, |editor| {
            editor.set_text("abc def".to_owned());
            true
        });
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('k'), KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+k");
        assert_eq!(text(&app), "abc def", "caret at end: nothing to kill");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('a'), KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+a again");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Char('u'), KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+u");
        assert_eq!(text(&app), "abc def", "caret at start: nothing to kill");
        // Ctrl+Left must not fall through to the overview on an empty draft.
        app.edit(&mut service, |editor| {
            editor.set_text(String::new());
            true
        });
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            press(KeyCode::Left, KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+left");
        assert!(matches!(app.route, Route::Conversation));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn space_is_never_swallowed_by_a_focused_group() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.transcript
            .move_focus(crate::transcript::FocusStep::Previous, 80, 24);
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        )
        .await
        .expect("type space");
        assert_eq!(
            app.drafts.get(&session).expect("draft").editor.text(),
            " ",
            "the space lands in the draft instead of toggling the group"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn double_esc_clears_the_draft_within_the_window() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let text = |app: &App| {
            app.drafts
                .get(&session)
                .expect("draft")
                .editor
                .text()
                .to_owned()
        };
        // One Esc arms only.
        app.edit(&mut service, |editor| {
            editor.set_text("long draft".to_owned());
            true
        });
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("first esc");
        assert_eq!(text(&app), "long draft");
        assert_eq!(app.notice.text, "Esc again to clear the draft");
        // A second Esc within 800 ms clears.
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("second esc");
        assert_eq!(text(&app), "");
        // Two Esc presses 1 s apart do not clear.
        app.edit(&mut service, |editor| {
            editor.set_text("keep me".to_owned());
            true
        });
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("arm again");
        app.esc_armed = Some(Instant::now() - Duration::from_secs(1));
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("stale second esc");
        assert_eq!(text(&app), "keep me");
        // Any other key disarms.
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        )
        .await
        .expect("type x");
        assert!(app.esc_armed.is_none(), "typing disarms the esc");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn question_help_requests_alias_and_ctrl_b_bindings() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        // `?` on an empty draft opens help.
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
        )
        .await
        .expect("question mark help");
        assert!(matches!(app.route, Route::Help));
        app.route = Route::Conversation;
        // `?` on a non-empty draft types a question mark.
        app.edit(&mut service, |editor| {
            editor.set_text("draft".to_owned());
            true
        });
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
        )
        .await
        .expect("question mark typed");
        assert!(matches!(app.route, Route::Conversation));
        assert_eq!(
            app.drafts.get(&session).expect("draft").editor.text(),
            "draft?"
        );
        // `/requests` with nothing pending explains instead of opening.
        app.edit(&mut service, |editor| {
            editor.set_text("/requests".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("requests alias");
        assert!(matches!(app.route, Route::Conversation));
        assert!(
            app.notice.text.contains("No request is waiting"),
            "{}",
            app.notice.text
        );
        assert!(effects.is_empty(), "nothing dispatched");
        assert!(fake.state().lock().await.admitted_prompts.is_empty());

        // Ctrl+B backgrounds tools like Shift+F12 (spawns one effect).
        app.edit(&mut service, |editor| {
            editor.set_text(String::new());
            true
        });
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+b");
        assert_eq!(effects.len(), 1, "Ctrl+B spawns the background effect");
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("background settles")
        {
            app.complete(&mut service, done.expect("background effect"))
                .await;
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn permission_choices_follow_the_requests_decisions() {
        let mut request = harness_api::PermissionRequest {
            id: identity::PermissionId::try_new("perm_x").expect("permission id"),
            session_id: SessionId::try_new("ses_a").expect("session id"),
            action: "Run".to_owned(),
            resources: Vec::new(),
            save: vec!["cargo test".to_owned()],
            message: None,
            decisions: vec![
                PermissionReply::Once,
                PermissionReply::Always,
                PermissionReply::Reject,
            ],
            remember_scope: None,
        };
        let choices = super::permission_choices(&request);
        assert_eq!(choices.len(), 3);
        assert_eq!(choices[0].label, "Yes");
        assert_eq!(choices[1].key, 'a');
        assert!(
            choices[1]
                .label
                .contains("Yes, and don't ask again for: cargo test"),
            "{}",
            choices[1].label
        );
        assert_eq!(choices[2].label, "No");

        request.decisions = vec![PermissionReply::Once, PermissionReply::Reject];
        request.save = Vec::new();
        let choices = super::permission_choices(&request);
        assert_eq!(choices.len(), 2, "the shape in requests.rs tests");
        assert!(choices.iter().all(|choice| choice.key != 'a'));
    }

    #[tokio::test]
    async fn a_long_permission_can_be_answered_at_tiny_sizes() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location =
            LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let child = SessionKey::new(
            server,
            SessionId::try_new("ses_child_running").expect("child session"),
        );
        let mut app = App::new(None, None);
        app.open(&mut service, child)
            .await
            .expect("open the child conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.permission().is_some() {
                    break;
                }
                updates.recv().await.expect("permission update");
            }
        })
        .await
        .expect("the child permission publishes");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
        )
        .await
        .expect("focus the permission");
        // Force the screen's request body long, then answer at 40x12: the
        // old fits-gate refused every key; choices stay answerable.
        // The screen is keyed to the snapshot request; keep the screen's
        // view in sync with the (long) snapshot request it mirrors.
        let long_action: String = (0..200)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let snapshot = app
            .snapshot
            .as_mut()
            .expect("a permission snapshot exists to mutate");
        let snapshot = std::sync::Arc::make_mut(snapshot);
        let mut mutated = 0usize;
        for permission in Arc::make_mut(&mut snapshot.permissions).iter_mut() {
            permission.request.action = long_action.clone();
            mutated += 1;
        }
        assert!(mutated > 0, "at least one permission request was mutated");
        let Route::Permission(screen) = &mut app.route else {
            panic!("the permission screen is open");
        };
        screen.view.request.action = long_action;
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        )
        .await
        .expect("scroll the body");
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12))
            .expect("tiny backend");
        terminal.draw(|frame| app.render(frame)).expect("draw tiny");
        let painted: String = (0..12)
            .map(|row| row_text(terminal.backend().buffer(), row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(painted.contains("1. Yes"), "choices visible: {painted}");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        )
        .await
        .expect("refuse at tiny size");
        assert!(matches!(app.route, Route::Conversation));
        let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("reply settles")
            .expect("reply effect");
        app.complete(&mut service, done.expect("reply task")).await;
        assert_eq!(
            fake.state().lock().await.permission_replies,
            vec![("perm_1".to_owned(), "reject".to_owned())]
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn accepting_a_mention_mid_draft_keeps_the_caret_after_the_token() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        // Seed mention files for query "sr" as the server would return.
        app.mention_files = (
            "sr".to_owned(),
            "sr".to_owned(),
            vec![harness_api::FsEntry {
                path: "src/".to_owned(),
                kind: "directory".to_owned(),
            }],
        );
        app.edit(&mut service, |editor| {
            editor.set_text("fix @sr now".to_owned());
            editor.set_cursor("fix @sr".len());
            true
        });
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        )
        .await
        .expect("accept mention");
        let draft = app.drafts.get(&session).expect("draft");
        assert_eq!(
            draft.editor.text(),
            "fix @src/ now",
            "the token replaces the typed prefix in place"
        );
        assert_eq!(
            draft.editor.cursor(),
            "fix @src/".len(),
            "caret sits right after the inserted token"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_failed_mention_lookup_shows_a_failure_row() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.mention_files.1 = "zz".to_owned();
        app.complete(
            &mut service,
            Completion::MentionFiles {
                session: session.clone(),
                query: "zz".to_owned(),
                result: Err("boom".to_owned()),
            },
        )
        .await;
        app.edit(&mut service, |editor| {
            editor.set_text("see @zz".to_owned());
            true
        });
        let items = app.completion_items();
        assert!(
            items
                .iter()
                .any(|item| item.label.contains("File search failed: boom")),
            "failure row: {items:?}"
        );
        assert!(items
            .iter()
            .all(|item| !item.selectable || item.label.starts_with('@')));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_mention_completion_from_another_session_is_ignored() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.mention_files.1 = "zz".to_owned();
        let foreign = SessionKey::new(server, SessionId::try_new("ses_other").expect("fixture id"));
        app.complete(
            &mut service,
            Completion::MentionFiles {
                session: foreign,
                query: "zz".to_owned(),
                result: Err("boom".to_owned()),
            },
        )
        .await;
        assert!(
            app.mention_error.is_none(),
            "another session's lookup must not surface here"
        );
        assert!(
            app.mention_files.2.is_empty(),
            "another session's entries must not be accepted here"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_stale_open_completion_keeps_the_newer_opening_indicator() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let other = SessionKey::new(
            server,
            SessionId::try_new("ses_second").expect("fixture id"),
        );
        let mut app = App::new(None, None);
        app.session = Some(other.clone());
        app.opening = Some(other.clone());
        app.complete_opened(
            &mut service,
            Completion::Opened {
                session: session.clone(),
                detail: None,
                detail_error: None,
                stored: Ok(super::StoredComposer {
                    draft: None,
                    submissions: Vec::new(),
                }),
                captured: super::ComposerCapture::new(session.clone(), 0, &String::new()),
                awaiting: Vec::new(),
            },
        )
        .await;
        assert_eq!(
            app.opening,
            Some(other.clone()),
            "a stale open must not hide the newer open still in flight"
        );
        app.complete_opened(
            &mut service,
            Completion::Opened {
                session: other.clone(),
                detail: None,
                detail_error: None,
                stored: Ok(super::StoredComposer {
                    draft: None,
                    submissions: Vec::new(),
                }),
                captured: super::ComposerCapture::new(other.clone(), 0, &String::new()),
                awaiting: Vec::new(),
            },
        )
        .await;
        assert_eq!(app.opening, None, "the matching open clears the flag");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_failed_detail_subscription_surfaces_a_notice() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.opening = Some(session.clone());
        app.complete_opened(
            &mut service,
            Completion::Opened {
                session: session.clone(),
                detail: None,
                detail_error: Some("supervisor stopped".to_owned()),
                stored: Ok(super::StoredComposer {
                    draft: None,
                    submissions: Vec::new(),
                }),
                captured: super::ComposerCapture::new(session.clone(), 0, &String::new()),
                awaiting: Vec::new(),
            },
        )
        .await;
        assert!(
            app.notice.text.contains("Session details unavailable"),
            "notice: {:?}",
            app.notice
        );
        assert!(
            app.notice.text.contains("supervisor stopped"),
            "notice: {:?}",
            app.notice
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_dead_guarded_task_releases_its_flag() {
        let mut app = App::new(None, None);
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_guard").expect("fixture id"),
        );
        // Each guard flag, released by a panicking task registered in
        // the settling ledger the way the dispatch sites register it.
        let cases: [(&str, super::SettlingKind, Option<SessionKey>); 4] = [
            ("creating", super::SettlingKind::Creating, None),
            ("queue", super::SettlingKind::Queue, None),
            (
                "interaction",
                super::SettlingKind::Interaction,
                Some(session.clone()),
            ),
            ("older", super::SettlingKind::LoadingOlder, None),
        ];
        for (name, kind, case_session) in cases {
            app.creating = true;
            app.queue_pending = true;
            app.loading_older = true;
            if let Some(case_session) = &case_session {
                app.interaction_pending.insert(case_session.clone());
            }
            let mut effects: JoinSet<Completion> = JoinSet::new();
            let task = effects.spawn(async move {
                panic!("guarded dispatch died");
                #[allow(unreachable_code)]
                Completion::OlderLoaded {
                    session: SessionKey::new(
                        ServerId::new(),
                        SessionId::try_new("ses_guard").expect("fixture id"),
                    ),
                    text: super::Notice::info(String::new()),
                }
            });
            app.settling.insert(
                task.id(),
                super::Settling {
                    session: case_session,
                    kind,
                },
            );
            let Some(Err(error)) = effects.join_next_with_id().await else {
                panic!("the panicking task fails its join");
            };
            app.task_failed(error);
            match name {
                "creating" => {
                    assert!(!app.creating, "creating released");
                    assert!(
                        app.queue_pending && app.loading_older,
                        "creating failure releases no other flag"
                    );
                }
                "queue" => {
                    assert!(!app.queue_pending, "queue_pending released");
                    assert!(
                        app.creating && app.loading_older,
                        "queue failure releases no other flag"
                    );
                }
                "interaction" => {
                    assert!(
                        !app.interaction_pending.contains(&session),
                        "interaction_pending released"
                    );
                    assert!(
                        app.creating && app.queue_pending && app.loading_older,
                        "interaction failure releases no other flag"
                    );
                }
                _ => {
                    assert!(!app.loading_older, "loading_older released");
                    assert!(
                        app.creating && app.queue_pending,
                        "older-history failure releases no other flag"
                    );
                }
            }
            assert!(app.settling.is_empty(), "the failed task is forgotten");
        }
    }

    #[tokio::test]
    async fn a_saved_background_draft_is_evicted_after_a_switch() {
        let mut config = FakeConfig::long(1);
        let mut second = config.sessions[0].clone();
        second["id"] = serde_json::json!("ses_second");
        second["title"] = serde_json::json!("Second session");
        config.sessions.push(second);
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let other = SessionKey::new(
            server,
            SessionId::try_new("ses_second").expect("fixture id"),
        );
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.edit(&mut service, |editor| {
            editor.set_text("background draft".to_owned());
            true
        });
        app.greetings.insert(session.clone(), "hello".to_owned());
        let mut effects = JoinSet::new();
        app.begin_open(&mut service, &mut effects, other.clone())
            .await
            .expect("begin open second");
        while !effects.is_empty() {
            match tokio::time::timeout(Duration::from_secs(5), effects.join_next()).await {
                Ok(Some(Ok(completion))) => app.complete(&mut service, completion).await,
                Ok(Some(Err(error))) => app.task_failed(error),
                Ok(None) => break,
                Err(_) => panic!("open effects settle"),
            }
        }
        assert_eq!(app.session.as_ref(), Some(&other));
        assert!(
            !app.drafts.contains_key(&session),
            "the saved background draft is evicted once storage owns it"
        );
        assert!(
            !app.greetings.contains_key(&session),
            "the background greeting is evicted with its draft"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn footer_counts_click_opens_jobs() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        open_loaded_idle(&fake, &mut app, &mut service, server).await;
        app.jobs.update(
            &session,
            &runtime::JobsState::Confirmed(vec![runtime::JobInfo {
                id: "job_footer".to_owned(),
                session_id: None,
                kind: "shell".to_owned(),
                status: "running".to_owned(),
                title: None,
                description: None,
                shell_id: Some("shell_footer".to_owned()),
                command: Some("cargo test".to_owned()),
                child_session_id: None,
            }]),
            &[],
        );
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24))
            .expect("test backend");
        terminal.draw(|frame| app.render(frame)).expect("draw");
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..24).map(|y| row_text(buffer, y)).collect();
        assert!(
            rows.iter().any(|row| row.contains("1 shell")),
            "running shell count painted: {rows:?}"
        );
        assert!(
            app.footer_hits
                .iter()
                .any(|(_, action)| *action == crate::footer::FooterAction::Jobs),
            "a footer hit rect routes to jobs: {:?}",
            app.footer_hits
        );
        let mut effects = JoinSet::new();
        app.footer_click(
            &mut service,
            &mut effects,
            crate::footer::FooterAction::Jobs,
        )
        .expect("footer jobs click");
        assert!(
            matches!(app.route, Route::Jobs),
            "clicking the counts segment opens jobs"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_failed_pending_model_load_clears_the_guard_and_can_retry() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut app = App::new(None, Some(service.storage()));
        app.session = Some(session.clone());
        app.pending_model_loads.insert(session.clone());
        app.complete(
            &mut service,
            Completion::PendingModelLoaded {
                session: session.clone(),
                result: Err("storage unavailable".to_owned()),
            },
        )
        .await;
        assert!(
            !app.pending_model_loads.contains(&session),
            "a finished load leaves the set even on failure"
        );
        assert!(
            app.notice.text.contains("could not be loaded"),
            "the failure surfaces instead of vanishing: {}",
            app.notice.text
        );
        let mut effects = JoinSet::new();
        app.schedule_pending_model_load(&mut effects, &session);
        assert_eq!(effects.len(), 1, "the next open may retry the load");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_second_pending_model_flush_waits_for_the_write_in_flight() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        let mut app = App::new(None, Some(service.storage()));
        let first = harness_api::ModelRef {
            provider_id: "p".to_owned(),
            id: "model-a".to_owned(),
            variant: None,
        };
        let second = harness_api::ModelRef {
            provider_id: "p".to_owned(),
            id: "model-b".to_owned(),
            variant: None,
        };
        app.pending_models.insert(session.clone(), first);
        app.pending_model_saves.insert(session.clone());
        let mut effects = JoinSet::new();
        app.flush_pending_models(&mut effects);
        assert_eq!(effects.len(), 1, "first flush spawns one write");
        // A newer choice lands while that write is in flight.
        app.pending_models.insert(session.clone(), second);
        app.pending_model_saves.insert(session.clone());
        app.flush_pending_models(&mut effects);
        assert_eq!(effects.len(), 1, "no second write races the one in flight");
        assert!(
            app.pending_model_saves.contains(&session),
            "the newer choice stays dirty until the first write lands"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_sessionless_compaction_completion_releases_the_tracked_guard() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.compaction_requests.insert(session.clone());
        app.drafts.insert(session.clone(), Draft::default());
        app.drafts.get_mut(&session).expect("draft").pending = true;
        let outcome = client_core::OperationOutcome::new(
            client_core::OperationId::new(91),
            client_core::OperationKind::Revert,
            None,
            Ok(runtime::CommandOutcome::Succeeded),
        );
        app.finish_compaction(&mut service, outcome, 0, &session)
            .await;
        assert!(
            !app.compaction_requests.contains(&session),
            "the tracked guard is released even without a session on the outcome"
        );
        assert!(
            !app.drafts[&session].pending,
            "the draft pending flag is cleared too"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn the_daemon_pending_model_shows_when_no_local_choice_exists() {
        let server = ServerId::new();
        let session = SessionKey::new(
            server,
            SessionId::try_new("ses_pending").expect("fixture id"),
        );
        let daemon_pending = harness_api::ModelRef {
            provider_id: "daemon".to_owned(),
            id: "daemon-model".to_owned(),
            variant: None,
        };
        let mut summary = pending_summary(&session, runtime::SessionActivity::Idle, None);
        summary.pending_model = Some(daemon_pending.clone());
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![summary],
        ));
        assert_eq!(
            app.effective_pending_model(&session),
            Some(daemon_pending.clone()),
            "the daemon-reported pending model is read"
        );
        let local = harness_api::ModelRef {
            provider_id: "local".to_owned(),
            id: "local-model".to_owned(),
            variant: None,
        };
        app.pending_models.insert(session.clone(), local.clone());
        assert_eq!(
            app.effective_pending_model(&session),
            Some(local),
            "a local deferred choice outranks the daemon record"
        );
    }

    #[test]
    fn the_daemon_pending_agent_is_read() {
        let server = ServerId::new();
        let session = SessionKey::new(
            server,
            SessionId::try_new("ses_pending_agent").expect("fixture id"),
        );
        let mut summary = pending_summary(&session, runtime::SessionActivity::Idle, None);
        summary.agent = Some("build".to_owned());
        summary.pending_agent = Some("plan".to_owned());
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![summary],
        ));
        assert_eq!(
            app.effective_pending_agent(&session),
            Some("plan".to_owned()),
            "the daemon-reported pending agent is read"
        );
    }

    #[tokio::test]
    async fn a_failed_launch_server_selection_is_surfaced() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, _session) = connect_fake(&fake);
        let mut app = App::new(None, None);
        super::select_launch_server(&mut app, &mut service, ServerId::new());
        assert!(
            app.notice
                .text
                .contains("Could not select the launch server"),
            "notice: {:?}",
            app.notice
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn a_failed_child_watch_disable_keeps_the_old_root() {
        let root = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_root").expect("fixture id"),
        );
        let mut watched = Some(root.clone());
        assert!(
            !super::settle_child_watch_disable(
                &mut watched,
                &root,
                Err("supervisor stopped".to_owned()),
            ),
            "a failed disable stops the caller from proceeding"
        );
        assert_eq!(
            watched,
            Some(root.clone()),
            "the old root stays recorded for the next refresh"
        );
        assert!(
            super::settle_child_watch_disable(&mut watched, &root, Ok(())),
            "a successful disable lets the caller proceed"
        );
        assert_eq!(watched, None, "a successful disable clears the root");
    }

    #[tokio::test]
    async fn help_scrolls_and_lists_generated_rows() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE),
        )
        .await
        .expect("open help");
        assert!(matches!(app.route, Route::Help));
        assert_eq!(app.overlay_base, Some(super::OverlayBase::Conversation));
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24))
            .expect("test backend");
        terminal.draw(|frame| app.render(frame)).expect("draw help");
        let buffer = terminal.backend().buffer();
        // C1-05 overlay geometry at 80x24: pane clamped to 22 rows
        // (height-2), rule at row 2, title row 3, hints on last row 23.
        assert_eq!(row_text(buffer, 2).trim_end(), "▔".repeat(80));
        assert_eq!(
            buffer.cell((0, 2)).expect("rule cell").fg,
            margarita_ui::theme::PERMISSION
        );
        assert!(
            row_text(buffer, 3).contains("Help"),
            "{}",
            row_text(buffer, 3)
        );
        assert!(
            row_text(buffer, 5).contains("/compact"),
            "{}",
            row_text(buffer, 5)
        );
        assert_eq!(
            row_text(buffer, 23).trim_end(),
            "  ↑/↓ to scroll · esc to close"
        );
        assert!(
            app.overlay_area.y == 2 && app.overlay_area.height == 22,
            "{:?}",
            app.overlay_area
        );
        assert!(
            app.transcript_area.height <= 3,
            "transcript keeps only its clamped rows above the pane: {:?}",
            app.transcript_area
        );
        let first: String = (0..24)
            .map(|row| row_text(buffer, row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(first.contains("/compact"), "generated rows: {first}");
        assert!(first.contains("esc to close"), "{first}");
        for _ in 0..80 {
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            )
            .await
            .expect("scroll help");
        }
        assert!(app.help_scroll > 0);
        assert_eq!(
            app.help_scroll,
            app.help_scroll_max(),
            "down keys clamp at the last useful offset"
        );
        let below_max = app.help_scroll_max().saturating_sub(10);
        app.help_scroll = below_max;
        let wheel = crossterm::event::MouseEvent {
            // ScrollUp moves toward older content, i.e. down the help
            // list, by the wheel step, and clamps at the same maximum
            // as the Down key.
            kind: MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(&mut service, &mut effects, wheel).await;
        assert_eq!(
            app.help_scroll,
            (below_max + 3).min(app.help_scroll_max()),
            "wheel scrolling advances by the wheel step from below the maximum"
        );
        app.help_scroll = app.help_scroll_max();
        app.mouse(&mut service, &mut effects, wheel).await;
        assert_eq!(
            app.help_scroll,
            app.help_scroll_max(),
            "wheel scrolling clamps at the same offset"
        );
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw scrolled help");
        let scrolled: String = (0..24)
            .map(|row| row_text(terminal.backend().buffer(), row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            scrolled.contains("Ctrl+W") || scrolled.contains("Esc Esc"),
            "{scrolled}"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn help_overlay_at_40x12_paints_rule_title_hints_and_nothing_below() {
        let mut app = App::new(
            Some(SessionKey::new(
                ServerId::new(),
                SessionId::try_new("ses_help").expect("session"),
            )),
            None,
        );
        app.route = Route::Conversation;
        app.open_help();
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12))
            .expect("test backend");
        terminal.draw(|frame| app.render(frame)).expect("draw help");
        let buffer = terminal.backend().buffer();
        // Pane clamped to height-2 = 10 rows: rule row 2, title 3, hints 11.
        assert_eq!(row_text(buffer, 2).trim_end(), "▔".repeat(40));
        assert!(
            row_text(buffer, 3).contains("Help"),
            "{}",
            row_text(buffer, 3)
        );
        assert!(
            row_text(buffer, 11).contains("esc to close"),
            "{}",
            row_text(buffer, 11)
        );
        // Transcript's last painted line sits directly above the rule:
        // row 1 is transcript content (welcome), never overlay chrome.
        assert!(!row_text(buffer, 1).contains("Help"));
        // Nothing paints below the hint row: the product pane ends at
        // the last screen row.
        assert_eq!(
            app.overlay_area.y + app.overlay_area.height,
            buffer.area.height,
            "the help pane ends at the last row, below which nothing paints"
        );
    }

    #[tokio::test]
    async fn notice_tone_decides_the_colour_not_the_words() {
        let fake = FakeServer::start(FakeConfig::long(6))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24))
            .expect("test backend");
        fn notice_fg(
            terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
            app: &mut App,
        ) -> ratatui::style::Color {
            terminal.draw(|frame| app.render(frame)).expect("draw");
            let buffer = terminal.backend().buffer();
            // The notice row is the one carrying either palette colour for
            // the notice text; the footer hint is dim too, so scan every
            // cell for the first ERROR/DIM run that spells the notice.
            for row in 0..buffer.area.height {
                let line: String = (0..buffer.area.width)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect();
                let color = buffer[(1, row)].fg;
                if line.contains(&app.notice.text)
                    && (color == margarita_ui::theme::ERROR || color == margarita_ui::theme::DIM)
                {
                    return color;
                }
            }
            panic!("notice not painted: {:?}", app.notice.text);
        }
        // Info text that merely contains error-ish words stays dim.
        app.notice_info("No errors found");
        assert_eq!(
            notice_fg(&mut terminal, &mut app),
            margarita_ui::theme::DIM,
            "info notice containing 'errors' must not be red"
        );
        assert_eq!(app.notice.tone, super::Tone::Info);
        // A failed operation's notice is red whatever its wording.
        app.notice_error("An operation failed unexpectedly");
        assert_eq!(
            notice_fg(&mut terminal, &mut app),
            margarita_ui::theme::ERROR,
            "error notice must be red"
        );
        assert_eq!(app.notice.tone, super::Tone::Error);
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn interrupt_notice_waits_for_the_confirmed_outcome() {
        // Esc must not claim success at daemon ack time. The
        // notice appears only when a snapshot confirms the
        // turn ended interrupted; any other outcome is an
        // error, and a still-working session says nothing.
        let server = ServerId::new();
        let key = SessionKey::new(server, SessionId::try_new("ses_cut").expect("fixture id"));
        let mut app = App::new(None, None);
        app.session = Some(key.clone());
        app.track_pending_interrupt(key.clone());
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(
                &key,
                runtime::SessionActivity::Busy,
                Some(runtime::ExecutionResult::Interrupted),
            )],
        ));
        app.note_pending_interrupts();
        assert!(
            app.notice.is_empty(),
            "no success claim while the turn still runs: {:?}",
            app.notice
        );
        assert!(
            app.pending_interrupts.contains_key(&key),
            "still pending while working"
        );
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(
                &key,
                runtime::SessionActivity::Idle,
                Some(runtime::ExecutionResult::Interrupted),
            )],
        ));
        app.note_pending_interrupts();
        assert_eq!(app.notice.text, "Interrupted");
        assert_eq!(app.notice.tone, super::Tone::Info);
        assert!(
            app.pending_interrupts.is_empty(),
            "confirmed outcome clears the pending entry"
        );
        app.notice.clear();
        app.track_pending_interrupt(key.clone());
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(
                &key,
                runtime::SessionActivity::Idle,
                Some(runtime::ExecutionResult::Succeeded),
            )],
        ));
        app.note_pending_interrupts();
        assert_eq!(app.notice.text, "Interrupt not confirmed");
        assert_eq!(app.notice.tone, super::Tone::Error);
        assert!(app.pending_interrupts.is_empty());
    }

    fn pending_summary(
        key: &SessionKey,
        activity: runtime::SessionActivity,
        last: Option<runtime::ExecutionResult>,
    ) -> runtime::SessionSummary {
        runtime::SessionSummary {
            revert: None,
            key: key.clone(),
            title: "fixture".to_owned(),
            project_id: identity::ProjectId::try_new("project").expect("project"),
            location: "/work".to_owned(),
            parent: None,
            updated_ms: 1,
            agent: None,
            pending_agent: None,
            pending_model: None,
            model: None,
            cost: None,
            tokens: harness_api::Usage::default(),
            outcome: None,
            viewed: false,
            idle_ms: None,
            activity,
            last_execution: last,
            status_observed_ms: 0,
            busy: false,
            busy_ms: None,
            archived: false,
            binding: identity::BindingRevision::INITIAL,
        }
    }

    fn pending_snapshot(
        server: ServerId,
        epoch: identity::ConnectionEpoch,
        sessions: Vec<runtime::SessionSummary>,
    ) -> Arc<runtime::ServerSnapshot> {
        Arc::new(runtime::ServerSnapshot {
            server,
            epoch,
            status: runtime::ConnectionStatus::Ready,
            version: None,
            server_now_ms: 0,
            sessions: Arc::from(sessions),
            resources: Arc::from(Vec::new()),
            models: Arc::from(Vec::new()),
            agents: Arc::from(Vec::new()),
            commands: Arc::from(Vec::new()),
            mcp_servers: Arc::from(Vec::new()),
            location_catalogs: Arc::from(Vec::new()),
            capabilities: runtime::Capabilities::default(),
            prompt_policy: harness_api::PromptPolicy::default(),
            inbox: Arc::from(Vec::new()),
            compaction: None,
            goal: Default::default(),
            revert_phase: None,
            jobs: Default::default(),
            queue: None,
            turn_work: None,
            live: None,
            live_revision: 0,
            active: None,
            permissions: Arc::from(Vec::new()),
            forms: Arc::from(Vec::new()),
            location_forms: Arc::from(Vec::new()),
            shell_outputs: Arc::from(Vec::new()),
            last_error: None,
            transcript_revision: 0,
            sessions_revision: 0,
            resources_revision: 0,
            interactions_revision: 0,
            inbox_revision: 0,
            catalog_revision: 0,
            child_activity: Default::default(),
            diagnostics: Arc::from(Vec::new()),
            shell_output_revision: 0,
            connection_revision: 0,
            publication_revision: 0,
        })
    }

    #[test]
    fn pending_interrupt_expires_when_its_session_is_absent() {
        let server = ServerId::new();
        let key = SessionKey::new(server, SessionId::try_new("ses_gone").expect("fixture id"));
        let mut app = App::new(None, None);
        app.session = Some(key.clone());
        app.track_pending_interrupt(key.clone());
        // A ready snapshot that no longer lists the session: the press
        // must expire silently instead of waiting to announce whatever
        // a later turn does.
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![],
        ));
        app.note_pending_interrupts();
        assert!(
            app.pending_interrupts.is_empty(),
            "absent session expires the pending press"
        );
        assert!(app.notice.is_empty(), "absent expiry claims nothing");
    }

    #[test]
    fn pending_interrupt_expires_on_its_deadline() {
        let server = ServerId::new();
        let key = SessionKey::new(server, SessionId::try_new("ses_slow").expect("fixture id"));
        let mut app = App::new(None, None);
        app.session = Some(key.clone());
        app.track_pending_interrupt(key.clone());
        app.pending_interrupts
            .get_mut(&key)
            .expect("tracked press")
            .deadline = Instant::now() - Duration::from_secs(1);
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
        ));
        app.note_pending_interrupts();
        assert!(
            app.pending_interrupts.is_empty(),
            "an overdue press expires even while the turn still runs"
        );
        assert_eq!(app.notice.text, "Interrupt not confirmed");
        assert_eq!(app.notice.tone, super::Tone::Error);
    }

    #[test]
    fn pending_interrupt_expires_on_epoch_change() {
        let server = ServerId::new();
        let key = SessionKey::new(server, SessionId::try_new("ses_epoch").expect("fixture id"));
        let mut app = App::new(None, None);
        app.session = Some(key.clone());
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
        ));
        app.track_pending_interrupt(key.clone());
        // Reconnect on a new epoch, then a snapshot that would have
        // confirmed against the old connection: the press must expire
        // silently, never announce "Interrupted" from stale facts.
        let next_epoch = identity::ConnectionEpoch::INITIAL
            .checked_next()
            .expect("next epoch");
        app.snapshot = Some(pending_snapshot(
            server,
            next_epoch,
            vec![pending_summary(
                &key,
                runtime::SessionActivity::Idle,
                Some(runtime::ExecutionResult::Interrupted),
            )],
        ));
        app.note_pending_interrupts();
        assert!(app.pending_interrupts.is_empty());
        assert!(
            app.notice.is_empty(),
            "a press from the old epoch confirms nothing: {:?}",
            app.notice
        );
    }

    #[test]
    fn pending_interrupt_confirmed_after_deadline_still_announces_interrupted() {
        let server = ServerId::new();
        let key = SessionKey::new(server, SessionId::try_new("ses_late").expect("fixture id"));
        let mut app = App::new(None, None);
        app.session = Some(key.clone());
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
        ));
        app.track_pending_interrupt(key.clone());
        app.pending_interrupts
            .get_mut(&key)
            .expect("tracked press")
            .deadline = Instant::now() - Duration::from_secs(1);
        // The deadline passed during a disconnect gap, but the ready
        // snapshot on the same epoch shows the turn did end
        // Interrupted: that confirmation wins over the deadline.
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(
                &key,
                runtime::SessionActivity::Idle,
                Some(runtime::ExecutionResult::Interrupted),
            )],
        ));
        app.note_pending_interrupts();
        assert_eq!(app.notice.text, "Interrupted");
        assert_eq!(app.notice.tone, super::Tone::Info);
        assert!(app.pending_interrupts.is_empty());
    }

    #[test]
    fn pending_interrupt_deadline_after_epoch_change_expires_silently() {
        let server = ServerId::new();
        let key = SessionKey::new(
            server,
            SessionId::try_new("ses_reconnect").expect("fixture id"),
        );
        let mut app = App::new(None, None);
        app.session = Some(key.clone());
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
        ));
        app.track_pending_interrupt(key.clone());
        app.pending_interrupts
            .get_mut(&key)
            .expect("tracked press")
            .deadline = Instant::now() - Duration::from_secs(1);
        // Reconnected on a new epoch with a passed deadline: the
        // stale press expires silently instead of announcing a
        // false "Interrupt not confirmed" for the new connection.
        let next_epoch = identity::ConnectionEpoch::INITIAL
            .checked_next()
            .expect("next epoch");
        app.snapshot = Some(pending_snapshot(
            server,
            next_epoch,
            vec![pending_summary(
                &key,
                runtime::SessionActivity::Idle,
                Some(runtime::ExecutionResult::Interrupted),
            )],
        ));
        app.note_pending_interrupts();
        assert!(app.pending_interrupts.is_empty());
        assert!(
            app.notice.is_empty(),
            "a stale-epoch press past its deadline claims nothing: {:?}",
            app.notice
        );
    }

    #[test]
    fn painted_change_detects_prompt_policy_only_change() {
        let server = ServerId::new();
        let key = SessionKey::new(
            server,
            SessionId::try_new("ses_policy").expect("fixture id"),
        );
        let base = pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(&key, runtime::SessionActivity::Idle, None)],
        );
        assert!(
            !super::snapshot_painted_changed(&Some(base.clone()), &Some(base.clone())),
            "identical snapshots paint no change"
        );
        let mut changed: runtime::ServerSnapshot = (*base).clone();
        changed.prompt_policy = harness_api::PromptPolicy {
            mention_dialect: harness_api::MentionDialect::OpenCodeUri,
            ..harness_api::PromptPolicy::default()
        };
        assert!(
            super::snapshot_painted_changed(&Some(base), &Some(Arc::new(changed))),
            "a prompt-policy-only change must repaint (Help reads it)"
        );
    }

    #[test]
    fn create_baseline_without_a_snapshot_is_an_error_not_empty() {
        let location = LocationKey::try_new("/work").expect("fixture directory");
        assert!(
            super::create_baseline_from(None, &location).is_err(),
            "no snapshot must not guess an empty baseline"
        );
        let server = ServerId::new();
        let here = SessionKey::new(server, SessionId::try_new("ses_here").expect("fixture id"));
        let mut other_summary = pending_summary(
            &SessionKey::new(server, SessionId::try_new("ses_there").expect("fixture id")),
            runtime::SessionActivity::Idle,
            None,
        );
        other_summary.location = "/elsewhere".to_owned();
        let snapshot = pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![
                pending_summary(&here, runtime::SessionActivity::Idle, None),
                other_summary,
            ],
        );
        let baseline = super::create_baseline_from(Some(&snapshot), &location)
            .expect("baseline from a ready snapshot");
        assert_eq!(baseline, std::collections::BTreeSet::from([here]));
    }

    #[tokio::test]
    async fn a_failed_interrupt_prepare_leaves_no_pending_entry() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, _session) = connect_fake(&fake);
        service
            .ready_snapshot(_session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        let foreign = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_foreign").expect("fixture id"),
        );
        let mut effects = JoinSet::new();
        let result = app.interrupt(&mut service, &mut effects, foreign);
        assert!(result.is_err(), "preparing an unknown server must fail");
        assert!(
            app.pending_interrupts.is_empty(),
            "a prepare failure leaves nothing pending to fire later"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_dispatch_error_settles_only_its_own_press() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        let first = app.track_pending_interrupt(session.clone());
        let second = app.track_pending_interrupt(session.clone());
        // The first press fails after the second replaced it: the
        // newer press's entry and outcome stay untouched.
        app.complete(
            &mut service,
            Completion::Interrupt {
                session: session.clone(),
                press: first,
                result: Err("dispatch failed".to_owned()),
            },
        )
        .await;
        assert_eq!(
            app.pending_interrupts
                .get(&session)
                .map(|pending| pending.press),
            Some(second),
            "a superseded press must not remove the newer entry"
        );
        assert!(
            app.notice.is_empty(),
            "a superseded press claims nothing: {:?}",
            app.notice
        );
        // Confirmation lands, then the same press's late dispatch
        // error arrives: it must not overwrite the confirmed notice.
        app.snapshot = Some(pending_snapshot(
            server,
            identity::ConnectionEpoch::INITIAL,
            vec![pending_summary(
                &session,
                runtime::SessionActivity::Idle,
                Some(runtime::ExecutionResult::Interrupted),
            )],
        ));
        app.note_pending_interrupts();
        assert_eq!(app.notice.text, "Interrupted");
        app.complete(
            &mut service,
            Completion::Interrupt {
                session: session.clone(),
                press: second,
                result: Err("late dispatch failure".to_owned()),
            },
        )
        .await;
        assert_eq!(
            app.notice.text, "Interrupted",
            "a late dispatch error must not overwrite a confirmed outcome"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_failed_child_watch_enable_is_retried_on_the_next_refresh() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let running_child = runtime::JobInfo {
            id: "job_child".to_owned(),
            session_id: None,
            kind: "subagent".to_owned(),
            status: "running".to_owned(),
            title: None,
            command: None,
            description: None,
            shell_id: None,
            child_session_id: Some("ses_child_of_root".to_owned()),
        };
        let mut app = App::new(None, None);
        // Root on a server with no attached handle: enabling the watch
        // cannot succeed, so watched_root must stay unset and the next
        // refresh must retry rather than early-return forever.
        let foreign_root = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_foreign_root").expect("fixture id"),
        );
        app.session = Some(foreign_root.clone());
        app.jobs.update(
            &foreign_root,
            &runtime::JobsState::Confirmed(vec![running_child.clone()]),
            &[],
        );
        app.sync_child_watch(&mut service).await;
        assert_eq!(
            app.watched_root, None,
            "a failed enable must not be recorded as watching"
        );
        // The retry against the attached server records the watch.
        app.session = Some(session.clone());
        app.jobs.update(
            &session,
            &runtime::JobsState::Confirmed(vec![running_child]),
            &[],
        );
        app.sync_child_watch(&mut service).await;
        assert_eq!(app.watched_root, Some(session));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn a_new_last_error_becomes_an_error_notice_once() {
        // Since A2, benign protocol diagnostics (such as an unrecognized
        // server event) travel on `snapshot.diagnostics`, never on
        // `last_error`, so `retire_notice` no longer special-cases them:
        // any value arriving on `last_error` is a real error announcement.
        let server = ServerId::new();
        let mut snapshot = runtime::ServerSnapshot {
            server,
            epoch: identity::ConnectionEpoch::INITIAL,
            status: runtime::ConnectionStatus::Ready,
            version: None,
            server_now_ms: 0,
            sessions: Arc::from(Vec::new()),
            resources: Arc::from(Vec::new()),
            models: Arc::from(Vec::new()),
            agents: Arc::from(Vec::new()),
            commands: Arc::from(Vec::new()),
            mcp_servers: Arc::from(Vec::new()),
            location_catalogs: Arc::from(Vec::new()),
            capabilities: runtime::Capabilities::default(),
            prompt_policy: harness_api::PromptPolicy::default(),
            inbox: Arc::from(Vec::new()),
            compaction: None,
            goal: Default::default(),
            revert_phase: None,
            jobs: Default::default(),
            queue: None,
            turn_work: None,
            live: None,
            live_revision: 0,
            active: None,
            permissions: Arc::from(Vec::new()),
            forms: Arc::from(Vec::new()),
            location_forms: Arc::from(Vec::new()),
            shell_outputs: Arc::from(Vec::new()),
            last_error: Some("the server stopped".to_owned()),
            transcript_revision: 0,
            sessions_revision: 0,
            resources_revision: 0,
            interactions_revision: 0,
            inbox_revision: 0,
            catalog_revision: 0,
            child_activity: Default::default(),
            diagnostics: Arc::from(Vec::new()),
            shell_output_revision: 0,
            connection_revision: 0,
            publication_revision: 0,
        };
        let mut app = App::new(None, None);
        app.snapshot = Some(Arc::new(snapshot.clone()));
        app.retire_notice();
        assert_eq!(app.notice.text, "the server stopped");
        assert_eq!(app.notice.tone, super::Tone::Error);
        assert_eq!(
            app.last_error_seen.as_deref(),
            Some("the server stopped"),
            "it is recorded as seen so it is not re-announced"
        );
        // The same error again does not re-announce.
        app.notice.clear();
        app.retire_notice();
        assert!(
            app.notice.is_empty(),
            "a seen error must not become a notice again: {:?}",
            app.notice
        );
        // A new, different error does become a red notice.
        snapshot.last_error = Some("the connection was lost".to_owned());
        app.snapshot = Some(Arc::new(snapshot));
        app.retire_notice();
        assert_eq!(app.notice.text, "the connection was lost");
        assert_eq!(app.notice.tone, super::Tone::Error);
    }

    #[tokio::test]
    async fn notice_and_idle_grace_do_not_move_the_transcript() {
        let fake = FakeServer::start(FakeConfig::long(6))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24))
            .expect("test backend");
        let last_line = |terminal: &ratatui::Terminal<ratatui::backend::TestBackend>| {
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .rev()
                .find_map(|row| {
                    let text: String = (0..buffer.area.width)
                        .map(|column| buffer[(column, row)].symbol())
                        .collect();
                    let text = text.trim_end().to_owned();
                    if text.is_empty() {
                        None
                    } else {
                        Some((row, text))
                    }
                })
                .expect("a painted line")
        };
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw without notice");
        let (row_without, _) = last_line(&terminal);
        app.notice_info("something happened");
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw with notice");
        let (row_with, _) = last_line(&terminal);
        assert_eq!(
            row_with, row_without,
            "setting a notice must not move the last transcript line"
        );
        app.notice.clear();
        // Idle grace: a 2 s idle gap keeps the throbber facts, 4 s drops them.
        app.activity_started = Some(Instant::now() - Duration::from_secs(20));
        app.idle_since = Some(Instant::now() - Duration::from_secs(2));
        assert!(
            app.activity_facts().is_some(),
            "a 2 s idle gap keeps the throbber row"
        );
        assert!(
            app.activity_redraw().is_some(),
            "the row keeps waking during the grace period"
        );
        app.idle_since = Some(Instant::now() - Duration::from_secs(4));
        // C2-07: after the grace period the live row is replaced by the
        // done line in the same slot, so the row persists (now Completed).
        let done = app
            .activity_facts()
            .expect("done line replaces the live row");
        assert_eq!(done.phase, margarita_ui::throbber::Phase::Completed);
        assert!(done
            .completed_label
            .is_some_and(|label| label.starts_with("Done in")));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn typing_does_not_wait_for_storage() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let mut effects = JoinSet::new();
        for _ in 0..50 {
            app.key(
                &mut service,
                &mut effects,
                session.server(),
                &location,
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            )
            .await
            .expect("type a character");
        }
        assert_eq!(
            app.draft_saves.len(),
            1,
            "50 keystrokes keep one pending save"
        );
        let scope = draft_store::scope(&session);
        let stored = service
            .storage()
            .read_draft(session.server(), scope.key())
            .await
            .expect("read stored draft");
        assert!(
            stored.is_none(),
            "no storage write ran while typing: {stored:?}"
        );
        assert_eq!(
            app.drafts
                .get(&session)
                .expect("session draft")
                .editor
                .text()
                .len(),
            50
        );
        // Backdate the due time and flush as the loop top does.
        for due in app.draft_saves.values_mut() {
            *due = Instant::now() - Duration::from_secs(1);
        }
        app.flush_due_drafts(&mut effects, false);
        assert!(app.draft_saves.is_empty());
        let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("draft save settles")
            .expect("draft save effect")
            .expect("draft save task");
        app.complete(&mut service, done).await;
        let stored = service
            .storage()
            .read_draft(session.server(), scope.key())
            .await
            .expect("read stored draft after flush")
            .expect("draft stored after flush");
        assert_eq!(stored.text, "a".repeat(50));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_submit_is_never_resurrected_by_a_late_draft_save() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.edit(&mut service, |editor| {
            editor.set_text("a prompt that will be sent".to_owned());
            true
        });
        assert_eq!(app.draft_saves.len(), 1);
        let mut effects = JoinSet::new();
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("submit the typed prompt");
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("submit settles")
        {
            app.complete(&mut service, done.expect("submit effect"))
                .await;
        }
        // The stale save now runs; its flush-time revision is newer than
        // the submission record, so flushing it must not resurrect the
        // prompt as an unsent draft. (The accepted clear also scheduled a
        // save of the empty text, which removes the draft.)
        app.flush_due_drafts(&mut effects, true);
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("late save settles")
        {
            app.complete(&mut service, done.expect("late save effect"))
                .await;
        }
        let scope = draft_store::scope(&session);
        let stored = service
            .storage()
            .read_draft(session.server(), scope.key())
            .await
            .expect("read stored draft");
        assert!(
            stored.is_none(),
            "a submitted prompt is not resurrected: {stored:?}"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn exit_flushes_pending_drafts() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.edit(&mut service, |editor| {
            editor.set_text("typed just before exit".to_owned());
            true
        });
        assert_eq!(app.draft_saves.len(), 1);
        let mut effects = JoinSet::new();
        app.flush_due_drafts(&mut effects, true);
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("exit flush settles")
        {
            app.complete(&mut service, done.expect("exit flush effect"))
                .await;
        }
        let scope = draft_store::scope(&session);
        let stored = service
            .storage()
            .read_draft(session.server(), scope.key())
            .await
            .expect("read stored draft")
            .expect("exit flush stored the draft");
        assert_eq!(stored.text, "typed just before exit");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    #[ignore = "manual performance measurement on this machine"]
    async fn measure_key_latency_with_storage() {
        let fake = FakeServer::start(FakeConfig::long(300))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open long conversation");
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.items.len() > 100)
                {
                    break;
                }
                updates.recv().await.expect("long history update");
            }
        })
        .await
        .expect("long history loads");
        let location = LocationKey::try_new("/srv/long").expect("location");
        let mut effects = JoinSet::new();
        let mut samples = Vec::with_capacity(100);
        for _ in 0..100 {
            let started = std::time::Instant::now();
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            )
            .await
            .expect("benchmark key");
            samples.push(started.elapsed());
            app.key(
                &mut service,
                &mut effects,
                server,
                &location,
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            )
            .await
            .expect("benchmark reset key");
        }
        samples.sort_unstable();
        let at = |percent: usize| samples[samples.len() * percent / 100];
        let max = samples.last().copied().unwrap_or_default();
        println!(
            "margarita key latency with storage: p50={:?} p95={:?} max={:?}",
            at(50),
            at(95),
            max
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    #[ignore = "manual memory and operation-count measurement on this machine"]
    async fn measure_session_switch_memory_and_operations() {
        let mut config = FakeConfig::long(60);
        let mut second = config.sessions[0].clone();
        second["id"] = serde_json::json!("ses_second");
        second["title"] = serde_json::json!("Second session");
        config.sessions.push(second);
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open the long conversation");
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.items.len() >= 60)
                {
                    break;
                }
                updates.recv().await.expect("long history update");
            }
        })
        .await
        .expect("long history loads");
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36))
            .expect("benchmark backend");
        let first_paint = std::time::Instant::now();
        terminal
            .draw(|frame| app.render(frame))
            .expect("first paint");
        let first_paint = first_paint.elapsed();
        let second = SessionKey::new(
            server,
            SessionId::try_new("ses_second").expect("second session"),
        );
        let baseline = resident_bytes();
        let switches = 20;
        let started = std::time::Instant::now();
        for _ in 0..switches {
            app.open(&mut service, second.clone())
                .await
                .expect("open the second conversation");
            app.refresh(&mut service, server).await;
            terminal
                .draw(|frame| app.render(frame))
                .expect("second conversation frame");
            app.open(&mut service, session.clone())
                .await
                .expect("return to the long conversation");
            app.refresh(&mut service, server).await;
            terminal
                .draw(|frame| app.render(frame))
                .expect("long conversation frame");
        }
        let switch_elapsed = started.elapsed();
        let after = resident_bytes();
        let rows = app
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .map_or(0, |active| active.items.len());
        println!(
            "margarita session-switch fixture: {rows} rows, first paint {first_paint:?}, \
             {switches} round trips in {switch_elapsed:?}"
        );
        println!(
            "margarita session-switch counts: refreshes={} projections={} renders={}",
            app.counters.refreshes, app.counters.projections, app.counters.renders
        );
        match (baseline, after) {
            (Some(before), Some(after)) => println!(
                "margarita session-switch resident bytes: before={before} after={after} delta={}",
                after.saturating_sub(before)
            ),
            _ => println!("margarita session-switch resident bytes: unavailable"),
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn modeled_initial_prompt_creates_one_session_and_sends_once() {
        let mut config = FakeConfig::long(1);
        config.models = vec![serde_json::json!({
            "modelID": "deepseek-4.1", "providerID": "opencode", "name": "DeepSeek",
            "type": "chat", "enabled": true, "variants": [{"id": "high"}]
        })];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.home = Some((location.clone(), server));
        app.new_choice_target = app.home.clone();
        app.overview_project = Some((location.clone(), server));
        app.overview_focused = true;
        app.route = Route::Overview;
        service
            .coordinator_mut()
            .select_server(server)
            .expect("select the launch server");
        app.refresh(&mut service, server).await;
        let model = harness_api::ModelRef {
            provider_id: "opencode".to_owned(),
            id: "deepseek-4.1".to_owned(),
            variant: Some("high".to_owned()),
        };
        app.new_choice.model = Some(model.clone());
        app.new_choice.model_source = super::NewModelSource::Cli;
        app.edit_overview(|editor| editor.insert("my prompt here"));
        let mut effects = JoinSet::new();
        app.drive_new_location(&service, &mut effects);
        let read = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("catalog read settles")
            .expect("catalog effect")
            .expect("catalog task");
        app.complete(&mut service, read).await;
        app.overview_key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("request creation");
        let created = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("creation settles")
            .expect("creation effect")
            .expect("creation task");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot
                        .sessions
                        .iter()
                        .any(|summary| summary.key.session().as_str() != "ses_long")
                }) {
                    break;
                }
                updates.recv().await.expect("created session update");
            }
        })
        .await
        .expect("created session publishes");
        app.complete(&mut service, created).await;
        assert!(
            matches!(app.route, Route::Conversation),
            "created session did not open: {:?}",
            app.notice
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if let Err(error) = app.send_new_prompt(&mut service, &mut effects).await {
                    panic!("initial prompt: {error}");
                }
                if !effects.is_empty() {
                    break;
                }
                updates.recv().await.expect("active conversation update");
            }
        })
        .await
        .expect("initial prompt dispatches");
        let prompt = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("prompt settles")
            .expect("prompt effect")
            .expect("prompt task");
        app.complete(&mut service, prompt).await;
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.config.sessions.len(), 2, "exactly one new session");
            assert_eq!(
                state.config.sessions[0]["model"],
                serde_json::json!({
                    "providerID": "opencode", "id": "deepseek-4.1", "variant": "high"
                })
            );
            assert_eq!(state.admitted_prompts.len(), 1, "exactly one prompt");
            assert_eq!(
                state.admitted_prompts[0]["payload"]["text"],
                "my prompt here"
            );
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn unknown_create_with_a_concurrent_creation_opens_none_and_keeps_the_draft() {
        let mut config = FakeConfig::long(1);
        config.drop_create_response = true;
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.home = Some((location.clone(), server));
        app.new_choice_target = app.home.clone();
        app.overview_project = Some((location.clone(), server));
        app.overview_focused = true;
        app.route = Route::Overview;
        app.refresh(&mut service, server).await;
        service
            .coordinator_mut()
            .select_server(server)
            .expect("select the launch server");
        app.edit_overview(|editor| editor.insert("my prompt here"));
        let mut effects = JoinSet::new();
        app.overview_key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("request creation");
        let created = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("creation settles")
            .expect("creation effect")
            .expect("creation task");
        // Someone else creates a session at the same location while the
        // outcome is in flight: two candidates, neither provably ours.
        {
            let state = fake.state();
            let mut state = state.lock().await;
            let mut other = state.config.sessions[0].clone();
            other["id"] = serde_json::json!("ses_concurrent");
            other["title"] = serde_json::json!("someone else");
            state.config.sessions.insert(0, other);
        }
        fake.state()
            .emit(serde_json::json!({
                "id": "evt_concurrent",
                "created": 4_000_000_000_000.0,
                "type": "session.created",
                "data": {"sessionID": "ses_concurrent", "projectID": "prj_created", "location": {"directory": "/srv/long"}}
            }))
            .await
            .expect("emit concurrent creation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                let listed = service
                    .snapshot(server)
                    .map(|snapshot| {
                        snapshot
                            .sessions
                            .iter()
                            .filter(|s| s.key.session().as_str() != "ses_long")
                            .count()
                    })
                    .unwrap_or(0);
                if listed >= 2 {
                    break;
                }
                updates.recv().await.expect("listing update");
            }
        })
        .await
        .expect("both new sessions publish");
        app.complete(&mut service, created).await;
        assert!(app.session.is_none(), "ambiguous candidates open nothing");
        assert!(app.pending_unknown_create.is_none());
        assert!(matches!(app.route, Route::Overview));
        assert_eq!(
            app.overview_editor.text(),
            "my prompt here",
            "the draft is kept"
        );
        assert!(
            app.notice.text.contains("none was opened"),
            "the reason is said: {}",
            app.notice.text
        );
        {
            let state = fake.state();
            let state = state.lock().await;
            assert!(
                state.admitted_prompts.is_empty(),
                "the prompt reaches no session"
            );
        }
        service.shutdown().await.expect("shut down fixture client");
    }
    #[tokio::test]
    async fn ctrl_page_up_retries_a_failed_history_load_and_clears_the_error() {
        let mut config = FakeConfig::long(1);
        config.messages_failure = Some(500);
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open the conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.session_history_error().is_some() {
                    break;
                }
                updates.recv().await.expect("history failure update");
            }
        })
        .await
        .expect("the failed tail load retains its error");
        {
            let state = fake.state();
            let mut state = state.lock().await;
            state.config.messages_failure = None;
        }
        assert!(
            app.session_history_error().is_some(),
            "still failing before the retry key"
        );
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+page up");
        assert_eq!(effects.len(), 1, "the retry key dispatches");
        let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("retry settles")
            .expect("retry effect")
            .expect("retry task");
        app.complete(&mut service, done).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.session_history_error().is_none() {
                    break;
                }
                updates.recv().await.expect("retry update");
            }
        })
        .await
        .expect("a successful tail retry clears the retained error");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn history_retry_without_a_resolvable_target_says_why() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let bogus = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_bogus").expect("fixture id"),
        );
        let mut app = App::new(None, None);
        app.route = Route::Conversation;
        app.session = Some(bogus.clone());
        app.snapshot = service.snapshot(server);
        let snapshot = std::sync::Arc::make_mut(app.snapshot.as_mut().expect("snapshot"));
        let mut resources = snapshot.resources.to_vec();
        resources.push(runtime::SessionResource {
            key: bogus.clone(),
            binding: identity::BindingRevision::INITIAL,
            activity: runtime::SessionActivity::Idle,
            transcript: runtime::TranscriptState::Materialized,
            history_error: Some("tail failed".to_owned()),
            inbox: runtime::InboxState::Loaded,
            queued: None,
            pending_permissions: 0,
            pending_forms: 0,
            pending_reads: runtime::PendingReads::default(),
            unresolved_work: true,
            readiness: runtime::SessionReadiness::Ready,
        });
        snapshot.resources = std::sync::Arc::from(resources);
        assert!(app.session_history_error().is_some());
        let mut effects = JoinSet::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL),
        )
        .await
        .expect("ctrl+page up");
        assert!(effects.is_empty(), "nothing dispatched without a target");
        assert!(
            app.notice.text.contains("History retry unavailable"),
            "the dead instruction is replaced by the reason: {}",
            app.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }
    #[tokio::test]
    async fn unknown_candidates_exclude_baseline_and_route_sessions() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        service
            .coordinator_mut()
            .select_server(server)
            .expect("select the launch server");
        let prepared = service
            .coordinator_mut()
            .prepare_create_session(server, location.clone(), None, None)
            .expect("prepare a creation intent");
        let intent = prepared.navigation_intent().clone();
        let baseline = std::collections::BTreeSet::from([session.clone()]);
        let candidates = App::unknown_candidates(&baseline, &service, &intent, &location);
        assert!(
            candidates.is_empty(),
            "the only listed session is in the baseline: {candidates:?}"
        );
        let empty = std::collections::BTreeSet::new();
        let candidates = App::unknown_candidates(&empty, &service, &intent, &location);
        assert_eq!(
            candidates,
            vec![session.clone()],
            "outside the baseline the listed session is a candidate"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn unknown_create_lands_when_the_reconciled_listing_arrives() {
        let mut config = FakeConfig::long(1);
        config.drop_create_response = true;
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        // Hold session-list replies from here on: the reconcile the
        // runtime fires for the Unknown outcome cannot land until the
        // gate is released, which is the real ordering in production.
        let gate = MessageGate::default();
        {
            let state = fake.state();
            let mut state = state.lock().await;
            state.config.sessions_gate = Some(gate.clone());
        }
        let mut app = App::new(None, None);
        app.home = Some((location.clone(), server));
        app.new_choice_target = app.home.clone();
        app.overview_project = Some((location.clone(), server));
        app.overview_focused = true;
        app.route = Route::Overview;
        app.refresh(&mut service, server).await;
        service
            .coordinator_mut()
            .select_server(server)
            .expect("select the launch server");
        app.edit_overview(|editor| editor.insert("my prompt here"));
        let mut effects = JoinSet::new();
        app.overview_key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("request creation");
        let created = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("creation settles")
            .expect("creation effect")
            .expect("creation task");
        // The outcome is handled before the reconciled listing lands:
        // nothing is guessed yet, the outcome parks.
        app.complete(&mut service, created).await;
        assert!(!app.creating);
        assert!(
            app.pending_unknown_create.is_some(),
            "an unreconciled Unknown parks instead of stranding or guessing"
        );
        assert!(app.session.is_none(), "nothing opened before the listing");
        // The listing lands; refresh resolves the parked outcome.
        gate.release.add_permits(1);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.session.is_some() {
                    break;
                }
                updates.recv().await.expect("reconciled listing update");
            }
        })
        .await
        .expect("the parked outcome lands when the listing arrives");
        assert!(app.pending_unknown_create.is_none());
        let landed = app.session.clone().expect("the created session opened");
        assert_ne!(
            landed.session().as_str(),
            "ses_long",
            "it opened the daemon-created session, not the baseline one"
        );
        assert!(matches!(app.route, Route::Conversation));
        // Identity from a listing alone is not proof: the prompt was
        // kept in the draft, never staged into the candidate.
        assert_eq!(
            app.overview_editor.text(),
            "my prompt here",
            "the initial draft is kept, not sent"
        );
        assert!(
            app.notice.text.contains("kept, not sent"),
            "the reason is said out loud: {}",
            app.notice.text
        );
        {
            let state = fake.state();
            let state = state.lock().await;
            assert!(state.admitted_prompts.is_empty(), "no prompt was admitted");
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn delayed_new_catalogs_coalesce_and_keep_keys_responsive() {
        let gate = MessageGate::default();
        let mut config = FakeConfig::long(1);
        config
            .location_model_gates
            .insert("/srv/long".into(), gate.clone());
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.home = Some((location.clone(), server));
        app.new_choice_target = app.home.clone();
        app.refresh(&mut service, server).await;
        let mut effects = JoinSet::new();
        app.drive_new_location(&service, &mut effects);
        app.drive_new_location(&service, &mut effects);
        assert_eq!(effects.len(), 1, "one in-flight read per target and epoch");

        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        )
        .await
        .expect("keys are not blocked by the catalog read");
        assert_eq!(app.overview_editor.text(), "x");

        gate.release.add_permits(1);
        let read = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("catalog read settles")
            .expect("catalog effect")
            .expect("catalog task");
        app.complete(&mut service, read).await;
        assert!(
            app.new_snapshot.is_some(),
            "the target snapshot is retained"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn reentering_the_new_flow_retries_a_failed_catalog_slot() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.home = Some((location.clone(), server));
        app.new_choice_target = app.home.clone();
        app.route = Route::Overview;
        app.refresh(&mut service, server).await;
        let mut effects = JoinSet::new();
        app.drive_new_location(&service, &mut effects);
        assert_eq!(effects.len(), 1, "entering the flow reads once");
        let read = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("catalog read settles")
            .expect("catalog effect")
            .expect("catalog task");
        app.complete(&mut service, read).await;
        // The runtime slot for this location reports Failed: the state a
        // failed models read leaves behind. The next drive inherits it in
        // the snapshot it holds before syncing a fresh one.
        let fail_slot = |app: &mut App| {
            let snapshot =
                std::sync::Arc::make_mut(app.new_snapshot.as_mut().expect("new snapshot"));
            let mut catalogs: Vec<runtime::LocationCatalog> = snapshot.location_catalogs.to_vec();
            let catalog = catalogs
                .iter_mut()
                .find(|catalog| catalog.location == location)
                .expect("location catalog");
            catalog.models.status = runtime::CatalogStatus::Failed {
                message: "models read failed".to_owned(),
            };
            snapshot.location_catalogs = std::sync::Arc::from(catalogs);
        };
        fail_slot(&mut app);
        // Staying in the flow keeps the dedupe: no retry every tick.
        app.drive_new_location(&service, &mut effects);
        assert!(effects.is_empty(), "no retry while staying in the flow");
        // Leaving and re-entering is the retry point.
        app.fresh = false;
        app.route = Route::Conversation;
        app.drive_new_location(&service, &mut effects);
        assert!(effects.is_empty(), "no read outside the flow");
        fail_slot(&mut app);
        app.route = Route::Overview;
        app.drive_new_location(&service, &mut effects);
        assert_eq!(effects.len(), 1, "re-entering retries the failed slot");
        let retry = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("retry settles")
            .expect("retry effect")
            .expect("retry task");
        app.complete(&mut service, retry).await;
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn busy_send_queues_and_explicit_steer_steers_exactly_once() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        fake.state()
            .emit(serde_json::json!({
                "id": "evt_queue_busy", "created": 81.0,
                "type": "session.status",
                "data": {"sessionID": "ses_long", "status": {"type": "busy"}}
            }))
            .await
            .expect("emit busy status");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.session_activity() == Some(&SessionActivity::Busy) {
                    break;
                }
                updates.recv().await.expect("busy update");
            }
        })
        .await
        .expect("busy state publishes");

        let mut effects = JoinSet::new();
        app.edit(&mut service, |editor| {
            editor.set_text("queued while busy".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("queue busy prompt");
        let queued = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("queue settles")
            .expect("queue effect")
            .expect("queue task");
        app.complete(&mut service, queued).await;

        app.edit(&mut service, |editor| {
            editor.set_text("steer into the turn".to_owned());
            true
        });
        assert_eq!(
            app.action(true),
            client_core::ComposerAction::Steer,
            "a busy session with the steer modifier must steer"
        );
        app.submit(&mut service, &mut effects, true)
            .await
            .expect("steer prompt");
        let steered = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("steer settles")
            .expect("steer effect")
            .expect("steer task");
        app.complete(&mut service, steered).await;

        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.admitted_prompts.len(), 2, "each action sends once");
            assert_eq!(state.admitted_prompts[0]["delivery"], "queue");
            assert_eq!(state.admitted_prompts[1]["delivery"], "steer");
            assert_eq!(
                state.admitted_prompts[0]["payload"]["text"],
                "queued while busy"
            );
            assert_eq!(
                state.admitted_prompts[1]["payload"]["text"],
                "steer into the turn"
            );
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn local_history_plan_and_rewind_use_bounded_views_without_prompt_admission() {
        let fake = FakeServer::start(FakeConfig::long(2))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| !active.items.is_empty())
                {
                    break;
                }
                updates.recv().await.expect("detail update");
            }
        })
        .await
        .expect("loaded history");
        fake.state()
            .emit(serde_json::json!({
                "id": "evt_rewind_idle", "created": 80.0,
                "type": "session.status",
                "data": {"sessionID": "ses_long", "status": {"type": "idle"}}
            }))
            .await
            .expect("emit idle status");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.session_activity() == Some(&SessionActivity::Idle) {
                    break;
                }
                updates.recv().await.expect("idle update");
            }
        })
        .await
        .expect("idle state publishes");

        let mut effects = JoinSet::new();
        app.edit(&mut service, |editor| {
            editor.set_text("/history".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("open history");
        assert!(matches!(app.route, Route::History(_)));
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        app.key(&mut service, &mut effects, server, &location, escape)
            .await
            .expect("close history");
        assert!(matches!(app.route, Route::Conversation));

        app.edit(&mut service, |editor| {
            editor.set_text("/plan".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("read plan");
        let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("plan read settles")
            .expect("plan effect")
            .expect("plan task");
        app.complete(&mut service, done).await;
        assert!(matches!(app.route, Route::Plan(_)));
        app.key(&mut service, &mut effects, server, &location, escape)
            .await
            .expect("close plan");

        app.edit(&mut service, |editor| {
            editor.set_text("/rewind".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("open rewind");
        assert!(matches!(app.route, Route::Rewind(_)));
        let preview = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("preview settles")
            .expect("preview effect")
            .expect("preview task");
        app.complete(&mut service, preview).await;
        let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        app.key(&mut service, &mut effects, server, &location, key('s'))
            .await
            .expect("stage rewind");
        let stage = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("stage settles")
            .expect("stage effect")
            .expect("stage task");
        app.complete(&mut service, stage).await;
        let staged = match &app.route {
            Route::Rewind(view) => view.staged().cloned(),
            _ => None,
        };
        let steps = fake.state().lock().await.config.revert_steps.clone();
        assert!(
            staged.is_some(),
            "the stage must be confirmed; steps: {steps:?}, notice: {:?}",
            app.notice
        );
        app.key(&mut service, &mut effects, server, &location, key('c'))
            .await
            .expect("commit rewind");
        let commit = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("commit settles")
            .expect("commit effect")
            .expect("commit task");
        app.complete(&mut service, commit).await;
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.config.revert_steps, ["stage", "commit"]);
            assert!(state.admitted_prompts.is_empty());
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    /// Opens the long fixture conversation and waits until its history
    /// is loaded and the session reports idle.
    async fn open_loaded_idle(
        fake: &FakeServer,
        app: &mut App,
        service: &mut ClientService,
        server: ServerId,
    ) {
        let mut updates = service.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| !active.items.is_empty())
                {
                    break;
                }
                updates.recv().await.expect("detail update");
            }
        })
        .await
        .expect("loaded history");
        fake.state()
            .emit(serde_json::json!({
                "id": "evt_rewind_idle", "created": 80.0,
                "type": "session.status",
                "data": {"sessionID": "ses_long", "status": {"type": "idle"}}
            }))
            .await
            .expect("emit idle status");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(service, server).await;
                if app.session_activity() == Some(&SessionActivity::Idle) {
                    break;
                }
                updates.recv().await.expect("idle update");
            }
        })
        .await
        .expect("idle state publishes");
    }

    /// Drains every pending fixture effect into the app under test.
    async fn drain_effects(
        app: &mut App,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
    ) {
        while !effects.is_empty() {
            match tokio::time::timeout(Duration::from_secs(5), effects.join_next()).await {
                Ok(Some(done)) => app.complete(service, done.expect("effect task")).await,
                Ok(None) => break,
                Err(_) => panic!("effects drained within timeout"),
            }
        }
        assert!(effects.is_empty(), "all effects drained");
    }

    #[tokio::test]
    async fn conversation_only_is_not_offered_on_a_staged_files_harness() {
        let fake = FakeServer::start(FakeConfig::long(2))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        open_loaded_idle(&fake, &mut app, &mut service, server).await;
        let sessions_before = fake.state().lock().await.config.sessions.len();

        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/rewind").await;
        assert!(matches!(app.route, Route::Rewind(_)));
        drain_effects(&mut app, &mut service, &mut effects).await;
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        app.key(&mut service, &mut effects, server, &location, key('o'))
            .await
            .expect("toggle conversation-only scope");
        drain_effects(&mut app, &mut service, &mut effects).await;
        let (conversation_only, offered) = match &app.route {
            Route::Rewind(view) => (view.conversation_only(), view.conversation_only_offered()),
            _ => (false, true),
        };
        assert!(
            !conversation_only,
            "the o key cannot select a scope this harness cannot honor"
        );
        assert!(
            !offered,
            "conversation-only is not offered on a staged-files harness"
        );
        {
            let state = fake.state();
            let state = state.lock().await;
            assert!(
                state.config.revert_steps.is_empty(),
                "the refused stage never reached the backend"
            );
            assert_eq!(
                state.config.sessions.len(),
                sessions_before,
                "nothing was forked"
            );
            assert!(state.admitted_prompts.is_empty());
        }
        assert_eq!(
            app.session.as_ref(),
            Some(&session),
            "the source session stays visible after the refusal"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn conflict_then_force_retry_is_refused_on_a_staged_files_harness() {
        let fake = FakeServer::start(FakeConfig::long(2))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        open_loaded_idle(&fake, &mut app, &mut service, server).await;

        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/rewind").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        app.key(&mut service, &mut effects, server, &location, key('s'))
            .await
            .expect("stage rewind");
        drain_effects(&mut app, &mut service, &mut effects).await;
        let _first_boundary = match &app.route {
            Route::Rewind(view) => view.staged().cloned(),
            _ => None,
        }
        .expect("the stage is confirmed before the commit guard check");

        // While the commit is in flight, a second commit key does not
        // dispatch again.
        app.key(&mut service, &mut effects, server, &location, key('c'))
            .await
            .expect("commit rewind");
        app.key(&mut service, &mut effects, server, &location, key('c'))
            .await
            .expect("second commit key while pending");
        assert_eq!(
            effects.len(),
            1,
            "only the in-flight commit is pending; the guard held the second key"
        );
        drain_effects(&mut app, &mut service, &mut effects).await;

        // Stage again for the conflict leg.
        app.key(&mut service, &mut effects, server, &location, key('s'))
            .await
            .expect("stage rewind again");
        drain_effects(&mut app, &mut service, &mut effects).await;
        let boundary = match &app.route {
            Route::Rewind(view) => view.staged().cloned(),
            _ => None,
        }
        .expect("the second stage is confirmed");
        // The commit stops on changed files; the refusal names them
        // typed on the outcome and in the backend message.
        let backend_error = harness_api::BackendError::rewind_conflict(vec![
            "src/a.rs".to_owned(),
            "src/b.rs".to_owned(),
        ]);
        let mut outcome = runtime::RevertOutcome::new(runtime::CommandOutcome::Rejected {
            reason: backend_error.message.clone(),
        });
        outcome.conflicts = backend_error.conflicts.clone();
        app.complete(
            &mut service,
            Completion::Revert {
                session: session.clone(),
                step: super::RevertStep::Commit(boundary),
                result: client_core::OperationOutcome::new(
                    client_core::OperationId::new(41),
                    client_core::OperationKind::Revert,
                    Some(session.clone()),
                    Ok(outcome),
                ),
            },
        )
        .await;
        let conflict = match &app.route {
            Route::Rewind(view) => view.conflict().map(<[String]>::to_vec),
            _ => None,
        };
        assert_eq!(
            conflict,
            Some(vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()]),
            "the typed blocking files are kept for the retry"
        );
        app.key(&mut service, &mut effects, server, &location, key('f'))
            .await
            .expect("retry the commit with force");
        drain_effects(&mut app, &mut service, &mut effects).await;
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(
                state.config.revert_steps,
                ["stage", "commit", "stage"],
                "the force retry is refused locally on a staged-files harness"
            );
            assert!(state.admitted_prompts.is_empty());
        }
        let conflict = match &app.route {
            Route::Rewind(view) => view.conflict().map(<[String]>::to_vec),
            _ => None,
        };
        assert_eq!(
            conflict,
            Some(vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()]),
            "the refusal keeps the typed blocking files for a later retry"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn conflict_parser_reads_the_real_backend_message_shape() {
        let error = harness_api::BackendError::rewind_conflict(vec![
            "src/a.rs".to_owned(),
            "src/b.rs".to_owned(),
        ]);
        assert_eq!(
            super::operations::rewind_conflict_files(&error.message),
            Some(error.conflicts.clone()),
            "the display fallback parses the names the backend message carries"
        );
        assert_eq!(
            super::operations::rewind_conflict_files("rewind is unavailable"),
            None
        );
    }

    #[tokio::test]
    async fn undo_and_redo_dispatch_as_server_commands() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        open_loaded_idle(&fake, &mut app, &mut service, server).await;

        let mut effects = JoinSet::new();
        // Malformed arguments are screened before dispatch: nothing
        // reaches the server for either command.
        submit_text(&mut app, &mut service, &mut effects, "/undo soon").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        assert!(
            app.notice.text.contains("Usage: /undo"),
            "malformed undo is refused with usage: {:?}",
            app.notice.text
        );
        submit_text(&mut app, &mut service, &mut effects, "/redo now").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        assert!(
            app.notice.text.contains("Usage: /redo"),
            "redo with arguments is refused with usage: {:?}",
            app.notice.text
        );
        {
            let state = fake.state();
            let state = state.lock().await;
            assert!(
                state.command_runs.is_empty(),
                "malformed undo/redo dispatched nothing: {:?}",
                state.command_runs
            );
        }
        submit_text(&mut app, &mut service, &mut effects, "/undo 2").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        submit_text(&mut app, &mut service, &mut effects, "/redo").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty());
        let names: Vec<&str> = state
            .command_runs
            .iter()
            .filter_map(|run| run["name"].as_str())
            .collect();
        assert_eq!(
            names,
            ["undo", "redo"],
            "each command dispatched once, as a server command"
        );
        drop(state);
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn esc_esc_opens_rewind_when_idle_but_not_when_busy() {
        let fake = FakeServer::start(FakeConfig::long(2))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        open_loaded_idle(&fake, &mut app, &mut service, server).await;
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let mut effects = JoinSet::new();

        // Idle, empty draft: the second Esc opens the rewind picker.
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("first esc arms");
        assert!(matches!(app.route, Route::Conversation));
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("second esc opens rewind");
        assert!(
            matches!(app.route, Route::Rewind(_)),
            "Esc Esc while idle opens the rewind picker"
        );
        drain_effects(&mut app, &mut service, &mut effects).await;
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("close rewind");
        assert!(matches!(app.route, Route::Conversation));

        // Busy: Esc interrupts instead, and Esc Esc opens nothing.
        let mut updates = service.subscribe();
        fake.state()
            .emit(serde_json::json!({
                "id": "evt_rewind_busy", "created": 90.0,
                "type": "session.status",
                "data": {"sessionID": "ses_long", "status": {"type": "busy"}}
            }))
            .await
            .expect("emit busy status");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .session_activity()
                    .is_some_and(SessionActivity::is_working)
                {
                    break;
                }
                updates.recv().await.expect("busy update");
            }
        })
        .await
        .expect("busy state publishes");
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("first esc interrupts");
        app.key(&mut service, &mut effects, server, &location, esc)
            .await
            .expect("second esc interrupts again");
        assert!(
            matches!(app.route, Route::Conversation),
            "Esc Esc while busy never opens the rewind picker"
        );
        drain_effects(&mut app, &mut service, &mut effects).await;
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn revert_requires_the_history_only_operation() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session)
            .await
            .expect("open fixture conversation");
        app.refresh(&mut service, server).await;
        let mut effects = JoinSet::new();
        app.edit(&mut service, |editor| {
            editor.set_text("/revert".to_owned());
            true
        });
        // OpenCode advertises staged rewind but not history-only removal.
        let error = app
            .submit(&mut service, &mut effects, false)
            .await
            .expect_err("history removal is refused");
        assert_eq!(
            error.to_string(),
            "/revert is not available on this server."
        );
        assert!(effects.is_empty(), "refusal dispatches nothing");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn criteria_and_plan_are_saved_on_this_device_only() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let _updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.refresh(&mut service, server).await;
        let mut effects = JoinSet::new();
        app.edit(&mut service, |editor| {
            editor.set_text("/criteria the build is green; tests pass".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("save criteria");
        let saved = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("criteria save settles")
            .expect("criteria effect")
            .expect("criteria task");
        app.complete(&mut service, saved).await;
        assert!(
            app.notice.text.contains("Criteria saved"),
            "{}",
            app.notice.text
        );
        let record = service
            .storage()
            .read_plan(server, session.session().clone())
            .await
            .expect("read stored plan")
            .expect("criteria document");
        assert!(record.body.contains("the build is green"));
        {
            let state = fake.state();
            let state = state.lock().await;
            assert!(state.admitted_prompts.is_empty());
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn changed_initial_draft_never_sends_automatically() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let ready = service
            .ready_snapshot(session.server())
            .await
            .expect("fake session ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.stage_initial_prompt(
            &mut service,
            session.clone(),
            ready.epoch,
            "captured prompt".to_owned(),
            true,
        )
        .await
        .expect("stage initial prompt");
        app.edit(&mut service, |editor| {
            editor.set_text("newer draft".to_owned());
            true
        });
        let mut effects = JoinSet::new();
        let error = app
            .send_new_prompt(&mut service, &mut effects)
            .await
            .expect_err("a newer draft cancels the handoff");
        assert!(error.to_string().contains("composer changed"));
        assert!(effects.is_empty());
        assert_eq!(
            app.drafts
                .get(&session)
                .expect("session draft")
                .editor
                .text(),
            "newer draft"
        );
        assert!(fake.state().lock().await.admitted_prompts.is_empty());
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn new_session_reads_follow_the_selected_host_and_restore_its_draft() {
        let first = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("first fake OpenCode");
        let second = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("second fake OpenCode");
        let (_state, mut service, primary) = connect_fake(&first);
        let remote = ServerId::new();
        service
            .register_server(
                remote,
                ServerEndpoint::parse(&second.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("second fake endpoint"),
                None,
                None,
                client_core::ServerLocality::Remote,
            )
            .expect("attach second fake server");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(primary.server())
            .await
            .expect("primary ready");
        service.ready_snapshot(remote).await.expect("remote ready");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !service
                .snapshot(remote)
                .is_some_and(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
            {
                updates.recv().await.expect("registry snapshot");
            }
        })
        .await
        .expect("remote ready snapshot forwarded");
        let location = LocationKey::try_new("/srv/long").expect("same directory on both hosts");
        let mut app = App::new(None, None);
        app.home = Some((location.clone(), primary.server()));
        app.session = Some(primary.clone());
        app.snapshot = service.snapshot(primary.server());
        app.sync_new_location(&service);
        app.edit_overview(|editor| editor.insert("primary draft"));
        app.overview_project = Some((location, remote));
        let mut effects = JoinSet::new();
        app.drive_new_location(&service, &mut effects);
        app.drive_new_location(&service, &mut effects);
        assert_eq!(effects.len(), 1, "one read effect for the target epoch");
        assert_eq!(
            app.snapshot.as_ref().map(|snapshot| snapshot.server),
            Some(primary.server())
        );
        assert_eq!(
            app.new_snapshot.as_ref().map(|snapshot| snapshot.server),
            Some(remote)
        );
        assert!(app.overview_editor.text().is_empty());
        app.edit_overview(|editor| editor.insert("remote draft"));
        let remote_target = app.overview_project.take();
        app.sync_new_location(&service);
        assert_eq!(app.overview_editor.text(), "primary draft");
        let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("remote read settles")
            .expect("remote effect")
            .expect("remote effect succeeds");
        app.complete(&mut service, done).await;
        assert_eq!(app.overview_editor.text(), "primary draft");
        app.overview_project = remote_target;
        app.sync_new_location(&service);
        assert_eq!(app.overview_editor.text(), "remote draft");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn compaction_acknowledgement_reports_pending_and_blocks_duplicates() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let mut effects = JoinSet::new();
        app.edit(&mut service, |editor| {
            editor.set_text("/compact".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("request compaction");
        let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("compaction request settles")
            .expect("compaction effect")
            .expect("compaction effect succeeds");
        app.complete(&mut service, done).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.compaction == Some(runtime::CompactionPhase::Requested)
                }) {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("requested phase publishes");
        assert!(
            app.notice.text.contains("pending"),
            "request notice: {:?}",
            app.notice
        );
        app.edit(&mut service, |editor| {
            editor.set_text("/compact".to_owned());
            true
        });
        let duplicate = app
            .submit(&mut service, &mut effects, false)
            .await
            .expect_err("duplicate compaction is blocked");
        assert!(duplicate.to_string().contains("already"));
        assert!(effects.is_empty());
        assert_eq!(
            app.drafts
                .get(&session)
                .expect("kept command draft")
                .editor
                .text(),
            "/compact"
        );
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.compact_requests, 1);
            assert!(state.admitted_prompts.is_empty());
        }
        fake.state()
            .emit(serde_json::json!({
                "id": "evt_compaction_ended", "created": 8.0,
                "type": "session.compaction.ended",
                "data": {"sessionID": "ses_long", "reason": "manual", "text": "Fixture summary"}
            }))
            .await
            .expect("emit authoritative compaction completion");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.notice.text == "Context compacted" {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("confirmed completion notice");
        assert_eq!(
            app.drafts.get(&session).expect("newer draft").editor.text(),
            "/compact"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn compaction_lost_acknowledgement_preserves_newer_draft_and_never_retries() {
        let mut config = FakeConfig::long(1);
        config.drop_compact_response = true;
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut updates = service.subscribe();
        service
            .ready_snapshot(session.server())
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        fake.state()
            .emit(serde_json::json!({
                "id": "evt_compaction_fixture_busy", "created": 8.0,
                "type": "session.status",
                "data": {"sessionID": "ses_long", "status": {"type": "busy"}}
            }))
            .await
            .expect("emit busy status");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, session.server()).await;
                if app.session_activity() == Some(&SessionActivity::Busy) {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("busy state publishes before compaction");
        app.edit(&mut service, |editor| {
            editor.set_text("/compact".to_owned());
            true
        });
        let mut effects = JoinSet::new();
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("request compaction");
        app.edit(&mut service, |editor| {
            editor.set_text("newer draft".to_owned());
            true
        });
        let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("compaction request settles")
            .expect("compaction effect")
            .expect("compaction task succeeds");
        app.complete(&mut service, done).await;
        assert!(
            app.notice.text.contains("unknown"),
            "compaction notice: {:?}",
            app.notice
        );
        assert_eq!(
            app.drafts.get(&session).expect("newer draft").editor.text(),
            "newer draft"
        );
        assert!(effects.is_empty());
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.compact_requests, 1);
            assert!(state.admitted_prompts.is_empty());
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn ctrl_j_and_backslash_enter_insert_newlines() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut effects = JoinSet::new();
        app.edit(&mut service, |editor| {
            editor.set_text("line one".to_owned());
            true
        });
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        )
        .await
        .expect("Ctrl+J");
        assert_eq!(
            app.drafts.get(&session).expect("draft").editor.text(),
            "line one\n"
        );
        app.edit(&mut service, |editor| {
            editor.set_text("ends with slash\\".to_owned());
            true
        });
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("backslash Enter");
        assert_eq!(
            app.drafts.get(&session).expect("draft").editor.text(),
            "ends with slash\n",
            "the backslash is replaced by a newline, nothing submitted"
        );
        assert!(effects.is_empty(), "no prompt was submitted");
        assert!(
            fake.state().lock().await.admitted_prompts.is_empty(),
            "nothing reached the server"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn escape_closes_search_then_interrupts_the_busy_root_without_editing_draft() {
        let gate = MessageGate::default();
        let mut config = FakeConfig::long(1);
        config.interrupt_gate = Some(gate.clone());
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let snapshot = service
            .ready_snapshot(server)
            .await
            .expect("ready fake session");
        let mut snapshot = (*snapshot).clone();
        let summary = Arc::make_mut(&mut snapshot.sessions)
            .iter_mut()
            .find(|summary| summary.key == session)
            .expect("fixture session summary");
        summary.activity = SessionActivity::Busy;
        fake.state().lock().await.running = true;

        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(Arc::new(snapshot));
        app.route = Route::Search(Editor::new());
        app.drafts.insert(
            session.clone(),
            Draft {
                editor: Editor::with_text("keep my draft".to_owned()),
                ..Draft::default()
            },
        );
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let mut effects = JoinSet::new();
        let entered = gate.entered.notified();
        app.key(&mut service, &mut effects, server, &location, escape)
            .await
            .expect("close search");
        assert!(matches!(app.route, Route::Conversation));
        assert!(effects.is_empty(), "closing search must not interrupt");

        app.key(&mut service, &mut effects, server, &location, escape)
            .await
            .expect("interrupt busy root");
        assert_eq!(effects.len(), 1, "Escape must issue one prepared interrupt");
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .expect("interrupt reaches the fake server");
        gate.release.add_permits(1);
        tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("interrupt finishes")
            .expect("interrupt completion")
            .expect("interrupt task");
        assert_eq!(fake.state().lock().await.interrupted_sessions, ["ses_long"]);
        assert_eq!(
            app.drafts
                .get(&session)
                .expect("original draft")
                .editor
                .text(),
            "keep my draft"
        );
        service
            .shutdown()
            .await
            .expect("shut down the fixture client");
    }

    #[tokio::test]
    async fn native_goal_commands_use_prepared_operations_and_never_admit_a_prompt() {
        let mut config = FakeConfig::long(1);
        config.commands = vec![serde_json::json!({"name": "goal", "description": "Manage goal"})];
        config.goal_commands = true;
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        service
            .load_catalogs(server, location)
            .await
            .expect("request precise location catalog");
        let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(snapshot) = service.snapshot(server) {
                    if snapshot
                        .catalog_for(&session)
                        .is_some_and(|catalog| catalog.commands.loaded().is_some())
                    {
                        break snapshot;
                    }
                }
                updates.recv().await.expect("next fake server snapshot");
            }
        })
        .await
        .expect("location catalog publishes");

        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(snapshot);
        app.route = Route::Conversation;
        app.drafts.insert(
            session.clone(),
            Draft {
                editor: Editor::with_text("/go".to_owned()),
                ..Draft::default()
            },
        );
        assert!(app
            .completion_items()
            .iter()
            .any(|item| item.label == "/goal"));
        let mut effects = JoinSet::new();

        // `/goal` alone reads the badge state and dispatches nothing.
        app.edit(&mut service, |editor| {
            editor.set_text("/goal".to_owned());
            true
        });
        app.submit(&mut service, &mut effects, false)
            .await
            .expect("show the goal");
        assert!(effects.is_empty(), "showing a goal is not an operation");

        for argument in ["ship  it\n日本語", "pause", "resume", "clear"] {
            app.edit(&mut service, |editor| {
                editor.set_text(format!("/goal {argument}"));
                true
            });
            app.submit(&mut service, &mut effects, false)
                .await
                .expect("submit native goal action");
            let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
                .await
                .expect("goal action settles")
                .expect("one goal effect")
                .expect("goal task");
            app.complete(&mut service, completion).await;
        }
        {
            let state = fake.state();
            let state = state.lock().await;
            assert!(state.admitted_prompts.is_empty());
            assert_eq!(state.command_runs.len(), 4, "each action ran once");
            for command in &state.command_runs {
                assert_eq!(command["name"], "goal");
            }
            let texts: Vec<&str> = state
                .command_runs
                .iter()
                .map(|run| run["text"].as_str().unwrap_or_default())
                .collect();
            assert_eq!(
                texts,
                ["\"ship  it\n日本語\"", "pause", "resume", "clear"],
                "each goal action carries its submitted argument verbatim"
            );
            assert!(
                !state.config.goals.contains_key("ses_long"),
                "clear removed the goal"
            );
        }
        service
            .shutdown()
            .await
            .expect("shut down the fixture client");
    }

    #[tokio::test]
    async fn an_unsupported_native_goal_explains_itself_and_sends_nothing() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let snapshot = service
            .ready_snapshot(server)
            .await
            .expect("ready fake session");
        let mut snapshot = (*snapshot).clone();
        snapshot.capabilities = runtime::Capabilities::default();
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(Arc::new(snapshot));
        app.drafts.insert(
            session,
            Draft {
                editor: Editor::with_text("/goal pause".to_owned()),
                ..Draft::default()
            },
        );
        let mut effects = JoinSet::new();
        let error = app
            .submit(&mut service, &mut effects, false)
            .await
            .expect_err("an unsupported goal is refused");
        assert!(
            error.to_string().contains("does not support"),
            "the reason is explicit: {error}"
        );
        assert!(effects.is_empty(), "nothing was dispatched");
        assert!(fake.state().lock().await.admitted_prompts.is_empty());
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn an_unsupported_agent_picker_explains_itself() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        let server = session.server();
        let snapshot = service
            .ready_snapshot(server)
            .await
            .expect("ready fake session");
        let mut snapshot = (*snapshot).clone();
        snapshot.capabilities = runtime::Capabilities::default();
        let mut app = App::new(None, None);
        app.session = Some(session);
        app.snapshot = Some(Arc::new(snapshot));
        let error = app
            .open_catalog(crate::catalog::CatalogKind::Agent)
            .expect_err("an unsupported picker is refused");
        assert!(
            error.to_string().contains("does not offer agent selection"),
            "{error}"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    /// An app over the fake server with every capability unsupported.
    async fn app_without_capabilities(service: &ClientService, session: SessionKey) -> super::App {
        let snapshot = service
            .ready_snapshot(session.server())
            .await
            .expect("ready fake session");
        let mut snapshot = (*snapshot).clone();
        snapshot.capabilities = runtime::Capabilities::default();
        let mut app = super::App::new(None, None);
        app.session = Some(session);
        app.snapshot = Some(Arc::new(snapshot));
        app
    }

    #[tokio::test]
    async fn unsupported_queue_jobs_and_rewind_stay_hidden_with_a_reason() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut app = app_without_capabilities(&service, session.clone()).await;
        let mut effects = JoinSet::new();

        app.open_queue();
        assert!(
            !matches!(app.route, Route::Queue),
            "no queue panel without the inbox feature"
        );
        assert!(
            app.notice.text.contains("Queue is not available"),
            "the queue refusal is one visible line: {}",
            app.notice.text
        );

        app.open_jobs();
        assert!(
            !matches!(app.route, Route::Jobs),
            "no jobs panel without the jobs feature"
        );
        assert!(
            app.notice.text.contains("Jobs are not available"),
            "the jobs refusal is one visible line: {}",
            app.notice.text
        );

        let staged = app.open_rewind(
            &mut service,
            &mut effects,
            crate::rewind::RewindMode::Staged,
        );
        assert!(
            staged
                .expect_err("staged rewind is refused")
                .to_string()
                .contains("rewind is unavailable"),
            "the rewind refusal names the missing feature"
        );
        assert!(!matches!(app.route, Route::Rewind(_)));

        let removal = app.open_rewind(
            &mut service,
            &mut effects,
            crate::rewind::RewindMode::RemoveTurns,
        );
        assert!(
            removal.is_err(),
            "turn removal is refused with neither feature"
        );
        assert!(!matches!(app.route, Route::Rewind(_)));
        assert!(effects.is_empty(), "a hidden panel dispatches nothing");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn wire_and_picker_follow_the_target_policy_not_the_visible_default() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut app = opened_fake_app(&mut service, session.clone()).await;
        let reported = super::operations::target_prompt_policy(&service, &session);
        assert_eq!(
            reported.mention_dialect,
            harness_api::MentionDialect::OpenCodeUri,
            "the fake OpenCode server reports the URI dialect: {reported:?}"
        );
        assert_eq!(
            reported.rewind_model,
            harness_api::RewindModel::StagedFiles,
            "the fake OpenCode server reports staged-files rewind: {reported:?}"
        );

        // The visible snapshot now reports the fail-closed default
        // policy, while the target session's server still reports
        // its OpenCode policy through the coordinator. Help reads
        // the visible snapshot; dispatch and the rewind picker read
        // the target session. This fixture runs no plain-text
        // harness: it pins that split.
        let mut plain: runtime::ServerSnapshot =
            (**app.snapshot.as_ref().expect("visible snapshot")).clone();
        plain.prompt_policy = harness_api::PromptPolicy::default();
        app.snapshot = Some(Arc::new(plain));
        assert_eq!(
            app.visible_rewind_model(),
            harness_api::RewindModel::None,
            "the visible snapshot reports no rewind model"
        );
        let (commands, _) = app.help_unavailable();
        assert!(
            commands.contains(&"rewind"),
            "staged rewind stays hidden without a staged model: {commands:?}"
        );
        assert!(
            commands.contains(&"revert"),
            "turn removal stays hidden without the history-revert model: {commands:?}"
        );

        // The picker follows the target session's reported staged
        // model, so it opens even though the visible snapshot hid
        // the command in help.
        assert_eq!(
            super::operations::target_rewind_model(&service, &session),
            harness_api::RewindModel::StagedFiles,
            "the target harness reports staged-files rewind"
        );
        let mut effects = JoinSet::new();
        app.open_rewind(
            &mut service,
            &mut effects,
            crate::rewind::RewindMode::Staged,
        )
        .expect("the target policy opens staged rewind");
        assert!(matches!(app.route, Route::Rewind(_)));
        let preview = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("preview settles")
            .expect("preview effect")
            .expect("preview task");
        app.complete(&mut service, preview).await;
        app.close_overlay();

        submit_text(
            &mut app,
            &mut service,
            &mut effects,
            "look at @src/main.rs please",
        )
        .await;
        let sent = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("prompt settles")
            .expect("prompt effect")
            .expect("prompt task");
        app.complete(&mut service, sent).await;
        {
            let state = fake.state();
            let state = state.lock().await;
            assert_eq!(state.admitted_prompts.len(), 1, "one prompt admitted");
            assert_eq!(
                state.admitted_prompts[0]["payload"]["text"], "look at @src/main.rs please",
                "the typed text reaches the harness"
            );
            let admitted = state.admitted_prompts[0].to_string();
            assert!(
                admitted.contains("file://"),
                "the target session's OpenCode dialect builds the URI even though the visible snapshot reports the default: {admitted}"
            );
        }

        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn target_policy_resolves_the_target_server_not_the_visible_snapshot() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let ready = service
            .ready_snapshot(session.server())
            .await
            .expect("first fake session");
        let mut visible: runtime::ServerSnapshot = ready.as_ref().clone();
        visible.prompt_policy = harness_api::PromptPolicy::default();
        let mut app = App::new(None, None);
        app.session = Some(session.clone());
        app.snapshot = Some(Arc::new(visible));
        assert_eq!(
            app.visible_prompt_policy(),
            harness_api::PromptPolicy::default(),
            "the visible snapshot reports the default policy"
        );

        // A second fake server on the same service, carrying a
        // session on a different server than the visible one.
        let other_fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("second fake OpenCode");
        let other_server = ServerId::new();
        let other_session = SessionKey::new(
            other_server,
            SessionId::try_new("ses_long").expect("fixture ID"),
        );
        service
            .register_server(
                other_server,
                ServerEndpoint::parse(&other_fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("second fake endpoint"),
                None,
                Some(other_session.clone()),
                client_core::ServerLocality::Local,
            )
            .expect("register the second fake server");
        service
            .ready_snapshot(other_server)
            .await
            .expect("second fake session");

        let target = super::operations::target_prompt_policy(&service, &other_session);
        assert_eq!(
            target.mention_dialect,
            harness_api::MentionDialect::OpenCodeUri,
            "the target server's dialect wins over the visible default: {target:?}"
        );
        assert_eq!(
            target.rewind_model,
            harness_api::RewindModel::StagedFiles,
            "the target server's rewind model wins over the visible default: {target:?}"
        );

        // A target whose server was never registered fails closed.
        let unattached = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_long").expect("fixture ID"),
        );
        assert_eq!(
            super::operations::target_prompt_policy(&service, &unattached),
            harness_api::PromptPolicy::default(),
            "an unattached target reports the fail-closed default"
        );
        assert_eq!(
            super::operations::target_rewind_model(&service, &unattached),
            harness_api::RewindModel::None,
            "an unattached target reports no rewind model"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn supported_queue_and_jobs_panels_open() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.key == session)
                {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the conversation becomes active");

        app.open_queue();
        assert!(
            matches!(app.route, Route::Queue),
            "the inbox feature keeps the queue panel: {:?}",
            app.notice
        );
        app.close_overlay();

        app.open_jobs();
        assert!(
            matches!(app.route, Route::Jobs),
            "the jobs feature keeps the jobs panel: {:?}",
            app.notice
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_bare_effort_on_a_model_without_variants_opens_no_picker() {
        let mut config = FakeConfig::long(1);
        config.models = vec![serde_json::json!({
            "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
            "type": "chat", "enabled": true, "variants": []
        })];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.key == session)
                {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the conversation becomes active");
        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/effort").await;
        assert!(
            matches!(app.route, Route::Conversation),
            "no variant picker opens for a model with no variants"
        );
        assert!(
            app.notice.text.contains("no variants"),
            "the refusal is one visible line: {}",
            app.notice.text
        );
        assert!(effects.is_empty(), "nothing was dispatched");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn queue_shown_covers_the_local_authority_branch() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        let ready = service
            .ready_snapshot(session.server())
            .await
            .expect("ready fake session");
        let record: storage_redb::QueueRecord = serde_json::from_value(serde_json::json!({
            "revision": 3,
            "paused": null,
            "entries": [
                {"id": 1, "revision": 1, "state": "Queued",
                 "text": "held", "files": []},
            ]
        }))
        .expect("queue record");
        let local = crate::queues::QueueProjection::local(&record, None);
        let server = crate::queues::QueueProjection::server(&[]);

        let mut unsupported = (*ready).clone();
        unsupported.capabilities = runtime::Capabilities::default();
        assert!(
            App::queue_shown(&unsupported, &local),
            "a published durable local queue stays visible with no inbox feature"
        );
        assert!(
            !App::queue_shown(&unsupported, &server),
            "the server projection stays hidden without the inbox feature"
        );
        assert!(
            App::queue_shown(&ready, &server),
            "the server projection shows under the inbox feature"
        );
        assert!(
            App::queue_shown(&ready, &local),
            "the local projection shows under the inbox feature too"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn turn_removal_opens_only_under_history_revert() {
        use runtime::Capability;

        use super::operations::remove_turns_refusal;

        assert_eq!(
            remove_turns_refusal(Capability::Ready),
            None,
            "a proven history-revert capability opens turn removal"
        );
        assert_eq!(
            remove_turns_refusal(Capability::Unproven),
            None,
            "an offered but unproven history revert still opens it"
        );
        assert_eq!(
            remove_turns_refusal(Capability::Unsupported),
            Some("/revert is not available on this server.")
        );
        assert_eq!(
            remove_turns_refusal(Capability::Offline),
            Some("/revert is not available on this server.")
        );
    }

    #[tokio::test]
    async fn help_unavailable_names_the_hidden_surface() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        let hidden = app_without_capabilities(&service, session.clone()).await;
        let (commands, keys) = hidden.help_unavailable();
        assert_eq!(
            commands,
            [
                "queue", "rewind", "revert", "compact", "fork", "rename", "diff", "agent", "model",
                "effort"
            ],
            "{commands:?}"
        );
        assert_eq!(
            keys,
            [
                "F9",
                "F11",
                "Shift+Tab",
                "Alt+P",
                "F12",
                "Alt+E",
                "Shift+F12",
                "F4",
                "!<command>"
            ],
            "{keys:?}"
        );
        let rows = crate::help::rows(
            &[],
            &crate::help::Unavailable {
                commands: &commands,
                keys: &keys,
            },
        );
        assert!(
            rows.iter().any(|(label, description)| label == "!<command>"
                && description == "Unavailable on this harness"),
            "the shell row carries its reason instead of advertising: {rows:?}"
        );
        assert!(
            !rows.iter().any(|(label, description)| label == "!<command>"
                && description.contains("through OpenCode")),
            "no advertised shell row survives: {rows:?}"
        );

        let ready = service
            .ready_snapshot(session.server())
            .await
            .expect("ready fake session");
        let mut shown = App::new(None, None);
        shown.session = Some(session);
        shown.snapshot = Some(ready);
        let (commands, keys) = shown.help_unavailable();
        assert_eq!(
            commands, ["revert"],
            "fake OpenCode offers rewind but not history revert, so only /revert stays hidden: {commands:?}"
        );
        assert!(
            !keys.contains(&"F12"),
            "supported keys stay listed: {keys:?}"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    /// Opens the fixture conversation on the fake server, whose
    /// advertised capabilities the supported-state halves assert on.
    async fn opened_fake_app(service: &mut ClientService, session: SessionKey) -> App {
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.key == session)
                {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the conversation becomes active");
        app
    }

    #[tokio::test]
    async fn unsupported_diff_background_and_compaction_stay_hidden() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut hidden = app_without_capabilities(&service, session.clone()).await;
        let mut effects = JoinSet::new();

        let diff = hidden.request_changes(&service, &mut effects, None);
        assert!(
            diff.expect_err("unsupported diff is refused")
                .to_string()
                .contains("unavailable on this harness"),
            "the diff refusal names the missing feature"
        );
        assert!(!hidden.changes_open, "no changes panel opens");
        assert!(effects.is_empty(), "a hidden diff dispatches nothing");

        hidden
            .background_tools(&service, &mut effects)
            .expect("background refusal is a notice, not an error");
        assert!(
            hidden
                .notice
                .text
                .contains("Background tools are not available"),
            "the background refusal is one visible line: {}",
            hidden.notice.text
        );
        assert!(
            effects.is_empty(),
            "a hidden background request sends nothing"
        );

        let compaction = hidden.request_compaction(&mut service, &mut effects, &session, 0);
        assert!(
            compaction
                .expect_err("unsupported compaction is refused")
                .to_string()
                .contains("compaction is unavailable"),
            "the compaction refusal names the missing feature"
        );
        assert!(effects.is_empty(), "a hidden compaction dispatches nothing");

        let mut shown = opened_fake_app(&mut service, session.clone()).await;
        shown
            .request_changes(&service, &mut effects, None)
            .expect("the diff feature keeps the changes panel");
        assert!(shown.changes_open, "the changes panel opens when supported");
        assert!(!effects.is_empty(), "a supported diff dispatches its read");

        shown
            .background_tools(&service, &mut effects)
            .expect("supported background tools dispatch");
        shown
            .request_compaction(&mut service, &mut effects, &session, 0)
            .expect("the compaction feature keeps /compact working");
        assert!(
            shown.notice.text.contains("Requesting compaction"),
            "supported compaction announces itself: {}",
            shown.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn unsupported_fork_and_rename_stay_hidden() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut hidden = app_without_capabilities(&service, session.clone()).await;
        hidden.drafts.insert(
            session.clone(),
            Draft {
                editor: Editor::with_text("/fork".to_owned()),
                ..Draft::default()
            },
        );
        let mut effects = JoinSet::new();
        let fork = hidden.submit(&mut service, &mut effects, false).await;
        assert!(
            fork.expect_err("unsupported fork is refused")
                .to_string()
                .contains("fork is unavailable"),
            "the fork refusal names the missing feature"
        );
        assert!(effects.is_empty(), "a hidden fork dispatches nothing");

        hidden
            .drafts
            .get_mut(&session)
            .expect("draft")
            .editor
            .set_text("/rename New title".to_owned());
        let rename = hidden.submit(&mut service, &mut effects, false).await;
        assert!(
            rename
                .expect_err("unsupported rename is refused")
                .to_string()
                .contains("session editing is unavailable"),
            "the rename refusal names the missing feature"
        );
        assert!(effects.is_empty(), "a hidden rename dispatches nothing");

        let mut shown = opened_fake_app(&mut service, session.clone()).await;
        submit_text(&mut shown, &mut service, &mut effects, "/fork").await;
        assert!(
            !effects.is_empty(),
            "the fork feature keeps /fork dispatching"
        );
        submit_text(&mut shown, &mut service, &mut effects, "/rename New title").await;
        assert!(
            !effects.is_empty(),
            "session editing keeps /rename dispatching"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn unsupported_agent_and_model_cycling_stay_hidden() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut hidden = app_without_capabilities(&service, session.clone()).await;
        let mut effects = JoinSet::new();

        let agent = hidden.cycle_agent(&mut service, &mut effects, 1);
        assert!(
            agent
                .expect_err("unsupported agent cycling is refused")
                .to_string()
                .contains("does not offer agent selection"),
            "the agent cycle refusal names the missing feature"
        );
        assert!(
            effects.is_empty(),
            "a hidden agent cycle dispatches nothing"
        );

        hidden
            .cycle_effort(&mut service, 1)
            .expect("effort refusal is a notice, not an error");
        assert!(
            hidden
                .notice
                .text
                .contains("Model selection is not available"),
            "the effort cycle refusal is one visible line: {}",
            hidden.notice.text
        );
        hidden.open_effort().expect("effort refusal is a notice");
        assert!(
            hidden
                .notice
                .text
                .contains("Model selection is not available"),
            "the effort picker refusal is one visible line: {}",
            hidden.notice.text
        );
        assert!(
            !matches!(hidden.route, Route::Catalog(_)),
            "no picker opens without model selection"
        );
        assert!(
            !hidden.pending_models.contains_key(&session),
            "no model change is deferred"
        );

        let mut shown = opened_fake_app(&mut service, session.clone()).await;
        // Supported half: the gate must not refuse. On this fake the
        // agents catalog downstream of the gate has no next agent to
        // offer, so cycling fails with exactly that error and
        // dispatches nothing. Picker availability with a loaded
        // catalog is covered by the catalog popup tests.
        let agent_error = shown
            .cycle_agent(&mut service, &mut effects, 1)
            .expect_err("supported cycling reaches the downstream catalog");
        assert!(
            agent_error.to_string().contains("the next agent is unavailable"),
            "supported cycling passes the gate and fails only on the unavailable next agent: {agent_error}"
        );
        assert!(
            effects.is_empty(),
            "no agent switch is dispatched without a next agent"
        );
        shown.open_effort().expect("open the effort picker");
        assert!(
            !shown
                .notice
                .text
                .contains("Model selection is not available"),
            "the model feature keeps the effort surface: {}",
            shown.notice.text
        );
        shown
            .cycle_effort(&mut service, 1)
            .expect("supported effort cycling runs");
        assert!(
            !shown
                .notice
                .text
                .contains("Model selection is not available"),
            "supported cycling does not refuse: {}",
            shown.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn unsupported_requests_and_file_search_stay_hidden() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut hidden = app_without_capabilities(&service, session.clone()).await;
        hidden.open_requests();
        assert!(
            hidden.notice.text.contains("Requests are not available"),
            "the requests refusal is one visible line: {}",
            hidden.notice.text
        );
        assert!(
            !matches!(hidden.route, Route::Requests),
            "no request inbox opens without interactions"
        );

        hidden.drafts.insert(
            session.clone(),
            Draft {
                editor: Editor::with_text("see @sr".to_owned()),
                ..Draft::default()
            },
        );
        hidden.mention_files = (
            "sr".to_owned(),
            String::new(),
            vec![harness_api::FsEntry {
                path: "src/main.rs".to_owned(),
                kind: "file".to_owned(),
            }],
        );
        let items = hidden.completion_items();
        assert!(
            !items.iter().any(|item| item.label.contains("src/main.rs")),
            "a hidden file search shows no file rows: {items:?}"
        );
        assert!(
            !items
                .iter()
                .any(|item| item.label.contains("Searching files")),
            "a hidden file search shows no searching row: {items:?}"
        );
        let mut effects = JoinSet::new();
        hidden.request_mention_files(&service, &mut effects);
        assert!(
            effects.is_empty(),
            "a hidden file search dispatches no lookup"
        );

        let mut shown = opened_fake_app(&mut service, session.clone()).await;
        shown.open_requests();
        assert_eq!(
            shown.notice.text, "No request is waiting for input.",
            "the interactions feature keeps the empty-inbox notice"
        );
        shown.edit(&mut service, |editor| {
            editor.set_text("see @sr".to_owned());
            true
        });
        shown.mention_files = (
            "sr".to_owned(),
            String::new(),
            vec![harness_api::FsEntry {
                path: "src/main.rs".to_owned(),
                kind: "file".to_owned(),
            }],
        );
        let items = shown.completion_items();
        assert!(
            items.iter().any(|item| item.label.contains("src/main.rs")),
            "the file search feature keeps file rows: {items:?}"
        );
        shown.request_mention_files(&service, &mut effects);
        assert!(
            !effects.is_empty(),
            "a supported file search dispatches its lookup"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn unsupported_usage_limits_explain_without_dispatching() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        let mut hidden = app_without_capabilities(&service, session.clone()).await;
        let mut effects = JoinSet::new();
        hidden
            .open_usage(&service, &mut effects)
            .expect("the usage panel still opens for local token figures");
        assert!(matches!(hidden.route, Route::Usage));
        match hidden.usage_limits_now() {
            Some(Err(reason)) => assert!(
                reason.contains("does not support"),
                "the limits line names the missing feature: {reason}"
            ),
            other => panic!("expected the unavailable limits line, got {other:?}"),
        }
        assert!(
            effects.is_empty(),
            "a hidden limits read dispatches nothing"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn unsupported_new_session_catalogs_stay_hidden() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut hidden = app_without_capabilities(&service, session.clone()).await;
        let ready = service
            .ready_snapshot(server)
            .await
            .expect("ready fake session");
        let mut snapshot = (*ready).clone();
        snapshot.capabilities = runtime::Capabilities::default();
        hidden.new_snapshot = Some(Arc::new(snapshot));
        hidden.home = Some((location.clone(), server));

        let model = hidden.open_new_catalog(crate::catalog::CatalogKind::Model);
        assert!(
            model
                .expect_err("an unsupported new-session model picker is refused")
                .to_string()
                .contains("does not offer model selection"),
            "the new-session refusal names the missing feature"
        );
        let agent = hidden.open_new_catalog(crate::catalog::CatalogKind::Agent);
        assert!(
            agent
                .expect_err("an unsupported new-session agent picker is refused")
                .to_string()
                .contains("does not offer agent selection"),
            "the new-session refusal names the missing feature"
        );
        let cycle = hidden.cycle_new_agent(1);
        assert!(
            cycle
                .expect_err("unsupported new-session agent cycling is refused")
                .to_string()
                .contains("does not offer agent selection"),
            "the new-session cycle refusal names the missing feature"
        );
        assert!(
            !matches!(hidden.route, Route::Catalog(_)),
            "no new-session picker opens without its feature"
        );

        let mut shown = opened_fake_app(&mut service, session.clone()).await;
        shown.new_snapshot = shown.snapshot.clone();
        shown.home = Some((location, server));
        shown
            .open_new_catalog(crate::catalog::CatalogKind::Model)
            .expect("the model feature keeps the new-session picker");
        assert!(
            matches!(shown.route, Route::Catalog(_)),
            "the new-session model picker opens when supported"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    /// Opens the fixture conversation, then replaces the visible
    /// snapshot capabilities with unsupported-all. The service keeps
    /// the fake's own snapshot, which is exactly the split the queue
    /// action gate must refuse on.
    async fn open_app_without_visible_capabilities(
        service: &mut ClientService,
        session: SessionKey,
    ) -> App {
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.key == session)
                {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the conversation becomes active");
        let visible = app.snapshot.clone().expect("visible snapshot");
        let mut snapshot = (*visible).clone();
        snapshot.capabilities = runtime::Capabilities::default();
        app.snapshot = Some(Arc::new(snapshot));
        app
    }

    #[tokio::test]
    async fn hidden_queue_refuses_keys_steer_and_recall() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let mut app = open_app_without_visible_capabilities(&mut service, session).await;
        let mut effects = JoinSet::new();

        app.route = Route::Queue;
        app.queue_key(
            &mut service,
            &mut effects,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        )
        .expect("a hidden queue key is handled by refusal");
        assert!(
            matches!(app.route, Route::Conversation),
            "the hidden queue panel closes on its first key"
        );
        assert!(
            app.notice.text.contains("Queue is not available"),
            "the queue-key refusal is one visible line: {}",
            app.notice.text
        );
        assert!(effects.is_empty(), "the hidden queue dispatches nothing");

        assert!(
            !app.steer_next_queued(&mut service, &mut effects)
                .expect("steer refusal is not an error"),
            "steer falls back when the queue is hidden"
        );
        assert!(
            !app.recall_newest_queued(&mut service, &mut effects)
                .expect("recall refusal is not an error"),
            "recall falls back to history when the queue is hidden"
        );
        assert!(effects.is_empty(), "steer and recall dispatch nothing");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn cycle_effort_refuses_a_model_without_variants() {
        let mut config = FakeConfig::long(1);
        config.models = vec![serde_json::json!({
            "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
            "type": "chat", "enabled": true, "variants": []
        })];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.key == session)
                {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the conversation becomes active");
        app.cycle_effort(&mut service, 1)
            .expect("effort cycling refusal is a notice, not an error");
        assert!(
            app.notice.text.contains("This model has no variants."),
            "the cycle refusal names the missing variants: {}",
            app.notice.text
        );
        assert!(
            !app.pending_models.contains_key(&session),
            "no model change is deferred"
        );
        assert!(matches!(app.route, Route::Conversation));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[test]
    fn the_throbber_holds_a_named_activity_through_short_gaps() {
        use margarita_ui::throbber::Activity;

        let mut app = super::App::new(None, None);
        assert_eq!(app.steady_activity(None), None);
        // Naming a real activity is immediate.
        assert_eq!(
            app.steady_activity(Some(Activity::Shell)),
            Some(Activity::Shell)
        );
        // The gap between two shell calls keeps the shell status.
        assert_eq!(app.steady_activity(None), Some(Activity::Shell));
        assert_eq!(
            app.steady_activity(Some(Activity::Read)),
            Some(Activity::Shell)
        );
        // After the hold it follows the agent again.
        if let Some(held) = app.held_activity.as_mut() {
            held.since -= super::ACTIVITY_HOLD;
        }
        assert_eq!(
            app.steady_activity(Some(Activity::Read)),
            Some(Activity::Read)
        );
    }

    #[tokio::test]
    async fn model_default_pins_and_clears_the_confirmed_model() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let mut effects = JoinSet::new();
        let key = crate::model_defaults::key(
            crate::model_defaults::DefaultScope::Project,
            server,
            "/srv/long",
        );

        submit_text(
            &mut app,
            &mut service,
            &mut effects,
            "/model default set project",
        )
        .await;
        assert!(
            app.notice.text.contains("Pinned"),
            "set notice: {:?}",
            app.notice
        );
        let stored = service
            .storage()
            .read_preference(key.clone())
            .await
            .expect("read stored pin");
        let pinned = crate::model_defaults::decode(stored.as_deref()).expect("stored pin");
        assert_eq!(
            pinned.model.expect("pinned model").id,
            "claude-sonnet",
            "the open session's confirmed model is pinned"
        );

        submit_text(&mut app, &mut service, &mut effects, "/model default show").await;
        assert!(
            app.notice.text.contains("project anthropic/claude-sonnet"),
            "show notice: {:?}",
            app.notice
        );

        submit_text(
            &mut app,
            &mut service,
            &mut effects,
            "/model default clear project",
        )
        .await;
        assert!(
            app.notice.text.contains("Cleared"),
            "clear notice: {:?}",
            app.notice
        );
        let stored = service
            .storage()
            .read_preference(key)
            .await
            .expect("read cleared pin");
        assert!(
            crate::model_defaults::decode(stored.as_deref()).is_none(),
            "a clear is stored as a tombstone, not a missing write"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_bare_effort_opens_the_existing_picker_on_the_current_model() {
        let mut config = FakeConfig::long(1);
        config.models = vec![serde_json::json!({
            "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
            "type": "chat", "enabled": true, "variants": [{"id": "high"}, {"id": "low"}]
        })];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.active.as_ref())
                    .is_some_and(|active| active.key == session)
                {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the conversation becomes active");
        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/effort").await;
        assert!(
            matches!(&app.route, Route::Catalog(picker) if matches!(
                picker.scope(),
                crate::catalog::PickerScope::Session(key) if key == &session
            )),
            "a bare effort reuses the bounded model picker"
        );
        assert!(effects.is_empty());
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn confirmed_models_are_remembered_per_server() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, service, session) = connect_fake(&fake);
        let server = session.server();
        let app = App::new(None, Some(service.storage()));
        let first = harness_api::ModelRef {
            id: "claude-sonnet".to_owned(),
            provider_id: "anthropic".to_owned(),
            variant: Some("high".to_owned()),
        };
        let second = harness_api::ModelRef {
            id: "deepseek-4.1".to_owned(),
            provider_id: "opencode".to_owned(),
            variant: None,
        };
        app.remember_model(server, first.clone()).await;
        app.remember_model(server, second.clone()).await;
        let stored = service
            .storage()
            .read_preference(client_core::model_choice::RECENT_MODELS_KEY.to_owned())
            .await
            .expect("read recent models")
            .expect("recent models were written");
        let recents =
            client_core::model_choice::RecentModels::decode(&stored).expect("stored recent models");
        let available: Vec<_> = recents.for_server(server).cloned().collect();
        assert_eq!(available.first(), Some(&second), "newest choice is first");
        assert!(
            available.contains(&first),
            "the earlier choice is retained: {available:?}"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn a_project_pin_outranks_inheritance_and_the_server_default() {
        let mut config = FakeConfig::long(1);
        config.models = vec![
            serde_json::json!({
                "providerID": "anthropic", "modelID": "claude-sonnet",
                "name": "Claude Sonnet", "enabled": true,
                "variants": [{"id": "high"}, {"id": "low"}]
            }),
            serde_json::json!({
                "providerID": "opencode-go", "modelID": "deepseek-v4.1-flash",
                "name": "DeepSeek V4.1 Flash", "enabled": true, "variants": []
            }),
        ];
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let location = LocationKey::try_new("/srv/long").expect("fixture directory");
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        service
            .load_catalogs(server, location.clone())
            .await
            .expect("load fixture catalogs");
        let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = service.snapshot(server).expect("server snapshot");
                if snapshot
                    .catalog_for_location(&location)
                    .and_then(|catalog| catalog.models.loaded())
                    .is_some_and(|models| !models.is_empty())
                {
                    break snapshot;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the fixture model catalog is loaded");
        let mut app = App::new(None, Some(service.storage()));
        app.new_snapshot = Some(snapshot.clone());
        app.new_choice_target = Some((location.clone(), server));
        let inherited = harness_api::ModelRef {
            id: "claude-sonnet".to_owned(),
            provider_id: "anthropic".to_owned(),
            variant: Some("low".to_owned()),
        };
        app.new_choice.model = Some(inherited.clone());
        app.new_choice.model_source = super::NewModelSource::Inherited;
        app.new_choice.seeded = true;
        let pinned = harness_api::ModelRef {
            id: "claude-sonnet".to_owned(),
            provider_id: "anthropic".to_owned(),
            variant: Some("high".to_owned()),
        };
        let server_default = harness_api::ModelRef {
            id: "deepseek-v4.1-flash".to_owned(),
            provider_id: "opencode-go".to_owned(),
            variant: None,
        };
        let scope = super::NewLocationRead {
            server,
            location: location.clone(),
            epoch: snapshot.epoch,
        };
        let preference = |model: harness_api::ModelRef| client_core::SessionPreference {
            model: Some(model),
            agent: None,
        };
        app.complete(
            &mut service,
            super::Completion::NewLocationRead {
                scope: scope.clone(),
                result: Ok(super::NewLocationDefaults {
                    server_default: Some(server_default.clone()),
                    project_pin: Some(preference(pinned.clone())),
                    application_pin: None,
                }),
            },
        )
        .await;
        assert_eq!(
            app.new_choice.model,
            Some(pinned),
            "the project pin outranks an inherited model"
        );
        assert_eq!(app.new_choice.model_source, super::NewModelSource::Pin);

        app.complete(
            &mut service,
            super::Completion::NewLocationRead {
                scope,
                result: Ok(super::NewLocationDefaults {
                    server_default: Some(server_default.clone()),
                    project_pin: None,
                    application_pin: None,
                }),
            },
        )
        .await;
        assert_eq!(
            app.new_choice.model,
            Some(server_default),
            "a read with no pin falls back to the server default"
        );
        assert_eq!(
            app.new_choice.model_source,
            super::NewModelSource::ServerDefault
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn diff_turn_uses_the_newest_user_message_boundary() {
        let mut config = FakeConfig::long(4);
        let mut turn = config.sessions[0].clone();
        turn["id"] = serde_json::json!("ses_long");
        config.diffs.insert(
            "ses_long:msg_user_3".to_owned(),
            vec![serde_json::json!({
                "file": "turn-only.rs", "additions": 1, "deletions": 0,
                "patch": "--- a/turn-only.rs\n+++ b/turn-only.rs\n"
            })],
        );
        config.diffs.insert(
            "ses_long".to_owned(),
            vec![serde_json::json!({
                "file": "whole-session.rs", "additions": 1, "deletions": 0,
                "patch": "--- a/whole-session.rs\n+++ b/whole-session.rs\n"
            })],
        );
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.newest_user_message().is_some() {
                    break;
                }
                updates.recv().await.expect("next fake snapshot");
            }
        })
        .await
        .expect("the newest user message loads");
        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/diff turn").await;
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("diff request settles")
            .expect("diff effect")
            .expect("diff task");
        app.complete(&mut service, completion).await;
        assert!(app.changes_open);
        assert_eq!(
            app.changes.files().first().map(|file| file.file.as_str()),
            Some("turn-only.rs"),
            "the request names the newest user message, not the whole session"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn diff_working_and_all_dispatch_as_server_commands() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        open_loaded_idle(&fake, &mut app, &mut service, server).await;

        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/diff working").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        submit_text(&mut app, &mut service, &mut effects, "/diff all").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        submit_text(&mut app, &mut service, &mut effects, "/diff session").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty());
        let runs: Vec<(&str, &str)> = state
            .command_runs
            .iter()
            .filter_map(|run| {
                Some((
                    run["name"].as_str()?,
                    run["text"].as_str().unwrap_or_default(),
                ))
            })
            .collect();
        assert_eq!(
            runs,
            [("diff", "working"), ("diff", "all")],
            "working and all dispatch once each; the unknown scope runs nothing"
        );
        drop(state);
        assert!(
            app.notice.text.contains("/diff [turn|working|all]"),
            "the unknown scope shows the usage line: {}",
            app.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn compact_with_arguments_dispatches_once_and_malformed_ones_do_not() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        open_loaded_idle(&fake, &mut app, &mut service, server).await;

        let mut effects = JoinSet::new();
        submit_text(
            &mut app,
            &mut service,
            &mut effects,
            "/compact --from 3 focus on the parser",
        )
        .await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        assert!(
            !app.compaction_requests.contains(&session),
            "a settled /compact with arguments clears the session's compaction guard"
        );
        submit_text(&mut app, &mut service, &mut effects, "/compact --to").await;
        drain_effects(&mut app, &mut service, &mut effects).await;
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty());
        let runs: Vec<(&str, &str)> = state
            .command_runs
            .iter()
            .filter_map(|run| {
                Some((
                    run["name"].as_str()?,
                    run["text"].as_str().unwrap_or_default(),
                ))
            })
            .collect();
        assert_eq!(
            runs,
            [("compact", "--from 3 focus on the parser")],
            "the valid arguments dispatch once; the malformed bound runs nothing"
        );
        drop(state);
        assert!(
            app.notice.text.contains("/compact [--from <seq>]"),
            "the malformed bound shows the usage line: {}",
            app.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn children_switches_to_the_only_child_and_parent_returns() {
        let mut config = FakeConfig::long(1);
        let mut child = config.sessions[0].clone();
        child["id"] = serde_json::json!("ses_kid");
        child["parentID"] = serde_json::json!("ses_long");
        child["title"] = serde_json::json!("Kid session");
        config.sessions.push(child);
        config.messages.insert("ses_kid".to_owned(), Vec::new());
        let fake = FakeServer::start(config).await.expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, session.clone())
            .await
            .expect("open the parent");
        let kid = SessionKey::new(
            server,
            SessionId::try_new("ses_kid").expect("child session"),
        );

        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/children").await;
        assert_eq!(
            app.session,
            Some(kid.clone()),
            "/children opens the only child"
        );
        assert!(app.parent.is_some(), "the parent is kept for the return");
        submit_text(&mut app, &mut service, &mut effects, "/parent").await;
        assert_eq!(app.session, Some(session.clone()), "/parent returns");
        submit_text(&mut app, &mut service, &mut effects, "/parent").await;
        assert!(
            app.notice.text.contains("no parent"),
            "a second /parent says so plainly: {}",
            app.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn attach_by_unique_prefix_ambiguous_prefix_and_info() {
        let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let parent = SessionKey::new(
            server,
            SessionId::try_new("ses_accept").expect("parent session"),
        );
        let mut app = App::new(None, Some(service.storage()));
        app.open(&mut service, parent.clone())
            .await
            .expect("open the parent");

        let mut effects = JoinSet::new();
        submit_text(&mut app, &mut service, &mut effects, "/info").await;
        for fact in [
            "ses_accept",
            "Fix the CI cache",
            "anthropic/claude-sonnet",
            "build",
            "/home/terezi/workdir/acceptance",
        ] {
            assert!(
                app.notice.text.contains(fact),
                "/info names {fact}: {}",
                app.notice.text
            );
        }
        submit_text(&mut app, &mut service, &mut effects, "/children").await;
        assert_eq!(
            app.session,
            Some(parent.clone()),
            "two children are named, not guessed between"
        );
        assert!(
            app.notice.text.contains("ses_child_running")
                && app.notice.text.contains("ses_child_idle"),
            "the children notice names both: {}",
            app.notice.text
        );
        submit_text(&mut app, &mut service, &mut effects, "/attach ses_child_").await;
        assert_eq!(
            app.session,
            Some(parent.clone()),
            "an ambiguous prefix moves nothing"
        );
        assert!(
            app.notice.text.contains("ambiguous")
                && app.notice.text.contains("ses_child_running")
                && app.notice.text.contains("ses_child_idle"),
            "the ambiguity error lists the matches: {}",
            app.notice.text
        );
        submit_text(
            &mut app,
            &mut service,
            &mut effects,
            "/attach ses_child_idle",
        )
        .await;
        let idle = SessionKey::new(
            server,
            SessionId::try_new("ses_child_idle").expect("idle child"),
        );
        assert_eq!(
            app.session,
            Some(idle),
            "a unique prefix resumes that session"
        );
        submit_text(&mut app, &mut service, &mut effects, "/attach ses_nope").await;
        assert!(
            app.notice.text.contains("No session matches"),
            "an unknown prefix says so: {}",
            app.notice.text
        );
        service.shutdown().await.expect("shut down fixture client");
    }
    #[test]
    fn wheel_rows_scroll_toward_older_and_newer_content() {
        assert_eq!(wheel_rows(MouseEventKind::ScrollUp), Some(3));
        assert_eq!(wheel_rows(MouseEventKind::ScrollDown), Some(-3));
        assert_eq!(wheel_rows(MouseEventKind::Down(MouseButton::Left)), None);
    }

    #[test]
    fn focus_events_and_draft_deadlines_stay_out_of_the_visual_wakeup() {
        assert!(event_needs_draw(&crossterm::event::Event::FocusGained));
        assert!(!event_needs_draw(&crossterm::event::Event::FocusLost));
        let mut app = App::new(None, None);
        app.route = Route::Conversation;
        app.activity_started = Some(Instant::now());
        assert!(app.activity_redraw().is_some());
        assert!(app.next_wakeup().is_some());
        app.focused = false;
        assert!(
            app.activity_redraw().is_none(),
            "an unfocused window spends no frames on the spinner"
        );
        let due = Instant::now() + Duration::from_secs(60);
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_focus").expect("session id"),
        );
        app.draft_saves.insert(session, due);
        assert_eq!(app.next_draft_deadline(), Some(due));
        assert!(
            app.next_wakeup().is_none(),
            "a draft deadline alone never forces a repaint"
        );
    }

    #[tokio::test]
    async fn refresh_flags_only_painted_changes_and_drops_the_selection() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        let mut updates = service.subscribe();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                app.refresh(&mut service, server).await;
                if app.snapshot.is_some() {
                    break;
                }
                updates.recv().await.expect("fixture snapshot");
            }
        })
        .await
        .expect("fixture snapshot loads");
        let begin = ratatui::layout::Position::new(0, 0);
        app.refresh_dirty = false;
        app.selection = Some(crate::selection::Selection::begin(begin));
        app.refresh(&mut service, server).await;
        assert!(
            !app.refresh_dirty,
            "an unchanged snapshot must not flag a repaint"
        );
        assert!(
            app.selection.is_some(),
            "an unchanged refresh keeps the selection"
        );
        let mut changed: runtime::ServerSnapshot =
            (**app.snapshot.as_ref().expect("loaded snapshot")).clone();
        changed.transcript_revision = changed.transcript_revision.saturating_add(1);
        app.snapshot = Some(Arc::new(changed));
        app.refresh(&mut service, server).await;
        assert!(
            app.refresh_dirty,
            "a painted-relevant change flags the repaint"
        );
        assert!(
            app.selection.is_none(),
            "a painted change drops the stale selection"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test]
    async fn wheel_scroll_and_completed_copy_clear_the_selection() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode");
        let (_state, mut service, session) = connect_fake(&fake);
        let server = session.server();
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
        let mut app = App::new(None, None);
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        let mut effects = JoinSet::new();
        app.transcript_area = ratatui::layout::Rect::new(0, 0, 80, 20);
        let begin = ratatui::layout::Position::new(0, 0);
        app.selection = Some(crate::selection::Selection::begin(begin));
        let wheel = crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(&mut service, &mut effects, wheel).await;
        assert!(app.selection.is_none(), "scrolling drops the selection");
        // A completed copy (even an unavailable clipboard) clears too.
        let mut buffer = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 80, 25));
        buffer.set_string(0, 0, "hello world", ratatui::style::Style::default());
        app.last_frame = Some(buffer);
        let mut selection = crate::selection::Selection::begin(begin);
        selection.drag(ratatui::layout::Position::new(5, 0));
        assert!(selection.dragged());
        app.selection = Some(selection);
        let release = crossterm::event::MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 5,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(&mut service, &mut effects, release).await;
        assert!(
            app.selection.is_none(),
            "a completed copy drops the selection"
        );
        service.shutdown().await.expect("shut down fixture client");
    }
}
