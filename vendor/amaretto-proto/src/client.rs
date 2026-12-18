//! Client <-> daemon message catalogue (task I-05).
//!
//! Bodies are typed structs named after their frame type
//! (`SessionCreateReq`, `SessionCreateRes`, ...). Dispatch is on the
//! envelope's `t` with a `match`, then `serde_json::from_value` —
//! never untagged enums. JSON field names are `snake_case`.
//!
//! Client -> daemon requests: `hello`, `session.list`,
//! `session.create`, `session.attach`, `session.detach`,
//! `session.input`, `session.steer`, `session.command`,
//! `session.respond`, `session.interrupt`, `session.queue.list`,
//! `session.queue.cancel`, `daemon.status`,
//! `daemon.shutdown`, `session.goal.get`, `session.goal.set`,
//! `session.goal.pause`, `session.goal.resume`, `session.goal.clear`,
//! `session.mcp.list`, `session.diff`,
//! `session.checkpoints.list`, `session.checkpoint.rewind`,
//! `session.rename`, `session.archive`, `session.unarchive`,
//! `session.delete` (session editing).
//! Daemon -> client notifications: `event`, `live`, `prompt`,
//! `prompt.resolved`, `state`, `status`, `commands`, `notice`,
//! `view`, `session.switch`.

use crate::core::{ImageInfo, WaitSpec, WorktreeInfo};
use crate::events::{Event, NoticeLevel, PromptChoice};
use crate::live::{LiveFrame, LiveState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// `hello` request frame type. Must be the first frame on a connection.
pub const HELLO: &str = "hello";
/// `session.list` request frame type.
pub const SESSION_LIST: &str = "session.list";
/// `session.create` request frame type.
pub const SESSION_CREATE: &str = "session.create";
/// `session.attach` request frame type.
pub const SESSION_ATTACH: &str = "session.attach";
/// Reads one page of a session's history, newest-first by cursor. See
/// [`SessionHistoryReq`].
pub const SESSION_HISTORY: &str = "session.history";
/// `session.detach` request frame type.
pub const SESSION_DETACH: &str = "session.detach";
/// `session.input` request frame type.
pub const SESSION_INPUT: &str = "session.input";
/// `session.steer` request frame type (CT-06).
pub const SESSION_STEER: &str = "session.steer";
/// `session.fork` request frame type (CT-03).
pub const SESSION_FORK: &str = "session.fork";
/// `session.command` request frame type.
pub const SESSION_COMMAND: &str = "session.command";
/// `session.respond` request frame type.
pub const SESSION_RESPOND: &str = "session.respond";
/// `session.interrupt` request frame type.
pub const SESSION_INTERRUPT: &str = "session.interrupt";
/// `session.queue.list` request frame type.
pub const SESSION_QUEUE_LIST: &str = "session.queue.list";
/// `session.queue.cancel` request frame type.
pub const SESSION_QUEUE_CANCEL: &str = "session.queue.cancel";
/// `session.queue.update` request frame type.
pub const SESSION_QUEUE_UPDATE: &str = "session.queue.update";
/// `daemon.status` request frame type.
pub const DAEMON_STATUS: &str = "daemon.status";
/// `daemon.shutdown` request frame type.
pub const DAEMON_SHUTDOWN: &str = "daemon.shutdown";
/// `event` notification frame type.
pub const EVENT: &str = "event";
/// `live` notification frame type.
pub const LIVE: &str = "live";
/// `prompt` notification frame type.
pub const PROMPT: &str = "prompt";
/// `prompt.resolved` notification frame type.
pub const PROMPT_RESOLVED: &str = "prompt.resolved";
/// `state` notification frame type.
pub const STATE: &str = "state";
/// `status` notification frame type.
pub const STATUS: &str = "status";
/// `commands` notification frame type.
pub const COMMANDS: &str = "commands";
/// `notice` notification frame type.
pub const NOTICE: &str = "notice";
/// `view` notification frame type (CT-06).
pub const VIEW: &str = "view";
/// `session.switch` notification frame type (CT-06).
pub const SESSION_SWITCH: &str = "session.switch";
/// `session.goal.get` request frame type (structured goal access).
pub const SESSION_GOAL_GET: &str = "session.goal.get";
/// `session.goal.set` request frame type (structured goal access).
pub const SESSION_GOAL_SET: &str = "session.goal.set";
/// `session.goal.pause` request frame type (structured goal access).
pub const SESSION_GOAL_PAUSE: &str = "session.goal.pause";
/// `session.goal.resume` request frame type (structured goal access).
pub const SESSION_GOAL_RESUME: &str = "session.goal.resume";
/// `session.goal.clear` request frame type (structured goal access).
pub const SESSION_GOAL_CLEAR: &str = "session.goal.clear";
/// `session.mcp.list` request frame type (structured MCP access).
pub const SESSION_MCP_LIST: &str = "session.mcp.list";
/// `session.jobs.list` request frame type (jobs/shell repair).
pub const SESSION_JOBS_LIST: &str = "session.jobs.list";
/// `session.jobs.output` request frame type (jobs/shell repair).
pub const SESSION_JOBS_OUTPUT: &str = "session.jobs.output";
/// `session.jobs.kill` request frame type (jobs/shell repair).
pub const SESSION_JOBS_KILL: &str = "session.jobs.kill";
/// `session.jobs.detach` request frame type (jobs/shell repair).
pub const SESSION_JOBS_DETACH: &str = "session.jobs.detach";
/// `session.shell.run` request frame type (jobs/shell repair).
pub const SESSION_SHELL_RUN: &str = "session.shell.run";
/// `session.shell.kill` request frame type (jobs/shell repair).
pub const SESSION_SHELL_KILL: &str = "session.shell.kill";
/// `session.rename` request frame type (session editing).
pub const SESSION_RENAME: &str = "session.rename";
/// `session.archive` request frame type (session editing).
pub const SESSION_ARCHIVE: &str = "session.archive";
/// `session.unarchive` request frame type (session editing).
pub const SESSION_UNARCHIVE: &str = "session.unarchive";
/// `session.delete` request frame type (session editing).
pub const SESSION_DELETE: &str = "session.delete";
/// `session.changed` notification frame type (session editing): a rename,
/// archive, unarchive or delete by any client, sent to every connection.
pub const SESSION_CHANGED: &str = "session.changed";
/// `blob.begin` request frame type (chunked upload, CT-02/CT-03).
pub const BLOB_BEGIN: &str = "blob.begin";
/// `blob.append` request frame type (chunked upload, CT-02/CT-03).
pub const BLOB_APPEND: &str = "blob.append";
/// `blob.commit` request frame type (chunked upload, CT-02/CT-03).
pub const BLOB_COMMIT: &str = "blob.commit";
/// `blob.abort` request frame type (chunked upload, CT-02/CT-03).
pub const BLOB_ABORT: &str = "blob.abort";

/// Session metadata shared by list/create/attach replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// Session id (ULID, 26 characters).
    pub id: String,
    /// Canonical working directory the session is bound to.
    pub cwd: String,
    /// Optional human-readable title.
    pub title: Option<String>,
    /// Creation timestamp (RFC 3339 UTC, milliseconds).
    pub created_at: String,
    /// Last-update timestamp.
    pub updated_at: String,
    /// Current `provider/model` reference.
    pub model: String,
    /// Profile name.
    pub profile: String,
    /// Highest committed event seq (0 before any event).
    pub last_seq: i64,
    /// Parent session, for subagents (CT-03).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// `main` or `subagent` (CT-03).
    #[serde(default = "default_session_kind", skip_serializing_if = "is_main_kind")]
    pub kind: String,
    /// Human label, for children (CT-03).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Where this session was forked from, if it was (CT-03).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ForkedFrom>,
    /// Current agent definition name (CT-05), omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Git worktree assigned to this session (CT-05), omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeInfo>,
    /// Registered wait, while one is (CT-05), omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitSpec>,
    /// Archive timestamp (RFC 3339 UTC, milliseconds) for an
    /// archived session (session editing), omitted while the
    /// session is active. Archived sessions are hidden from
    /// `session.list` unless `include_archived` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
}

fn default_session_kind() -> String {
    "main".to_owned()
}

fn is_main_kind(kind: &str) -> bool {
    kind == "main"
}

/// The point a session was forked from (CT-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkedFrom {
    /// Source session id.
    pub sid: String,
    /// Event seq in the source session.
    pub seq: i64,
}

/// Whether a core process exists for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorePresence {
    /// No core process.
    #[serde(rename = "none")]
    NoCore,
    /// Core process is starting.
    Starting,
    /// Core process is ready.
    Ready,
    /// Core process exited.
    Exited,
}

impl fmt::Display for CorePresence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoCore => "none",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Exited => "exited",
        })
    }
}

/// What the session is currently doing, as last reported by the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    /// No turn running.
    Idle,
    /// A turn is running.
    Running,
    /// A turn is waiting for an approval answer.
    AwaitingApproval,
    /// A question prompt is pending (CT-02).
    AwaitingAnswer,
    /// The last turn ended waiting and the wait is still registered (CT-02).
    Waiting,
}

impl fmt::Display for TurnState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::AwaitingAnswer => "awaiting_answer",
            Self::Waiting => "waiting",
        })
    }
}

/// Core process and turn state of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    /// Core process state.
    pub core: CorePresence,
    /// Turn state.
    pub turn: TurnState,
}

/// Status produced by the core, cached and relayed by the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// Current provider name.
    pub provider: String,
    /// Current model id within the provider.
    pub model: String,
    /// Permission mode: one of `ask`, `auto`, `always` or
    /// `readonly` (CT-06). Kept a free string so a future mode
    /// does not break old clients.
    pub permission_mode: String,
    /// Estimated current context tokens.
    pub context_tokens: i64,
    /// Usable context limit (window minus output cap).
    pub context_limit: i64,
    /// Accumulated cost in USD, or `null` when any contributing
    /// model has no configured price.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// Total input tokens, all assistant messages.
    pub input_tokens_total: i64,
    /// Total output tokens, all assistant messages.
    pub output_tokens_total: i64,
    /// Counts of live background work (CT-08).
    #[serde(default, skip_serializing_if = "BackgroundCounts::is_empty")]
    pub background: BackgroundCounts,
    /// Cache usage of the last assistant message (CT-08).
    #[serde(default, skip_serializing_if = "CacheStats::is_zero")]
    pub cache: CacheStats,
    /// Token count that triggers auto-compaction (CT-08).
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub autocompact_at: i64,
    /// Provenance of the settings shown in `/status` (CT-08).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings_provenance: BTreeMap<String, String>,
    /// Current agent definition name (CT-06), omitted when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// Mode of operation: `build`, `plan` or `orchestrate`
    /// (CT-06), omitted when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub moo: String,
    /// Registered wait summary (CT-06), omitted when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<StatusWait>,
    /// Checkpoint state: `on`, `off` or `unavailable` (CT-06),
    /// omitted when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub checkpoints: String,
    /// Tool style: `script`, `legacy` or `both` (CT-06),
    /// omitted when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_style: String,
    /// Steering messages queued for the next step boundary
    /// (CT-06), omitted when zero.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub steer_queued: u64,
    /// Active model variant name (`provider/model#variant`),
    /// omitted when the base model is active or it is unknown to
    /// an older core (ws/variants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Model reference recorded by `session.model.set` or `/model`
    /// that the next user message applies, omitted when none is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_model: Option<String>,
    /// Agent switch target recorded by `session.agent.set` or `/agent`
    /// that the next user message applies, omitted when none is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_agent: Option<String>,
    /// Input and command messages deferred until the current
    /// turn ends, omitted when zero.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub deferred_queued: u64,
    /// One-line standing-goal summary (for example `goal (active,
    /// strikes 1/3): ...`), omitted when there is no goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Registered-wait summary inside `Status` (CT-06).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusWait {
    /// Wait id (`w-` followed by 16 lowercase hex characters).
    pub wait_id: String,
    /// Unix milliseconds deadline, or null for no deadline.
    #[serde(default)]
    pub deadline_ms: Option<i64>,
    /// Human-readable wait summary (for example `2 agents`).
    #[serde(default)]
    pub summary: String,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

/// Live background-work counts (CT-08).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundCounts {
    /// Running background shells.
    #[serde(default)]
    pub shells: u64,
    /// Running REPLs.
    #[serde(default)]
    pub repls: u64,
    /// Running child agents.
    #[serde(default)]
    pub agents: u64,
    /// MCP servers ready.
    #[serde(default)]
    pub mcp_ready: u64,
    /// MCP servers failed.
    #[serde(default)]
    pub mcp_failed: u64,
}

impl BackgroundCounts {
    /// True when every count is zero.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Cache usage of the last assistant message (CT-08).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStats {
    /// Cache-read input tokens.
    #[serde(default)]
    pub read_tokens_last: i64,
    /// Cache-creation input tokens.
    #[serde(default)]
    pub write_tokens_last: i64,
}

impl CacheStats {
    /// True when both values are zero.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

/// One slash command offered by the core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    /// Command name without the leading `/`.
    pub name: String,
    /// Argument hint (for example `[provider/model]`).
    #[serde(default)]
    pub args: String,
    /// Human-readable description.
    pub description: String,
    /// Hidden commands (for example `/__eval-requests`) are not
    /// listed in completion (CT-06); the default is omitted.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

/// Whether a prompt is an approval or a question (CT-02).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    /// Approval of a tool call (the default).
    #[default]
    Approval,
    /// A question put to the user (ask_user).
    Question,
}

impl PromptKind {
    /// True for the approval kind.
    #[must_use]
    pub fn is_approval(&self) -> bool {
        *self == Self::Approval
    }
}

/// An approval request awaiting a user answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    /// Prompt id (`p-` followed by 16 lowercase hex characters).
    pub prompt_id: String,
    /// Tool call awaiting approval.
    pub tool_call_id: String,
    /// Prompt title (for example `Run shell command?`).
    pub title: String,
    /// Prompt detail (usually the subject).
    pub detail: String,
    /// Available choices.
    pub choices: Vec<PromptChoice>,
    /// Approval (default) or question (CT-02).
    #[serde(default, skip_serializing_if = "PromptKind::is_approval")]
    pub kind: PromptKind,
    /// Question only: free-text answers are allowed (CT-02).
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_text: bool,
    /// Question only placeholder, at most 80 chars (CT-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_placeholder: Option<String>,
    /// Null means never times out; otherwise 1..86400 seconds (CT-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    /// Set by the daemon when relaying a child prompt (CT-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_child: Option<String>,
}

/// An empty request or reply body (`{}`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmptyBody {}

/// Body of a `hello` request. Must be the first frame on a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloReq {
    /// Client protocol version.
    pub protocol: u64,
    /// Client description (`amaretto/<version>`).
    pub client: String,
}

/// `result` of a `hello` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloRes {
    /// Daemon protocol version.
    pub protocol: u64,
    /// Daemon description (`amaretto-daemon/<version>`).
    pub daemon: String,
}

/// Body of a `session.list` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListReq {
    /// Exact cwd filter, or `null` for all sessions.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Maximum number of sessions, newest `updated_at` first.
    pub limit: u64,
    /// Only sessions whose parent is this sid (CT-03).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Include sessions of kind `subagent` (CT-03).
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_children: bool,
    /// Include archived sessions (session editing). Archived
    /// sessions carry `archived_at`; the default hides them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_archived: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Body of a `session.fork` request (CT-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionForkReq {
    /// Source session id.
    pub sid: String,
    /// Turn-boundary seq, or null for the last one.
    #[serde(default)]
    pub at_seq: Option<i64>,
}

/// `result` of a `session.fork` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionForkRes {
    /// The new session.
    pub session: SessionMeta,
}

/// `result` of a `session.list` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListRes {
    /// Matching sessions.
    pub sessions: Vec<SessionMeta>,
}

/// Body of a `session.create` request. `env` is never persisted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateReq {
    /// Absolute working directory.
    pub cwd: String,
    /// `provider/model`, or `null` for the configured default.
    #[serde(default)]
    pub model: Option<String>,
    /// Profile name, or `null` for `default`.
    #[serde(default)]
    pub profile: Option<String>,
    /// Client environment, in memory only (may contain secrets).
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// `result` of a `session.create` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateRes {
    /// The new session's metadata.
    pub session: SessionMeta,
}

/// Body of a `session.attach` request. `env` is never persisted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAttachReq {
    /// How many recent events to replay in the snapshot.
    pub replay_limit: u64,
    /// Client environment, in memory only.
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// Which way a `session.history` page reads from its cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryDirection {
    /// Events below the cursor. With no cursor this is the newest page.
    Older,
    /// Events above the cursor. With no cursor this is the oldest page.
    Newer,
}

/// Body of a `session.history` request: one page of a session's events
/// read outward from a cursor, mirroring OpenCode's order-and-cursor paging.
/// A page is at most `limit` events (the daemon clamps it) and fits the
/// reply size; anything cut for size or count says `has_more`, and the next
/// request continues from the page's edge, so no event is dropped silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHistoryReq {
    /// Direction of the page.
    pub direction: HistoryDirection,
    /// Seq of the last event already read on this side. `None` starts from
    /// the newest event (`Older`) or the first event (`Newer`).
    #[serde(default)]
    pub cursor: Option<i64>,
    /// Most events to return in this page.
    pub limit: u64,
}

/// `result` of a `session.history` request: one page, always ascending by seq.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionHistoryRes {
    /// The page's events in ascending seq order.
    pub events: Vec<Event>,
    /// Whether more events remain beyond this page in the requested direction.
    pub has_more: bool,
}

/// `result` of a `session.attach` request: the replay snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionAttachRes {
    /// Session metadata.
    pub session: SessionMeta,
    /// Last `replay_limit` events in seq order (possibly capped by
    /// size; see task D-08).
    pub events: Vec<Event>,
    /// Folded live state at attach time.
    pub live: LiveState,
    /// Pending approval prompt, if any.
    #[serde(default)]
    pub prompt: Option<Prompt>,
    /// Core and turn state.
    pub state: SessionState,
    /// Last reported status, if any.
    #[serde(default)]
    pub status: Option<Status>,
    /// Commands offered by the core.
    #[serde(default)]
    pub commands: Vec<CommandInfo>,
}

/// One committed attachment (CT-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Blob handle (`b-…`).
    pub handle: String,
    /// Media type the daemon stored.
    pub media_type: String,
    /// Original file name.
    pub name: String,
}

/// Body of a `session.input` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInputReq {
    /// User text. Must be non-empty after trimming.
    pub text: String,
    /// Committed attachments (CT-03), empty when absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
}

/// Body of a `session.steer` request (CT-06). Identical to
/// `session.input`; the daemon decides whether it is delivered
/// as a steer or as ordinary input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSteerReq {
    /// User text. Must be non-empty after trimming.
    pub text: String,
    /// Committed attachments, empty when absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
}

/// How a `session.steer` request was delivered (CT-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerDeliveredAs {
    /// Sent to the core as a `steer` notification.
    Steer,
    /// Sent to the core as an ordinary `input`.
    Input,
}

impl SteerDeliveredAs {
    /// True when delivered as a steer.
    #[must_use]
    pub fn is_steer(&self) -> bool {
        *self == Self::Steer
    }
}

/// `result` of a `session.steer` request (CT-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSteerRes {
    /// Whether the daemon delivered it as `steer` or `input`.
    pub delivered_as: SteerDeliveredAs,
}

/// Body of a `blob.begin` request (client -> daemon, CT-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobBeginReq {
    /// Total size in bytes (at most 32 MiB).
    pub size: u64,
    /// Declared media type.
    pub media_type: String,
    /// Original file name.
    pub name: String,
}

/// `result` of a `blob.begin` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobBeginRes {
    /// Upload id (`u-…`).
    pub upload_id: String,
}

/// Body of a `blob.append` request (client -> daemon, CT-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobAppendReq {
    /// Upload id.
    pub upload_id: String,
    /// Byte offset of this chunk.
    pub offset: u64,
    /// Base64 chunk (at most 4 MiB decoded).
    pub data: String,
}

/// `result` of a `blob.append`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobAppendRes {
    /// Bytes received so far.
    pub received: u64,
}

/// Body of a `blob.commit` request (client -> daemon, CT-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobCommitReq {
    /// Upload id.
    pub upload_id: String,
}

/// `result` of a `blob.commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobCommitRes {
    /// Blob handle.
    pub handle: String,
    /// Size in bytes.
    pub size: i64,
    /// Sniffed media type.
    pub media_type: String,
    /// Image dimensions, for images.
    #[serde(default)]
    pub image: Option<ImageInfo>,
}

/// Body of a `blob.abort` request (client -> daemon, CT-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobAbortReq {
    /// Upload id.
    pub upload_id: String,
}

/// Body of a `session.command` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCommandReq {
    /// Slash-command text, starting with `/`.
    pub text: String,
    /// `steer` to steer the command into the running turn; absent or
    /// `queue` to run it after the turn, as a queued input does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<QueueDelivery>,
}

/// Body of a `session.respond` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRespondReq {
    /// Prompt being answered.
    pub prompt_id: String,
    /// Chosen choice id (`approve_once`, ...).
    pub choice: String,
    /// Free text, non-null only with choice `__text` (CT-06);
    /// omitted when absent so Phase 2 bodies round-trip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// `result` of a `session.respond` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRespondRes {
    /// Whether this response was the accepted (first) one.
    pub accepted: bool,
}

/// One provider's key state in a `daemon.status` reply (task D-08).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    /// Provider name.
    pub name: String,
    /// Whether the provider's key resolved at snapshot time.
    pub auth_configured: bool,
}

/// One configured model's resolved settings in a `daemon.status`
/// reply (CCR-2, MC-01).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelStatus {
    /// `provider/model`.
    #[serde(rename = "ref")]
    pub model_ref: String,
    /// The resolved compaction trigger, tokens.
    #[serde(default)]
    pub autocompact_at_tokens: Option<u64>,
    /// Whether cache markers are emitted.
    pub prompt_caching: bool,
    /// The model accepts image blocks.
    pub vision: bool,
    /// The model accepts document blocks.
    pub pdf: bool,
    /// Variant names defined for this model, in sorted order
    /// (ws/variants); omitted when the model defines none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
}

/// `result` of a `daemon.status` request (task D-08).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatusRes {
    /// Daemon process id.
    pub pid: i64,
    /// Daemon version.
    pub version: String,
    /// Seconds since daemon start.
    pub uptime_s: u64,
    /// Connected clients.
    pub clients: u64,
    /// Running core processes.
    pub active_cores: u64,
    /// Config error text, when the loaded config is invalid.
    #[serde(default)]
    pub config_error: Option<String>,
    /// Per-provider key state.
    #[serde(default)]
    pub providers: Vec<ProviderStatus>,
    /// Chunked uploads in flight (DM-14).
    #[serde(default)]
    pub uploads_in_flight: u64,
    /// Running session-owned processes (DM-14).
    #[serde(default)]
    pub session_procs_running: u64,
    /// Running child sessions (DM-14).
    #[serde(default)]
    pub children_running: u64,
    /// Resolved settings for every configured model (CCR-2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelStatus>,
}

/// Body of an `event` notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventNotif {
    /// The committed event.
    pub event: Event,
}

/// Body of a `live` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveNotif {
    /// The live frame.
    pub live: LiveFrame,
}

/// Body of a `prompt` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptNotif {
    /// The approval prompt.
    pub prompt: Prompt,
    /// Session the prompt belongs to when it is forwarded from a child
    /// (CT-03); absent for the attached session's own prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    /// Parent session id when this is a child's prompt shown in the
    /// parent view (CT-03).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_parent: Option<String>,
}

/// Body of a `prompt.resolved` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptResolvedNotif {
    /// Prompt id that was resolved.
    pub prompt_id: String,
    /// Winning choice id, or `cancelled`.
    pub choice: String,
}

/// Body of a `state` notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateNotif {
    /// New session state.
    pub state: SessionState,
}

/// Body of a `status` notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusNotif {
    /// New status.
    pub status: Status,
}

/// Body of a `commands` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandsNotif {
    /// New command list.
    pub commands: Vec<CommandInfo>,
}

/// Body of a `notice` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeNotif {
    /// Severity.
    pub level: NoticeLevel,
    /// Message text.
    pub text: String,
}

/// Body of a `view` notification (CT-06). The envelope `sid` is
/// the session the view came from. Mirrors `core::ViewNotif`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewFrame {
    /// "diff" (git-style unified diff) or "text" (plain text).
    pub kind: String,
    /// View title.
    pub title: String,
    /// View body, at most 2 MiB (the core truncates).
    pub body: String,
    /// Free-form metadata, for example files for a diff.
    #[serde(default)]
    pub meta: Value,
}

/// Body of a `session.switch` notification (CT-06). A client
/// attached to `from_sid` attaches to `to_sid` instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSwitchFrame {
    /// Session the client was attached to.
    pub from_sid: String,
    /// Session to attach to instead.
    pub to_sid: String,
    /// Why the switch happened (for example `rewind`).
    pub reason: String,
}

// Queue inspection (session.queue.list / session.queue.cancel).
// Appended in the queue workstream's own section; the core
// catalogue shares QueueEntry from here.

/// Which queue a [`QueueEntry`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueKind {
    /// A steer queued for the next step boundary.
    Steer,
    /// An input or command deferred until the turn ends.
    Deferred,
}

impl fmt::Display for QueueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Steer => "steer",
            Self::Deferred => "deferred",
        })
    }
}

/// The queue a still-queued entry should sit in, for
/// `session.queue.update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueDelivery {
    /// Deliver into the running turn after the current step.
    Steer,
    /// Hold until the turn ends, then send as the next message.
    Queue,
}

impl fmt::Display for QueueDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Steer => "steer",
            Self::Queue => "queue",
        })
    }
}

/// One queued steer or deferred message, as listed by
/// `session.queue.list`. The entry lives in the core process:
/// it survives a client disconnect but not a core restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueEntry {
    /// Stable id assigned when the entry entered the queue
    /// (`q-` followed by 16 lowercase hex characters). Pass it
    /// back to `session.queue.cancel` or `session.queue.update`.
    /// It survives a move between the two queues.
    pub id: String,
    /// Which queue the entry is in.
    pub kind: QueueKind,
    /// Zero-based position within its own queue, oldest first.
    pub position: u64,
    /// The message text, truncated by the core.
    pub text_preview: String,
    /// The whole message text. Empty when the core is older than
    /// this field; clients then fall back to `text_preview`.
    #[serde(default)]
    pub text: String,
    /// True when the entry is a slash command (its text is the
    /// command line). Commands are queued and steered like prompts.
    #[serde(default)]
    pub command: bool,
    /// Attachments carried by the message, passed through as
    /// received (empty for a deferred command).
    #[serde(default)]
    pub attachments: Vec<Value>,
    /// Turn sequence the entry was queued against, when the
    /// core tracks one; omitted in this version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_seq: Option<u64>,
}

/// Body of a `session.queue.list` request: empty.
pub type SessionQueueListReq = EmptyBody;

/// `result` of a `session.queue.list` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionQueueListRes {
    /// Queued steers oldest first, then deferred messages
    /// oldest first. Empty when no core is running.
    pub entries: Vec<QueueEntry>,
}

/// Body of a `session.queue.cancel` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionQueueCancelReq {
    /// Id of the queue entry to cancel, from a prior list.
    pub id: String,
}

/// `result` of a `session.queue.cancel` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionQueueCancelRes {
    /// True when an entry was still queued and was removed.
    /// False when the id is unknown or the entry was already
    /// delivered; cancelling then is a no-op, not an error.
    pub cancelled: bool,
}

/// Body of a `session.queue.update` request: move a still-queued
/// entry to the other queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionQueueUpdateReq {
    /// Id of the entry, from a prior list.
    pub id: String,
    /// The queue to move it to.
    pub delivery: QueueDelivery,
}

/// `result` of a `session.queue.update` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionQueueUpdateRes {
    /// True when the entry moved. False when the id is unknown,
    /// the entry was already delivered or already in that queue;
    /// a no-op, not an error.
    pub updated: bool,
}
// -------------------------------------------------------------------
// Structured goal and MCP access (goal-mcp workstream).
//
// These frames are served by the core: the daemon forwards each
// request to the core goal/MCP plugins and relays the reply, so
// the answers reflect the plugins' real state (and survive
// replay, because that state is rebuilt from the event log).

/// Standing-goal state in a `session.goal.*` reply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalState {
    /// No goal is set.
    #[default]
    None,
    /// The goal is active and being checked at turn end.
    Active,
    /// The goal is paused (by hand or by the strike limit).
    Paused,
    /// The goal was met and cleared by a successful check.
    Achieved,
}

impl GoalState {
    /// True when no goal is set.
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Self::None
    }
}

impl fmt::Display for GoalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Achieved => "achieved",
        })
    }
}

/// Body of a `session.goal.set` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGoalSetReq {
    /// The goal text. Must be non-empty after trimming.
    pub text: String,
}

/// `result` of a `session.goal.get`, `session.goal.set`,
/// `session.goal.pause`, `session.goal.resume` and
/// `session.goal.clear` request: the goal snapshot after the
/// operation (for `get`, the current snapshot).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGoalRes {
    /// The goal text, or null when no goal stands.
    #[serde(default)]
    pub text: Option<String>,
    /// Goal state.
    pub state: GoalState,
    /// Consecutive unmet checks against the current goal.
    #[serde(default)]
    pub strikes: u64,
    /// Strike limit at which an active goal pauses
    /// (`goal.max_unmet_checks`, default 3).
    #[serde(default)]
    pub max_strikes: u64,
}

/// One MCP server in a `session.mcp.list` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerInfo {
    /// Configured server name.
    pub name: String,
    /// Server state word (`stopped`, `starting`, `ready` or
    /// `failed`); free-form so a future state does not break
    /// old clients.
    pub state: String,
    /// Indexed tool names, omitted when none are indexed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

/// `result` of a `session.mcp.list` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMcpListRes {
    /// Every configured MCP server, sorted by name.
    #[serde(default)]
    pub servers: Vec<McpServerInfo>,
}
// -----------------------------------------------------------------
// Agent catalog and switching (client -> daemon requests).
//
// These two requests expose the core's agent definitions to
// clients. The daemon forwards each to the core as a request of
// the same frame type (see `crate::core`) and relays the reply.
// Switching the primary agent also switches the session's mode
// of operation: the definition carries its `mode`, so one
// mechanism sets both (there is no separate mode frame).
// -----------------------------------------------------------------

/// `session.agents.list` request frame type.
pub const SESSION_AGENTS_LIST: &str = "session.agents.list";
/// `session.agent.set` request frame type.
pub const SESSION_AGENT_SET: &str = "session.agent.set";

/// Whether an agent definition can be the session's primary
/// agent or only be spawned as a subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    /// Selectable as the session's primary agent.
    Primary,
    /// Spawnable by the model as a subagent only.
    Subagent,
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Primary => "primary",
            Self::Subagent => "subagent",
        })
    }
}

/// Tool restrictions carried by an agent definition, present
/// only when the definition restricts tools (an allowlist, a
/// denylist, or both).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRestrictions {
    /// Tool allowlist; omitted when the definition allows every
    /// tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// Tools removed after the allowlist, in definition order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_tools: Vec<String>,
}

/// One agent definition in the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// Definition name (for example `plan`).
    pub name: String,
    /// Human-readable description of what the agent does.
    pub description: String,
    /// Whether the definition is a primary or a subagent.
    pub kind: AgentKind,
    /// Mode of operation the definition carries: `build`,
    /// `plan` or `orchestrate`. Switching to this agent sets
    /// the session mode to this value.
    pub mode: String,
    /// Effective permission mode for this session if the agent
    /// were selected (or spawned): `ask`, `auto`, `always` or
    /// `readonly`. A definition without its own permission
    /// reports the session's base mode.
    pub permission: String,
    /// Pinned `provider/model`, omitted when the definition
    /// inherits the session model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Tool restrictions, omitted when the definition allows
    /// every tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_restrictions: Option<ToolRestrictions>,
}

/// Body of a `session.agents.list` request (empty body).
pub type SessionAgentsListReq = EmptyBody;

/// `result` of a `session.agents.list` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAgentsListRes {
    /// Every agent definition, sorted by name.
    pub agents: Vec<AgentInfo>,
}

/// Body of a `session.agent.set` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAgentSetReq {
    /// Name of the primary agent definition to switch to.
    pub name: String,
}

/// `result` of a `session.agent.set` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAgentSetRes {
    /// The agent now active.
    pub agent: String,
    /// The mode of operation now in effect (the definition's
    /// `mode`).
    pub moo: String,
    /// The recorded switch target, applied before the next user
    /// message; omitted when no switch is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_agent: Option<String>,
}

// --- Model selection (ws/select2) ---

/// `session.model.set` request frame type.
pub const SESSION_MODEL_SET: &str = "session.model.set";

/// Body of a `session.model.set` request: the `provider/model` or
/// `provider/model#variant` reference to select.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionModelSetReq {
    /// The model reference to select.
    pub model: String,
}

/// `result` of a `session.model.set` request. The switch is recorded,
/// never applied at once: `model` is the reference the session runs
/// on now, and `pending_model` the one the next user message uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionModelSetRes {
    /// The reference now in effect.
    pub model: String,
    /// The recorded reference, or null when none is recorded.
    pub pending_model: Option<String>,
}
// --- Diff and checkpoints (ws/diff-checkpoints) ---

/// `session.diff` request frame type.
pub const SESSION_DIFF: &str = "session.diff";
/// `session.checkpoints.list` request frame type.
pub const SESSION_CHECKPOINTS_LIST: &str = "session.checkpoints.list";
/// `session.checkpoint.rewind` request frame type. Despite the
/// name, this never truncates the source session: it forks a new
/// session at a turn boundary and restores the checkpoint's files
/// into the shared working tree, exactly like the core
/// `session.rewind` request. The result says so explicitly.
pub const SESSION_CHECKPOINT_REWIND: &str = "session.checkpoint.rewind";

/// Body of a `session.diff` request. Every field is optional;
/// the resolution rules are documented on `SessionDiffRes` and
/// in docs/manual/diff.md. Naming both a turn and a seq range is
/// a `bad_request`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionDiffReq {
    /// First event seq of the range: resolves to the first
    /// checkpoint taken at or after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_seq: Option<i64>,
    /// Last event seq of the range: resolves to the last
    /// checkpoint taken at or before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_seq: Option<i64>,
    /// Turn whose checkpoint span to diff (its first checkpoint
    /// to its last).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// Explicit start checkpoint id; overrides seq/turn
    /// resolution for the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_checkpoint: Option<String>,
    /// Explicit end checkpoint id, or `"working"` for the
    /// working tree; overrides seq/turn resolution for the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_checkpoint: Option<String>,
    /// Path filter, or null for all paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    /// Unified-diff context lines per hunk (default 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_lines: Option<u64>,
}

/// Kind of one diff line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionDiffLineKind {
    /// Present on both sides.
    Context,
    /// Present only in the new tree.
    Added,
    /// Present only in the old tree.
    Deleted,
}

/// One line inside a diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDiffLine {
    /// Line kind.
    pub kind: SessionDiffLineKind,
    /// Line text, without the leading +,-,space marker and
    /// without the trailing newline.
    pub text: String,
    /// 1-based line number in the old tree; null for additions.
    pub old_lineno: Option<u64>,
    /// 1-based line number in the new tree; null for deletions.
    pub new_lineno: Option<u64>,
}

/// One hunk of a file diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDiffHunk {
    /// 1-based first old-tree line number.
    pub old_start: u64,
    /// Old-tree line count in the hunk.
    pub old_lines: u64,
    /// 1-based first new-tree line number.
    pub new_start: u64,
    /// New-tree line count in the hunk.
    pub new_lines: u64,
    /// Hunk lines in order.
    pub lines: Vec<SessionDiffLine>,
}

/// One file in a `session.diff` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDiffFile {
    /// Root-relative path (the new path for renames).
    pub path: String,
    /// Difference kind.
    pub status: crate::core::DiffStatus,
    /// Previous path for renames; null otherwise.
    pub old_path: Option<String>,
    /// Whether the file is binary (no hunks then).
    pub binary: bool,
    /// Added lines.
    pub additions: u64,
    /// Removed lines.
    pub deletions: u64,
    /// Structured hunks; empty for binary files and when the
    /// patch was truncated before this file.
    pub hunks: Vec<SessionDiffHunk>,
}

/// Result of a `session.diff` request. `from_checkpoint` and
/// `to_checkpoint` are the resolved ends actually diffed
/// (`"working"` for the working tree), so a client can show
/// exactly what it rendered. With no selector the range is the
/// last checkpointed turn, mirroring `/diff` with no argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDiffRes {
    /// Resolved start checkpoint id.
    pub from_checkpoint: String,
    /// Resolved end checkpoint id, or `"working"`.
    pub to_checkpoint: String,
    /// Per-file entries with structured hunks.
    pub files: Vec<SessionDiffFile>,
    /// Number of changed files.
    pub file_count: u64,
    /// Total added lines across files.
    pub additions: u64,
    /// Total deleted lines across files.
    pub deletions: u64,
    /// Whether the patch was cut at the size cap; files past
    /// the cut carry no hunks.
    pub truncated: bool,
}

/// Body of a `session.checkpoints.list` request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionCheckpointsListReq {
    /// Maximum checkpoints to return, newest first
    /// (default 50, at most 500).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// One checkpoint in a `session.checkpoints.list` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCheckpointInfo {
    /// Checkpoint id.
    pub checkpoint_id: String,
    /// Git tree hash.
    pub tree: String,
    /// Git commit hash.
    pub commit: String,
    /// Why the checkpoint was taken.
    pub reason: String,
    /// Optional label; null when absent.
    pub label: Option<String>,
    /// Creation timestamp (RFC 3339 UTC).
    pub created_at: String,
    /// Turn this checkpoint belongs to, when the event log
    /// recorded one; null otherwise.
    #[serde(default)]
    pub turn_id: Option<String>,
    /// Event seq of the checkpoint event, when the log
    /// recorded one; null otherwise.
    #[serde(default)]
    pub seq: Option<i64>,
}

/// Result of a `session.checkpoints.list` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCheckpointsListRes {
    /// Checkpoints, newest first.
    pub checkpoints: Vec<SessionCheckpointInfo>,
}

/// Body of a `session.checkpoint.rewind` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCheckpointRewindReq {
    /// Checkpoint to restore.
    pub checkpoint_id: String,
    /// Turn-boundary seq to fork the new session at. Null
    /// derives it: the turn boundary before the turn that took
    /// this checkpoint, or the last boundary when the
    /// checkpoint names no turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_seq: Option<i64>,
    /// Restore even when files changed since the checkpoint
    /// conflict.
    #[serde(default)]
    pub force: bool,
}

/// Result of a `session.checkpoint.rewind` request. The source
/// session's log is appended to (a `rewind` event) and never
/// truncated or rewritten: when
/// `operation` is `"forked_new_session"`, a new session was
/// created at `fork_seq` (clients are told via a
/// `session.switch` notification) and the checkpoint's files
/// were restored into the shared working tree. When it is
/// `"conflicts_no_fork"`, nothing was forked or restored and
/// `conflicts` names the files that blocked it; retry with
/// `force: true` to override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCheckpointRewindRes {
    /// `"forked_new_session"` or `"conflicts_no_fork"`.
    pub operation: String,
    /// Source session id. Its log gains the `rewind` event;
    /// nothing in it is truncated or rewritten.
    pub source_sid: String,
    /// New forked session id; null when nothing was forked.
    pub new_sid: Option<String>,
    /// Turn-boundary seq the fork (or attempted fork) used.
    pub fork_seq: i64,
    /// Checkpoint that was (or would be) restored.
    pub restored_checkpoint: String,
    /// Whether the file restore ran.
    pub restored: bool,
    /// Conflicting paths, in detection order.
    pub conflicts: Vec<String>,
    /// Checkpoint taken of the restored tree; null when no
    /// restore ran.
    pub new_checkpoint: Option<String>,
}
// --- Jobs and user shell frames (jobs/shell repair; appended last) ---

/// What kind of work a job is (jobs/shell repair).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// A session-owned background shell or PTY, including a
    /// user shell started with `session.shell.run`.
    Shell,
    /// A request-owned call still running on behalf of the
    /// core, or a detached call the actor still remembers
    /// promoting from one.
    Call,
}

/// Lifecycle state of a job (jobs/shell repair).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Still running.
    Running,
    /// Finished; `exit` carries the details.
    Finished,
}

/// Exit details of a finished job (jobs/shell repair).
/// Mirrors `core::ProcExit` without making clients depend on
/// the core catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobExit {
    /// Exit code, when the process exited normally.
    #[serde(default)]
    pub exit_code: Option<i64>,
    /// Signal number, when the process was killed by one.
    #[serde(default)]
    pub signal: Option<i64>,
    /// Whether the timeout fired.
    pub timed_out: bool,
    /// Whether an explicit kill interrupted the process.
    pub killed: bool,
    /// Bytes dropped over the output cap.
    pub dropped_bytes: u64,
    /// Last 32 KiB of combined output when output was dropped.
    pub tail: String,
}

/// One background job of a session (jobs/shell repair).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobInfo {
    /// Job id: `p<n>` for session-owned jobs, the numeric
    /// spawn request id as a decimal string for a running
    /// call that has not been detached yet.
    pub id: String,
    /// Shell or call.
    pub kind: JobKind,
    /// Running or finished.
    pub state: JobState,
    /// Human-readable command (the argv joined with spaces)
    /// or, for a user shell, the command that was run.
    pub command: String,
    /// Argument vector, when known.
    #[serde(default)]
    pub argv: Vec<String>,
    /// Human label, when one was given.
    #[serde(default)]
    pub name: Option<String>,
    /// Working directory.
    pub cwd: String,
    /// Operating-system process id, or 0 for a job only known
    /// from the persisted rows after a daemon restart.
    pub pid: i64,
    /// Start timestamp (RFC 3339 UTC, milliseconds).
    pub started_at: String,
    /// Finish timestamp, when finished and known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Exit details, when finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<JobExit>,
}

/// Body of a `session.jobs.list` request. An empty body lists
/// every job of the addressed session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionJobsListReq {
    /// Only jobs of this kind, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<JobKind>,
    /// Only running jobs, when true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub running_only: bool,
}

/// `result` of a `session.jobs.list` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionJobsListRes {
    /// Jobs of the addressed session, oldest first. Empty when
    /// the session has none; that is a result, not an error.
    pub jobs: Vec<JobInfo>,
}

/// Body of a `session.jobs.output` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionJobsOutputReq {
    /// Job id (`p<n>`, or a numeric call id not yet detached).
    pub id: String,
    /// Byte offset since the job started. When omitted, the
    /// bounded tail below is returned instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Maximum bytes to return from `offset` (daemon caps it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// Tail size in bytes when `offset` is omitted; the daemon
    /// caps it. `0` means the daemon default.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tail_bytes: u64,
}

/// `result` of a `session.jobs.output` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionJobsOutputRes {
    /// Job id the output belongs to.
    pub id: String,
    /// Output text (lossily UTF-8-decoded).
    pub data: String,
    /// Actual start offset of `data`.
    pub offset: u64,
    /// Offset to pass next time.
    pub next_offset: u64,
    /// Bytes lost before `data` because the ring wrapped.
    pub dropped_before: u64,
    /// Whether the job has finished.
    pub finished: bool,
    /// Exit details, when finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<JobExit>,
}

/// Body of a `session.jobs.kill` or `session.shell.kill` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionJobsKillReq {
    /// Job id (`p<n>` or a numeric call id).
    pub id: String,
}

/// `result` of a `session.jobs.kill` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionJobsKillRes {
    /// Job id the kill was addressed to.
    pub id: String,
    /// Whether a kill signal was sent to a running job.
    pub killed: bool,
    /// Whether the job was already finished. In that case
    /// `killed` is false and this is true; that is a typed
    /// result, not an error.
    pub already_finished: bool,
}

/// `result` of a `session.shell.kill` request. Same outcome
/// vocabulary as `session.jobs.kill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionShellKillRes {
    /// Job id the kill was addressed to.
    pub id: String,
    /// Whether a kill signal was sent to a running job.
    pub killed: bool,
    /// Whether the job was already finished.
    pub already_finished: bool,
}

/// Body of a `session.jobs.detach` request: detach a running
/// call to the background, wiring the existing `proc.detach`
/// promotion rather than inventing a second one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionJobsDetachReq {
    /// Job id: a numeric call id to promote, or a `p<n>` id
    /// that is already a background job.
    pub id: String,
    /// Human label for the promoted job, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `result` of a `session.jobs.detach` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionJobsDetachRes {
    /// The background job id after detach (`p<n>`).
    pub id: String,
    /// The job as listed now.
    pub job: JobInfo,
    /// True when the job already was a background job and
    /// detach changed nothing.
    pub already_detached: bool,
}

/// Body of a `session.shell.run` request: run a user shell
/// command as a session-owned background job. The daemon runs
/// it as `bash -c <command>`, like the core `shell` tool.
/// No core turn is started and no approval prompt is raised:
/// the client sending this frame is the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionShellRunReq {
    /// Shell command text. Must be non-empty.
    pub command: String,
    /// Absolute working directory; the session cwd when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Human label (at most 64 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Timeout in milliseconds; `0` or absent means no timeout.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub timeout_ms: u64,
}

/// `result` of a `session.shell.run` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionShellRunRes {
    /// The started job.
    pub job: JobInfo,
}

/// Body of a `session.changed` notification (session editing). The daemon
/// sends it to every connection after a rename, archive, unarchive or delete
/// commits, so clients that did not make the change keep their session lists
/// current. Never logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChangedNotif {
    /// The changed session's id.
    pub session: String,
    /// What changed.
    pub change: SessionChange,
}

/// What a `session.changed` notification reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionChange {
    /// The session has the new title, as the daemon stored it (trimmed).
    Renamed {
        /// The new title.
        title: String,
    },
    /// The session was archived (`true`) or restored (`false`).
    Archived {
        /// Whether the session is now archived.
        archived: bool,
    },
    /// The session, its events and its process rows are gone.
    Deleted,
}

/// Body of a `session.rename` request (session editing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRenameReq {
    /// New session title. Must be non-empty after trimming and
    /// at most 200 characters; the daemon stores the trimmed
    /// text.
    pub title: String,
}

/// `result` of a `session.rename` request (session editing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRenameRes {
    /// The session with its new title.
    pub session: SessionMeta,
}

/// Body of a `session.archive` request (session editing). The
/// session is addressed by the envelope `sid`; the body is empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchiveReq {}

/// `result` of a `session.archive` request (session editing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchiveRes {
    /// The archived session (`archived_at` is set).
    pub session: SessionMeta,
}

/// Body of a `session.unarchive` request (session editing). The
/// session is addressed by the envelope `sid`; the body is empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUnarchiveReq {}

/// `result` of a `session.unarchive` request (session editing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUnarchiveRes {
    /// The session again (`archived_at` is cleared).
    pub session: SessionMeta,
}

/// Body of a `session.delete` request (session editing). The
/// session is addressed by the envelope `sid`; the body is empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDeleteReq {}

/// `result` of a `session.delete` request (session editing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDeleteRes {
    /// The deleted session id.
    pub sid: String,
    /// Always true on success: the session row, its events and
    /// its process rows are gone. Blob contents are content
    /// addressed and shared, so they are not removed.
    pub deleted: bool,
    /// Partial-success warnings (session editing review):
    /// conditions that could not be undone after the delete
    /// committed, starting with a checkpoint shadow repository
    /// that could not be removed. Empty when the delete was
    /// complete. Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}
// --- File search and usage (ws/search-usage; appended last) ---

/// `session.files.search` request frame type.
pub const SESSION_FILES_SEARCH: &str = "session.files.search";
/// `session.usage` request frame type.
pub const SESSION_USAGE: &str = "session.usage";

/// Body of a `session.files.search` request: a fuzzy search for
/// files under the session working directory, for clients that
/// want ranked paths (for example file-reference completion).
/// The daemon honours the same ignore rules as its `fs.glob`
/// walker (git ignore files, `.git` excluded).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionFilesSearchReq {
    /// Query text, matched case-insensitively as a subsequence of
    /// each root-relative path. An empty query lists files
    /// newest first. Whitespace is trimmed by the daemon. A
    /// query over 512 characters is refused as `bad_request`.
    #[serde(default)]
    pub query: String,
    /// Maximum paths to return (default 50, at most 200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// `result` of a `session.files.search` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFilesSearchRes {
    /// Root-relative paths with `/` separators, best matches
    /// first. Empty when nothing matches.
    pub paths: Vec<String>,
    /// True when the walk or the result cap cut the search
    /// short, so better matches may exist beyond the reply.
    pub truncated: bool,
}

/// Body of a `session.usage` request: empty.
pub type SessionUsageReq = EmptyBody;

/// `result` of a `session.usage` request: the usage and limit
/// numbers the core last reported in its `status` frame (the
/// same values clients already receive as `status`
/// notifications and in the attach snapshot), returned on
/// demand. When the core has not reported a status yet,
/// `known` is false and every value is null: nothing is
/// estimated or invented. `cost_usd` is additionally null when
/// the core knows a contributing model has no configured
/// price (see `Status::cost_usd`); `known` distinguishes
/// "unpriced" from "nothing reported yet". Provider rate-limit
/// windows are not tracked by the daemon and are never
/// reported here. Right after a daemon restart, before the
/// core reports a fresh status, this answers unknown even
/// though the event log still holds every usage event: the
/// daemon relays the core's counters and does not recompute
/// them from the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionUsageRes {
    /// True when a core status has been reported for this
    /// session; false means no value below is known.
    pub known: bool,
    /// Current provider name, or null when unknown.
    #[serde(default)]
    pub provider: Option<String>,
    /// Current model id, or null when unknown.
    #[serde(default)]
    pub model: Option<String>,
    /// Estimated current context tokens, or null when unknown.
    #[serde(default)]
    pub context_tokens: Option<i64>,
    /// Usable context limit (window minus output cap), or null
    /// when unknown.
    #[serde(default)]
    pub context_limit: Option<i64>,
    /// Token count that triggers auto-compaction, or null when
    /// unknown or unset (0 in a status frame).
    #[serde(default)]
    pub autocompact_at: Option<i64>,
    /// Total input tokens over all assistant messages, or null
    /// when unknown.
    #[serde(default)]
    pub input_tokens_total: Option<i64>,
    /// Total output tokens over all assistant messages, or null
    /// when unknown.
    #[serde(default)]
    pub output_tokens_total: Option<i64>,
    /// Accumulated cost in USD, or null when unknown or any
    /// contributing model is unpriced.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// Cache-read tokens of the last assistant message, or
    /// null when unknown.
    #[serde(default)]
    pub cache_read_tokens_last: Option<i64>,
    /// Cache-creation tokens of the last assistant message, or
    /// null when unknown.
    #[serde(default)]
    pub cache_write_tokens_last: Option<i64>,
}

impl SessionUsageRes {
    /// Builds the usage reply from the last core status, or
    /// the honest unknown shape when no status was reported.
    #[must_use]
    pub fn from_status(status: Option<&Status>) -> Self {
        match status {
            Some(status) => Self {
                known: true,
                provider: Some(status.provider.clone()),
                model: Some(status.model.clone()),
                context_tokens: Some(status.context_tokens),
                context_limit: Some(status.context_limit),
                autocompact_at: (status.autocompact_at != 0).then_some(status.autocompact_at),
                input_tokens_total: Some(status.input_tokens_total),
                output_tokens_total: Some(status.output_tokens_total),
                cost_usd: status.cost_usd,
                cache_read_tokens_last: Some(status.cache.read_tokens_last),
                cache_write_tokens_last: Some(status.cache.write_tokens_last),
            },
            None => Self {
                known: false,
                provider: None,
                model: None,
                context_tokens: None,
                context_limit: None,
                autocompact_at: None,
                input_tokens_total: None,
                output_tokens_total: None,
                cost_usd: None,
                cache_read_tokens_last: None,
                cache_write_tokens_last: None,
            },
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use std::path::PathBuf;

    fn fixture(name: &str) -> serde_json::Value {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/proto")
            .join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        serde_json::from_str(&text).expect("fixture is valid JSON")
    }

    fn round_trip<T>(name: &str)
    where
        T: DeserializeOwned + Serialize,
    {
        let value = fixture(name);
        let parsed: T = serde_json::from_value(value.clone()).expect("parse fixture");
        let written = serde_json::to_value(&parsed).expect("serialise");
        assert_eq!(written, value, "round trip of {name}");
    }

    #[test]
    fn shared_shapes_round_trip() {
        round_trip::<SessionMeta>("session-meta.json");
        round_trip::<SessionState>("session-state.json");
        round_trip::<Status>("status.json");
        round_trip::<Status>("status-no-cost.json");
        round_trip::<Status>("status-v2.json");
        round_trip::<SessionMeta>("session-meta-v2.json");
        round_trip::<SessionMeta>("client/session-meta-v3.json");
        round_trip::<LiveState>("live-state-tasks.json");
        round_trip::<Status>("client/status-v3.json");
        round_trip::<CommandInfo>("client/command-info-hidden.json");
        round_trip::<CommandInfo>("command-info.json");
        round_trip::<SessionAgentsListRes>("client/session-agents-list-res.json");
        round_trip::<SessionAgentSetReq>("client/session-agent-set-req.json");
        round_trip::<SessionAgentSetRes>("client/session-agent-set-res.json");
        round_trip::<SessionAgentSetRes>("client/session-agent-set-res-pending.json");
        round_trip::<SessionModelSetReq>("client/session-model-set-req.json");
        round_trip::<SessionModelSetRes>("client/session-model-set-res.json");
        round_trip::<Prompt>("prompt.json");
        round_trip::<Prompt>("client/prompt-question.json");
        round_trip::<LiveState>("live-state.json");
    }

    #[test]
    fn daemon_status_models_are_optional_and_round_trip() {
        // CCR-2: a v1 body without the field still parses, and a body
        // with the resolved model table round trips unchanged.
        let legacy = serde_json::json!({
            "pid": 123, "version": "0.1.0", "uptime_s": 99, "clients": 2,
            "active_cores": 1
        });
        let parsed: DaemonStatusRes = serde_json::from_value(legacy).expect("parse legacy");
        assert!(parsed.models.is_empty());
        let with_models = serde_json::json!({
            "pid": 123,
            "version": "0.1.0",
            "uptime_s": 99,
            "clients": 2,
            "active_cores": 1,
            "models": [
                {"ref": "opencode-go/test-model-a",
                 "autocompact_at_tokens": 400000,
                 "prompt_caching": true, "vision": true, "pdf": false}
            ]
        });
        let parsed: DaemonStatusRes =
            serde_json::from_value(with_models.clone()).expect("parse models");
        assert_eq!(parsed.models[0].model_ref, "opencode-go/test-model-a");
        assert_eq!(parsed.models[0].autocompact_at_tokens, Some(400_000));
        assert!(parsed.models[0].prompt_caching);
        let written = serde_json::to_value(&parsed).expect("serialise");
        assert_eq!(written["models"], with_models["models"]);
    }

    #[test]
    fn requests_and_replies_round_trip() {
        round_trip::<HelloReq>("hello-req.json");
        round_trip::<HelloRes>("hello-res.json");
        round_trip::<SessionListReq>("session-list-req.json");
        round_trip::<SessionListRes>("session-list-res.json");
        round_trip::<SessionCreateReq>("session-create-req.json");
        round_trip::<SessionCreateRes>("session-create-res.json");
        round_trip::<SessionAttachReq>("session-attach-req.json");
        round_trip::<SessionAttachRes>("session-attach-res.json");
        round_trip::<SessionInputReq>("session-input-req.json");
        round_trip::<SessionCommandReq>("session-command-req.json");
        round_trip::<SessionRespondReq>("session-respond-req.json");
        round_trip::<SessionRespondRes>("session-respond-res.json");
        round_trip::<DaemonStatusRes>("daemon-status-res.json");
        round_trip::<EmptyBody>("empty-body.json");
        round_trip::<SessionListReq>("session-list-req-children.json");
        round_trip::<SessionForkReq>("session-fork-req.json");
        round_trip::<SessionForkRes>("session-fork-res.json");
        round_trip::<SessionInputReq>("session-input-attachments.json");
        round_trip::<SessionSteerReq>("client/session-steer-req.json");
        round_trip::<SessionSteerRes>("client/session-steer-res.json");
        round_trip::<SessionRespondReq>("client/session-respond-req-v3.json");
        round_trip::<BlobBeginReq>("blob-begin-req.json");
        round_trip::<BlobBeginRes>("blob-begin-res.json");
        round_trip::<BlobAppendReq>("blob-append-req.json");
        round_trip::<BlobAppendRes>("blob-append-res.json");
        round_trip::<BlobCommitReq>("blob-commit-req.json");
        round_trip::<BlobCommitRes>("blob-commit-res.json");
        round_trip::<BlobAbortReq>("blob-abort-req.json");
    }

    #[test]
    fn session_changed_wire_shapes() {
        let renamed = SessionChangedNotif {
            session: "s-1".to_owned(),
            change: SessionChange::Renamed {
                title: "release notes".to_owned(),
            },
        };
        let value = serde_json::to_value(&renamed).expect("serialise");
        assert_eq!(
            value,
            serde_json::json!({
                "session": "s-1",
                "change": {"kind": "renamed", "title": "release notes"}
            })
        );
        let archived =
            serde_json::json!({"session": "s-1", "change": {"kind": "archived", "archived": true}});
        let parsed: SessionChangedNotif = serde_json::from_value(archived).expect("parse");
        assert_eq!(parsed.change, SessionChange::Archived { archived: true });
        let deleted = serde_json::json!({"session": "s-1", "change": {"kind": "deleted"}});
        let parsed: SessionChangedNotif = serde_json::from_value(deleted).expect("parse");
        assert_eq!(parsed.change, SessionChange::Deleted);
    }

    #[test]
    fn notifications_round_trip() {
        round_trip::<EventNotif>("event-notif.json");
        round_trip::<LiveNotif>("live-notif.json");
        round_trip::<PromptNotif>("prompt-notif.json");
        round_trip::<PromptNotif>("prompt-notif-child.json");
        round_trip::<PromptResolvedNotif>("prompt-resolved-notif.json");
        round_trip::<StateNotif>("state-notif.json");
        round_trip::<StatusNotif>("status-notif.json");
        round_trip::<CommandsNotif>("commands-notif.json");
        round_trip::<NoticeNotif>("notice-notif.json");
        round_trip::<ViewFrame>("client/view.json");
        round_trip::<SessionSwitchFrame>("client/session-switch.json");
    }

    #[test]
    fn empty_array_and_object_survive() {
        // Task I-08 (Rust side): fixtures include [] and {} somewhere.
        let value = fixture("session-list-res.json");
        assert_eq!(value["sessions"], serde_json::json!([]));
        let value = fixture("session-attach-res.json");
        assert_eq!(value["events"], serde_json::json!([]));
        assert_eq!(value["live"]["blocks"], serde_json::json!([]));
    }

    #[test]
    fn v1_status_and_session_meta_still_parse_with_defaults() {
        let status: Status = serde_json::from_value(fixture("status.json")).expect("v1 status");
        assert_eq!(status.background, BackgroundCounts::default());
        assert_eq!(status.cache, CacheStats::default());
        assert_eq!(status.autocompact_at, 0);
        assert!(status.settings_provenance.is_empty());
        let meta: SessionMeta =
            serde_json::from_value(fixture("session-meta.json")).expect("v1 meta");
        assert!(meta.parent_id.is_none());
        assert_eq!(meta.kind, "main");
        assert!(meta.label.is_none());
        assert!(meta.forked_from.is_none());
        assert!(meta.agent.is_none());
        assert!(meta.worktree.is_none());
        assert!(meta.wait.is_none());
        assert!(status.agent.is_empty());
        assert!(status.moo.is_empty());
        assert!(status.wait.is_none());
        assert!(status.checkpoints.is_empty());
        assert!(status.tool_style.is_empty());
        assert_eq!(status.steer_queued, 0);
        assert_eq!(status.deferred_queued, 0);
    }

    #[test]
    fn queue_frames_round_trip_and_status_defaults() {
        let entry: QueueEntry = serde_json::from_value(serde_json::json!({
            "id": "q-0000000000000001", "kind": "steer", "position": 0,
            "text_preview": "hold on",
            "attachments": [{"handle": "b-1", "media_type": "image/png", "name": "a.png"}]
        }))
        .expect("parse queue entry");
        assert_eq!(entry.kind, QueueKind::Steer);
        assert_eq!(entry.turn_seq, None);
        let written = serde_json::to_value(&entry).expect("serialise");
        assert_eq!(written["kind"], "steer");
        assert!(
            written.get("turn_seq").is_none(),
            "turn_seq omitted: {written}"
        );
        let res: SessionQueueListRes =
            serde_json::from_value(serde_json::json!({"entries": [entry]}))
                .expect("parse list result");
        assert_eq!(res.entries.len(), 1);
        let cancel: SessionQueueCancelRes =
            serde_json::from_value(serde_json::json!({"cancelled": false}))
                .expect("parse cancel result");
        assert!(!cancel.cancelled);
        let req: SessionQueueCancelReq =
            serde_json::from_value(serde_json::json!({"id": "q-0000000000000001"}))
                .expect("parse cancel request");
        assert_eq!(req.id, "q-0000000000000001");
        assert_eq!(QueueKind::Deferred.to_string(), "deferred");
    }
    #[test]
    fn goal_and_mcp_shapes_round_trip() {
        // Structured goal/MCP replies (goal-mcp workstream):
        // `none` with null text, each state word, and a server
        // list with and without indexed tools.
        for (wire, expected) in [
            (
                serde_json::json!({"text": null, "state": "none", "strikes": 0, "max_strikes": 3}),
                GoalState::None,
            ),
            (
                serde_json::json!({"text": "ship it", "state": "active", "strikes": 1, "max_strikes": 2}),
                GoalState::Active,
            ),
            (
                serde_json::json!({"text": "ship it", "state": "paused", "strikes": 2, "max_strikes": 2}),
                GoalState::Paused,
            ),
            (
                serde_json::json!({"text": null, "state": "achieved", "strikes": 0, "max_strikes": 3}),
                GoalState::Achieved,
            ),
        ] {
            let parsed: SessionGoalRes =
                serde_json::from_value(wire.clone()).expect("parse goal reply");
            assert_eq!(parsed.state, expected);
            assert_eq!(expected.to_string(), wire["state"]);
            let written = serde_json::to_value(&parsed).expect("serialise");
            assert_eq!(written, wire);
        }
        assert!(GoalState::None.is_none());
        let list: SessionMcpListRes = serde_json::from_value(serde_json::json!({
            "servers": [
                {"name": "docs", "state": "ready", "tools": ["read", "search"]},
                {"name": "slow", "state": "stopped"}
            ]
        }))
        .expect("parse mcp list");
        assert_eq!(list.servers[0].tools, ["read", "search"]);
        assert!(list.servers[1].tools.is_empty());
        let set: SessionGoalSetReq =
            serde_json::from_value(serde_json::json!({"text": "ship it"})).expect("parse set");
        assert_eq!(set.text, "ship it");
        // Status without a goal still parses (v1 fixtures) and a
        // goal summary round trips when present.
        let mut status: Status = serde_json::from_value(fixture("status.json")).expect("v1 status");
        assert!(status.goal.is_none());
        status.goal = Some("goal (active, strikes 1/3): ship it".to_owned());
        let written = serde_json::to_value(&status).expect("serialise");
        assert_eq!(written["goal"], "goal (active, strikes 1/3): ship it");
    }

    #[test]
    fn state_wire_strings() {
        assert_eq!(CorePresence::NoCore.to_string(), "none");
        assert_eq!(TurnState::AwaitingApproval.to_string(), "awaiting_approval");
        assert_eq!(TurnState::AwaitingAnswer.to_string(), "awaiting_answer");
        assert_eq!(TurnState::Waiting.to_string(), "waiting");
        assert_eq!(
            serde_json::to_value(PromptKind::Question).expect("serialise"),
            serde_json::json!("question")
        );
        assert!(PromptKind::Approval.is_approval());
        assert!(!PromptKind::Question.is_approval());
        let state: SessionState =
            serde_json::from_value(fixture("session-state.json")).expect("parse state");
        assert_eq!(state.core, CorePresence::Ready);
        assert_eq!(state.turn, TurnState::AwaitingApproval);
    }
    #[test]
    fn status_and_model_status_carry_variants() {
        // ws/variants: the status frame carries the active variant
        // and daemon.status entries carry the defined variant names;
        // both stay optional for older peers.
        let mut status_value = fixture("status.json");
        status_value["variant"] = serde_json::json!("cheap");
        let status: Status = serde_json::from_value(status_value).expect("status with variant");
        assert_eq!(status.variant.as_deref(), Some("cheap"));
        let written = serde_json::to_value(&status).expect("serialise status");
        assert_eq!(written["variant"], serde_json::json!("cheap"));

        let models: DaemonStatusRes = serde_json::from_value(serde_json::json!({
            "pid": 1, "version": "t", "uptime_s": 0, "clients": 0,
            "active_cores": 0,
            "models": [
                {"ref": "p1/m1", "autocompact_at_tokens": 1,
                 "prompt_caching": true, "vision": false, "pdf": false,
                 "variants": ["cheap", "fast"]}
            ]
        }))
        .expect("parse daemon status with variants");
        assert_eq!(models.models[0].variants, vec!["cheap", "fast"]);
        let written = serde_json::to_value(&models).expect("serialise daemon status");
        assert_eq!(
            written["models"][0]["variants"],
            serde_json::json!(["cheap", "fast"])
        );
    }

    #[test]
    fn diff_and_checkpoint_frames_round_trip() {
        let req: SessionDiffReq = serde_json::from_value(serde_json::json!({ "turn_id": "t-1" }))
            .expect("parse diff req");
        assert_eq!(req.turn_id.as_deref(), Some("t-1"));
        assert_eq!(req.from_seq, None);
        let empty: SessionDiffReq =
            serde_json::from_value(serde_json::json!({})).expect("parse empty diff req");
        assert_eq!(empty, SessionDiffReq::default());
        let res = SessionDiffRes {
            from_checkpoint: "ck-1".to_owned(),
            to_checkpoint: "working".to_owned(),
            files: vec![SessionDiffFile {
                path: "a.txt".to_owned(),
                status: crate::core::DiffStatus::Modified,
                old_path: None,
                binary: false,
                additions: 1,
                deletions: 1,
                hunks: vec![SessionDiffHunk {
                    old_start: 1,
                    old_lines: 1,
                    new_start: 1,
                    new_lines: 1,
                    lines: vec![SessionDiffLine {
                        kind: SessionDiffLineKind::Added,
                        text: "new".to_owned(),
                        old_lineno: None,
                        new_lineno: Some(1),
                    }],
                }],
            }],
            file_count: 1,
            additions: 1,
            deletions: 1,
            truncated: false,
        };
        let value = serde_json::to_value(&res).expect("serialise diff res");
        assert_eq!(value["files"][0]["hunks"][0]["lines"][0]["kind"], "added");
        let back: SessionDiffRes = serde_json::from_value(value).expect("parse diff res");
        assert_eq!(back, res);
        let rewind: SessionCheckpointRewindReq =
            serde_json::from_value(serde_json::json!({ "checkpoint_id": "ck-1" }))
                .expect("parse rewind req");
        assert_eq!(rewind.fork_seq, None);
        assert!(!rewind.force);
    }
    #[test]
    fn job_frames_round_trip() {
        // Jobs/shell repair: the appended client catalogue
        // shapes survive a serde round trip, and a jobs.list
        // request body may be empty.
        let job = JobInfo {
            id: "p3".to_owned(),
            kind: JobKind::Shell,
            state: JobState::Finished,
            command: "bash -c echo hi".to_owned(),
            argv: vec!["bash".to_owned(), "-c".to_owned(), "echo hi".to_owned()],
            name: None,
            cwd: "/tmp".to_owned(),
            pid: 0,
            started_at: "2026-01-01T00:00:00.000Z".to_owned(),
            finished_at: Some("2026-01-01T00:00:01.000Z".to_owned()),
            exit: Some(JobExit {
                exit_code: Some(0),
                signal: None,
                timed_out: false,
                killed: false,
                dropped_bytes: 0,
                tail: String::new(),
            }),
        };
        let value = serde_json::to_value(&job).expect("serialise job");
        let parsed: JobInfo = serde_json::from_value(value).expect("parse job");
        assert_eq!(parsed, job);
        let parsed: SessionJobsListReq =
            serde_json::from_value(serde_json::json!({})).expect("empty list req");
        assert_eq!(parsed, SessionJobsListReq::default());
        let list = SessionJobsListRes { jobs: vec![job] };
        let value = serde_json::to_value(&list).expect("serialise list");
        let parsed: SessionJobsListRes = serde_json::from_value(value).expect("parse list");
        assert_eq!(parsed.jobs.len(), 1);
        assert_eq!(parsed.jobs[0].kind, JobKind::Shell);
        let run: SessionShellRunReq =
            serde_json::from_value(serde_json::json!({"command": "echo hi"}))
                .expect("shell run req");
        assert_eq!(run.command, "echo hi");
        assert_eq!(run.timeout_ms, 0);
    }

    #[test]
    fn session_editing_frames_round_trip() {
        // Session editing: rename/archive/unarchive/delete wire
        // shapes, and `archived_at` defaulting on older metas.
        let req: SessionRenameReq =
            serde_json::from_value(serde_json::json!({"title": "ship it"})).expect("parse rename");
        assert_eq!(req.title, "ship it");
        let res = SessionDeleteRes {
            sid: "01JAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            deleted: true,
            warnings: Vec::new(),
        };
        let parsed: SessionDeleteRes =
            serde_json::from_value(serde_json::to_value(&res).expect("serialise")).expect("parse");
        assert_eq!(parsed, res);

        let mut meta_value = fixture("session-meta.json");
        let meta: SessionMeta = serde_json::from_value(meta_value.clone()).expect("v1 meta parses");
        assert!(meta.archived_at.is_none());
        meta_value["archived_at"] = serde_json::json!("2026-12-13T00:00:00.000Z");
        let meta: SessionMeta =
            serde_json::from_value(meta_value.clone()).expect("archived meta parses");
        assert_eq!(
            meta.archived_at.as_deref(),
            Some("2026-12-13T00:00:00.000Z")
        );
        assert_eq!(serde_json::to_value(&meta).expect("serialise"), meta_value);

        let list: SessionListReq =
            serde_json::from_value(serde_json::json!({"limit": 10})).expect("parse list req");
        assert!(!list.include_archived);
        let list: SessionListReq =
            serde_json::from_value(serde_json::json!({"limit": 10, "include_archived": true}))
                .expect("parse list req with archived");
        assert!(list.include_archived);
    }
    #[test]
    fn search_and_usage_frames_round_trip() {
        // ws/search-usage: the appended shapes survive serde,
        // an absent limit/query defaults sensibly, and usage
        // derived from no status is the honest unknown shape.
        assert_eq!(SESSION_FILES_SEARCH, "session.files.search");
        assert_eq!(SESSION_USAGE, "session.usage");
        let req: SessionFilesSearchReq =
            serde_json::from_value(serde_json::json!({"query": "st"})).expect("parse search req");
        assert_eq!(req.query, "st");
        assert_eq!(req.limit, None);
        let empty: SessionFilesSearchReq =
            serde_json::from_value(serde_json::json!({})).expect("parse empty search req");
        assert_eq!(empty, SessionFilesSearchReq::default());
        let res = SessionFilesSearchRes {
            paths: vec!["src/main.rs".to_owned()],
            truncated: false,
        };
        let value = serde_json::to_value(&res).expect("serialise search res");
        let back: SessionFilesSearchRes = serde_json::from_value(value).expect("parse search res");
        assert_eq!(back, res);

        let unknown = SessionUsageRes::from_status(None);
        assert!(!unknown.known);
        assert_eq!(unknown.provider, None);
        assert_eq!(unknown.context_tokens, None);
        assert_eq!(unknown.context_limit, None);
        assert_eq!(unknown.cost_usd, None);
        let value = serde_json::to_value(&unknown).expect("serialise unknown usage");
        assert_eq!(value["known"], false);
        assert_eq!(value["context_tokens"], serde_json::Value::Null);
        let back: SessionUsageRes = serde_json::from_value(value).expect("parse unknown usage");
        assert_eq!(back, unknown);

        let mut status: Status = serde_json::from_value(fixture("status.json")).expect("status");
        status.cost_usd = Some(1.5);
        let usage = SessionUsageRes::from_status(Some(&status));
        assert!(usage.known);
        assert_eq!(usage.provider.as_deref(), Some(status.provider.as_str()));
        assert_eq!(usage.context_tokens, Some(status.context_tokens));
        assert_eq!(usage.context_limit, Some(status.context_limit));
        assert_eq!(usage.input_tokens_total, Some(status.input_tokens_total));
        assert_eq!(usage.cost_usd, Some(1.5));
        let value = serde_json::to_value(&usage).expect("serialise usage");
        let back: SessionUsageRes = serde_json::from_value(value).expect("parse usage");
        assert_eq!(back, usage);
        // Known but unpriced stays known, with a null cost.
        status.cost_usd = None;
        let unpriced = SessionUsageRes::from_status(Some(&status));
        assert!(unpriced.known);
        assert_eq!(unpriced.cost_usd, None);
    }
}

// -----------------------------------------------------------------
// Directory-keyed catalogs (client -> daemon requests).
//
// Clients that build a new session ask for the agent and MCP
// catalogs of a directory before any session exists. The daemon
// answers from a session-less catalog core for that directory
// (docs/design/catalog-core.md). The results are the same shapes
// as the session-scoped requests: `SessionAgentsListRes` and
// `SessionMcpListRes`. A catalog answer creates no session and
// writes nothing to any event log.
// -----------------------------------------------------------------

/// `catalog.agents.list` request frame type (directory-keyed).
pub const CATALOG_AGENTS_LIST: &str = "catalog.agents.list";
/// `catalog.mcp.list` request frame type (directory-keyed).
pub const CATALOG_MCP_LIST: &str = "catalog.mcp.list";

/// Body of a directory-keyed catalog request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogDirectoryReq {
    /// Absolute path of the directory whose catalog is wanted.
    pub directory: String,
}

/// `catalog.commands.list` request frame type (directory-keyed). The
/// reply carries a `CommandsNotif`-shaped result, `{"commands": [...]}`,
/// taken from the catalog core's ready frame.
pub const CATALOG_COMMANDS_LIST: &str = "catalog.commands.list";
