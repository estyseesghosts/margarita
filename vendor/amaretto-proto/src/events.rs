//! Event log kinds and payloads (task I-07), plus the IR block JSON
//! shared with task I-10.
//!
//! An event is a committed, immutable, sequenced record. `seq` is
//! assigned by the daemon, strictly increasing by 1 per session.
//! Adding a kind means editing `docs/00-INIT.md` task I-07 first.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt;

/// Core-authored event kind: the user's input.
pub const USER_MESSAGE: &str = "user-message";
/// Core-authored event kind: a turn is starting.
pub const TURN_STARTED: &str = "turn-started";
/// Core-authored event kind: one completed model response.
pub const ASSISTANT_MESSAGE: &str = "assistant-message";
/// Core-authored event kind: tool execution is about to begin.
pub const TOOL_STARTED: &str = "tool-started";
/// Core-authored event kind: an approval was requested.
pub const APPROVAL_REQUESTED: &str = "approval-requested";
/// Core-authored event kind: an approval was resolved.
pub const APPROVAL_RESOLVED: &str = "approval-resolved";
/// Core-authored event kind: a tool call's single result.
pub const TOOL_RESULT: &str = "tool-result";
/// Core-authored event kind: a turn ended.
pub const TURN_ENDED: &str = "turn-ended";
/// Core-authored event kind: context was compacted.
pub const COMPACTION: &str = "compaction";
/// Core-authored event kind: model or permission mode changed.
pub const CONFIG_CHANGED: &str = "config-changed";
/// Core-authored event kind: a persistent user-visible notice.
pub const NOTICE: &str = "notice";
/// Core-authored event kind: a note injected into the conversation
/// at a step boundary (CT-04).
pub const TURN_NOTE: &str = "turn-note";
/// Core-authored event kind: a long-lived resource started.
pub const RESOURCE_STARTED: &str = "resource-started";
/// Core-authored event kind: a long-lived resource ended.
pub const RESOURCE_ENDED: &str = "resource-ended";
/// Core-authored event kind: a skill was invoked.
pub const SKILL_INVOKED: &str = "skill-invoked";
/// Core-authored event kind: an MCP server changed state.
pub const MCP_SERVER_STATE: &str = "mcp-server-state";
/// Core-authored event kind: a question was put to the user (CT-09).
pub const QUESTION_ASKED: &str = "question-asked";
/// Core-authored event kind: a question was answered (CT-09).
pub const QUESTION_ANSWERED: &str = "question-answered";
/// Core-authored event kind: a registered wait resolved (CT-09).
pub const WAIT_RESOLVED: &str = "wait-resolved";
/// Core-authored event kind: a nested script call started (CT-09).
pub const SCRIPT_CALL_STARTED: &str = "script-call-started";
/// Core-authored event kind: a nested script call finished (CT-09).
pub const SCRIPT_CALL_RESULT: &str = "script-call-result";
/// Core-authored event kind: a working-tree checkpoint (CT-09).
pub const CHECKPOINT: &str = "checkpoint";
/// Core-authored event kind: files were restored to a checkpoint.
pub const UNDO: &str = "undo";
/// Core-authored event kind: the session was rewound by forking.
pub const REWIND: &str = "rewind";
/// Core-authored event kind: a plan was proposed (CT-09).
pub const PLAN_PROPOSED: &str = "plan-proposed";
/// Core-authored event kind: a plan was resolved (CT-09).
pub const PLAN_RESOLVED: &str = "plan-resolved";
/// Daemon-authored event kind: a core process started.
pub const SYS_CORE_STARTED: &str = "sys.core-started";
/// Daemon-authored event kind: a core process exited.
pub const SYS_CORE_EXITED: &str = "sys.core-exited";
/// Daemon-authored event kind: this session was forked (CT-04).
pub const SYS_FORKED: &str = "sys.forked";

/// Prefix of plugin-defined event kinds (`plugin.<name>.<x>`).
pub const PLUGIN_KIND_PREFIX: &str = "plugin.";

/// One committed event on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Session-local sequence number, starting at 1.
    pub seq: i64,
    /// RFC 3339 UTC timestamp with milliseconds.
    pub ts: String,
    /// Event kind (see the `*_MESSAGE`/`*_RESULT` constants above).
    pub kind: String,
    /// Kind-specific payload object.
    pub payload: Value,
}

/// Model token usage. Missing fields are stored as 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens (uncached).
    #[serde(default)]
    pub input_tokens: i64,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: i64,
    /// Cache-read input tokens.
    #[serde(default)]
    pub cache_read_input_tokens: i64,
    /// Cache-creation input tokens.
    #[serde(default)]
    pub cache_creation_input_tokens: i64,
}

/// Notice severity, as used by `notice` events and frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    /// Informational.
    Info,
    /// A warning.
    Warn,
    /// An error.
    Error,
}

impl NoticeLevel {
    /// Returns the wire string (`"info"`, `"warn"` or `"error"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for NoticeLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One approval choice shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptChoice {
    /// Choice identifier (`approve_once`, `approve_session`, `deny`).
    pub id: String,
    /// Single key that selects it (`y`, `a`, `n`).
    pub key: String,
    /// Human-readable label (`Allow once`).
    pub label: String,
}

/// The opaque part of a reasoning block: the producing provider and
/// the original wire block, verbatim. Must round-trip unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningOpaque {
    /// Provider that produced the block.
    pub provider: String,
    /// Original wire block, verbatim.
    pub data: Value,
}

/// One IR block as stored in event `content` arrays (task I-10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IrBlock {
    /// A text block. Non-empty in stored assistant messages.
    Text {
        /// The text.
        text: String,
    },
    /// A reasoning/thinking block.
    Reasoning {
        /// Plain-text rendering (may be empty for redacted blocks).
        text: String,
        /// Provider + verbatim wire data.
        opaque: ReasoningOpaque,
    },
    /// A tool call. `input` is always a JSON object; `input_raw` is
    /// present only when the streamed JSON failed to parse.
    ToolCall {
        /// Tool call id (sanitised by the core).
        id: String,
        /// Tool name.
        name: String,
        /// Parsed JSON input object.
        input: Value,
        /// Raw streamed JSON, only when parsing failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_raw: Option<String>,
    },
    /// An image block (CT-07): a blob reference, never the bytes.
    Image {
        /// Blob handle.
        blob: String,
        /// One of the allowed image media types.
        media_type: String,
        /// Original file name.
        #[serde(default)]
        name: Option<String>,
        /// Width in pixels.
        #[serde(default)]
        width: Option<u32>,
        /// Height in pixels.
        #[serde(default)]
        height: Option<u32>,
    },
    /// A document block (CT-07), currently always a PDF.
    Document {
        /// Blob handle.
        blob: String,
        /// `application/pdf`.
        media_type: String,
        /// Original file name.
        #[serde(default)]
        name: Option<String>,
        /// Document title.
        #[serde(default)]
        title: Option<String>,
    },
}

/// Content of a `tool-result`: v1 text, or a block list (CT-07).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolResultContent {
    /// Plain text (v1).
    Text(String),
    /// IR blocks: text, image and document only.
    Blocks(Vec<IrBlock>),
}

impl ToolResultContent {
    /// The concatenated text of every text block (or the plain text).
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    IrBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

/// Payload of a `user-message` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserMessagePayload {
    /// Content blocks (v1: exactly one text block).
    pub content: Vec<IrBlock>,
    /// True only for steering messages typed while a turn ran
    /// (CT-09, INV-26); omitted when false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub steer: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Payload of a `turn-started` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStartedPayload {
    /// Turn id (`t-` followed by 16 lowercase hex characters).
    pub turn_id: String,
    /// What started the turn: `input`, `continue` or `wake`
    /// (CT-09).
    pub trigger: String,
    /// The wait that woke this turn; present only for a wake
    /// with a `wait_id` (CT-09, INV-28), omitted otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
}

/// Payload of an `assistant-message` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessagePayload {
    /// Provider that produced the message.
    pub provider: String,
    /// Model that produced the message.
    pub model: String,
    /// Message id (`m-` plus 16 lowercase hex), generated when the
    /// response started; the preceding `stream.start` live frame
    /// carried the same value. Absent on old payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Content blocks in order.
    pub content: Vec<IrBlock>,
    /// Stop reason (`end_turn`, `tool_use`, ... or a raw other string).
    pub stop_reason: String,
    /// Token usage.
    #[serde(default)]
    pub usage: Usage,
    /// Whether this message was salvaged from an interrupted turn.
    #[serde(default)]
    pub interrupted: bool,
    /// The provider's final usage object exactly as received (CT-04),
    /// kept for diagnostics. Readers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_raw: Option<Value>,
    /// Hex SHA-256 over the canonical request body without tail
    /// blocks (CT-09); omitted on Phase 2 payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_sha256: Option<String>,
    /// Hex SHA-256 of the tail context, or null when there was
    /// no tail (CT-09). Serialises as explicit null, like the
    /// other Phase 3 explicit-null fields.
    #[serde(default)]
    pub tail_sha256: Option<String>,
    /// Blob handle of the stored request, present only when
    /// `debug.store_requests` is on (CT-09).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_blob: Option<String>,
}

/// UI description of a tool execution about to start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStartedUi {
    /// Short title (for example `Shell`).
    pub title: String,
    /// One-line summary (for example the command).
    pub summary: String,
}

/// Payload of a `tool-started` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStartedPayload {
    /// The tool call id.
    pub tool_call_id: String,
    /// Tool name.
    pub name: String,
    /// UI title and summary.
    pub ui: ToolStartedUi,
}

/// Payload of an `approval-requested` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequestedPayload {
    /// Prompt id (`p-` followed by 16 lowercase hex characters).
    pub prompt_id: String,
    /// The tool call awaiting approval.
    pub tool_call_id: String,
    /// Prompt title.
    pub title: String,
    /// Prompt detail (the subject, usually).
    pub detail: String,
    /// Available choices.
    pub choices: Vec<PromptChoice>,
    /// Classifier verdict, present when consulted (CT-09).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier: Option<ClassifierInfo>,
}

/// A command-classifier verdict stored on an approval (CT-09).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierInfo {
    /// Rule category (for example `network`).
    pub category: String,
    /// Confidence in the category, 0.0 to 1.0.
    pub confidence: f64,
    /// Human-readable reasons for the verdict.
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// Payload of an `approval-resolved` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalResolvedPayload {
    /// Prompt id.
    pub prompt_id: String,
    /// The tool call that was approved or denied.
    pub tool_call_id: String,
    /// `approve_once`, `approve_session`, `deny` or `cancelled`.
    pub choice: String,
}

/// UI body of a `tool-result` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResultUi {
    /// One-line summary (for example `exit 0 · 312 lines`).
    #[serde(default)]
    pub summary: String,
    /// Body kind: `none`, `text` or `diff`.
    #[serde(default = "default_body_kind")]
    pub body_kind: String,
    /// Rendered body (a diff or text excerpt), possibly empty.
    #[serde(default)]
    pub body: String,
    /// Structured file changes (Z2), in the same shape `session.diff`
    /// returns. Empty for tools that send none; `body` stays the
    /// rendered text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diff: Vec<crate::client::SessionDiffFile>,
    /// The child session an agent launch started. Set only on the agent
    /// tool's result; a client keys that child's later background result
    /// by it. Omitted for every other tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_session: Option<String>,
    /// True when an agent launch returned while its child keeps running.
    /// Omitted when false, so other tools' results are unchanged.
    #[serde(default, skip_serializing_if = "is_false")]
    pub background: bool,
}

fn default_body_kind() -> String {
    "none".to_owned()
}

/// Payload of a `tool-result` event. Exactly one per tool call, ever.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultPayload {
    /// The tool call id.
    pub tool_call_id: String,
    /// Tool name.
    pub name: String,
    /// Preview content shown to the model: text or a block list.
    pub content: ToolResultContent,
    /// Whether the tool reported an error.
    pub is_error: bool,
    /// Blob handle for the full content, if spilled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    /// Whether this result was synthesised (recovery/interrupt).
    #[serde(default)]
    pub synthetic: bool,
    /// Wall-clock execution time.
    #[serde(default)]
    pub duration_ms: i64,
    /// UI summary/body.
    pub ui: ToolResultUi,
}

/// Payload of a `turn-ended` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEndedPayload {
    /// Turn id.
    pub turn_id: String,
    /// Why the turn ended (`end_turn`, `interrupted`, `error`,
    /// `waiting`, `budget`, `stuck` or `forked` in Phase 3).
    pub reason: String,
    /// Optional detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The registered wait; present only when the reason is
    /// `waiting` (CT-09, INV-28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<crate::core::WaitSpec>,
}

/// Payload of a `compaction` event, v1 or v2 (CT-04).
///
/// v1 (no `v` key): messages from `cut_seq` onwards are kept.
/// v2: the events in `range` are replaced by the summary plus the
/// rehydration entries. The log itself is never rewritten.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionPayload {
    /// Payload version; absent means v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u32>,
    /// `full` or `partial` (v2 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Summarised event range (v2 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<CompactionRange>,
    /// The summary text.
    pub summary: String,
    /// v1: seq of the assistant-message kept as the new head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_seq: Option<i64>,
    /// v2: optional focus the user asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    /// v2: fresh state restored from disk, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rehydration: Vec<RehydrationEntry>,
    /// Estimated tokens before compaction.
    pub tokens_before_est: i64,
    /// Provider that produced the summary.
    pub provider: String,
    /// Model that produced the summary.
    pub model: String,
    /// Usage of the summarisation request.
    #[serde(default)]
    pub usage: Usage,
}

/// The event range a v2 compaction replaces (CT-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionRange {
    /// First summarised seq.
    pub from_seq: i64,
    /// Last summarised seq.
    pub to_seq: i64,
}

/// One rehydrated item stored in a v2 compaction event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RehydrationEntry {
    /// `file`, `file_ref`, `skill`, `git_status` or `note`.
    pub kind: String,
    /// Short title.
    pub title: String,
    /// Stored text (never re-read from disk during projection).
    pub text: String,
    /// Where the text came from, when it has a source.
    #[serde(default)]
    pub source: String,
}

/// Payload of a `turn-note` event (CT-04): a note injected into the
/// conversation at a step boundary. History projects it as user-role
/// text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnNotePayload {
    /// `bg-shell`, `subagent`, `mcp`, `system` or `context`. A
    /// `context` note carries a lazily loaded memory file (CLAUDE.md,
    /// AGENTS.md or a rules file) with `ref` the file's absolute path
    /// and `text` the file wrapped in `<context-file path="...">`.
    pub source: String,
    /// Reference (process id, child sid, server name), when any.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The note text.
    pub text: String,
    /// Finished child agent's label, for a `subagent` note (Z4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Finished child's session id, for a `subagent` note (Z4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    /// Outcome of the child's finished turn (its `turn-ended` reason),
    /// for a `subagent` note (Z4). Clients read this, not the prose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// Payload of a `resource-started` event (CT-04).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceStartedPayload {
    /// `proc`, `child` or `worktree` (CT-09; a worktree's id is
    /// the child sid and its detail is {path, branch,
    /// base_commit}).
    pub kind: String,
    /// Process id or child sid.
    pub id: String,
    /// Human name.
    pub name: String,
    /// The tool call that started it, if any.
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// Extra details (mode, argv, background, role, server, ...).
    #[serde(default)]
    pub detail: Value,
}

/// Payload of a `resource-ended` event (CT-04).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceEndedPayload {
    /// `proc` or `child`.
    pub kind: String,
    /// Process id or child sid.
    pub id: String,
    /// `exited`, `killed`, `stopped` or `failed`.
    pub outcome: String,
    /// Extra details.
    #[serde(default)]
    pub detail: Value,
}

/// Payload of a `skill-invoked` event (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInvokedPayload {
    /// Skill name.
    pub name: String,
    /// Absolute path of its SKILL.md.
    pub source: String,
    /// SHA-256 of the body.
    pub body_sha256: String,
    /// `tool` or `command`.
    pub via: String,
}

/// Payload of an `mcp-server-state` event (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatePayload {
    /// Server name.
    pub server: String,
    /// `starting`, `ready`, `failed` or `stopped`.
    pub state: String,
    /// Failure or other detail.
    #[serde(default)]
    pub detail: Option<String>,
    /// Number of tools after a successful start.
    #[serde(default)]
    pub tool_count: Option<u64>,
}

/// Payload of a `question-asked` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAskedPayload {
    /// Prompt id (`p-` followed by 16 lowercase hex).
    pub prompt_id: String,
    /// The `ask_user` tool call id.
    pub tool_call_id: String,
    /// The question text.
    pub question: String,
    /// Available choices (`c1`..`c9`); may be empty only when
    /// `allow_text` is true.
    #[serde(default)]
    pub choices: Vec<PromptChoice>,
    /// Whether a free-text answer is allowed.
    pub allow_text: bool,
    /// Seconds before the question times out, or null for
    /// never (CT-09).
    #[serde(default)]
    pub timeout_s: Option<i64>,
}

/// Payload of a `question-answered` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnsweredPayload {
    /// Prompt id.
    pub prompt_id: String,
    /// The `ask_user` tool call id.
    pub tool_call_id: String,
    /// `c1`..=`c9`, `__text`, `__timeout` or `__cancelled`.
    pub choice: String,
    /// Free text for `__text`, otherwise null.
    #[serde(default)]
    pub text: Option<String>,
    /// `user`, `timeout` or `cancelled`.
    pub by: String,
}

/// Payload of a `wait-resolved` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitResolvedPayload {
    /// The wait that resolved.
    pub wait_id: String,
    /// `satisfied`, `timeout`, `cancelled` or `superseded`.
    pub outcome: String,
    /// What happened, in the core's words.
    #[serde(default)]
    pub detail: String,
}

/// Payload of a `script-call-started` event (CT-09). Nested
/// calls are never `tool-started` (decision D4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptCallStartedPayload {
    /// The parent (`execute`) tool call id.
    pub parent_call_id: String,
    /// Script run id (`s-` followed by 16 lowercase hex).
    pub script_id: String,
    /// Nested call id (`sc-<n>`), unique per script.
    pub call_id: String,
    /// Catalogue tool name.
    pub name: String,
    /// UI title and summary.
    pub ui: ToolStartedUi,
}

/// Payload of a `script-call-result` event (CT-09). Nested
/// calls are never `tool-result` (decision D4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptCallResultPayload {
    /// The parent (`execute`) tool call id.
    pub parent_call_id: String,
    /// Script run id.
    pub script_id: String,
    /// Nested call id (`sc-<n>`).
    pub call_id: String,
    /// Catalogue tool name.
    pub name: String,
    /// Whether the nested call failed.
    pub is_error: bool,
    /// Result preview text (at most 16 KiB, truncated with a
    /// marker by the writer).
    #[serde(default)]
    pub content: String,
    /// Whether this result was synthesised (recovery).
    #[serde(default)]
    pub synthetic: bool,
    /// Wall-clock execution time.
    #[serde(default)]
    pub duration_ms: i64,
    /// UI summary/body.
    pub ui: ToolResultUi,
}

/// Payload of a `checkpoint` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointPayload {
    /// Checkpoint id (`ck-...`).
    pub checkpoint_id: String,
    /// Git tree hash of the snapshot.
    pub tree: String,
    /// Why the checkpoint was taken.
    pub reason: String,
    /// Turn the checkpoint belongs to, or null.
    #[serde(default)]
    pub turn_id: Option<String>,
    /// Step within the turn, or null.
    #[serde(default)]
    pub step: Option<i64>,
    /// Whether the tree changed since the previous checkpoint.
    pub changed: bool,
    /// Files skipped (too large or unreadable).
    pub skipped: i64,
}

/// Payload of an `undo` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoPayload {
    /// Checkpoint restored from.
    pub from_checkpoint: String,
    /// Checkpoint whose tree was restored.
    pub to_checkpoint: String,
    /// Fresh checkpoint of the pre-undo tree, or null.
    #[serde(default)]
    pub new_checkpoint: Option<String>,
    /// Restored paths.
    #[serde(default)]
    pub restored: Vec<String>,
    /// Deleted paths.
    #[serde(default)]
    pub deleted: Vec<String>,
    /// Conflicting paths (restored anyway when `forced`).
    #[serde(default)]
    pub conflicts: Vec<String>,
    /// Whether conflicts were overridden.
    #[serde(default)]
    pub forced: bool,
    /// True for a redo (the inverse direction).
    #[serde(default)]
    pub redo: bool,
}

fn default_rewind_v() -> i64 {
    1
}

/// Payload of a `rewind` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindPayload {
    /// Turn rewound to.
    pub to_turn_id: String,
    /// Fork point seq in the source session.
    pub fork_seq: i64,
    /// New forked session id, or null when nothing was forked.
    #[serde(default)]
    pub new_sid: Option<String>,
    /// Checkpoint restored in the new session, or null.
    #[serde(default)]
    pub restored_checkpoint: Option<String>,
    /// Conflicting paths.
    #[serde(default)]
    pub conflicts: Vec<String>,
    /// Payload version. The core writes `"v": 1` on every
    /// rewind event (CT-09); absent in older recorded payloads
    /// of other shapes, it parses as 1.
    #[serde(default = "default_rewind_v")]
    pub v: i64,
}

/// Payload of a `plan-proposed` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanProposedPayload {
    /// Plan id (`pl-` followed by 16 lowercase hex).
    pub plan_id: String,
    /// Plan text (at most 64 KiB).
    pub text: String,
    /// The proposing tool call id.
    pub tool_call_id: String,
}

/// Payload of a `plan-resolved` event (CT-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanResolvedPayload {
    /// Plan id.
    pub plan_id: String,
    /// `approve_auto`, `approve_ask`, `revise`, `reject`,
    /// `__timeout` or `__cancelled`.
    pub choice: String,
    /// Free text (a revision request), or null.
    #[serde(default)]
    pub text: Option<String>,
}

/// Payload of a `sys.forked` event (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysForkedPayload {
    /// Source session id.
    pub parent_sid: String,
    /// Fork point seq in the source.
    pub at_seq: i64,
}

/// The seq of a turn boundary: the last `turn-ended` seq, or 0 for an
/// empty session (CT-04 §8).
#[must_use]
pub fn last_turn_boundary(events: &[Event]) -> i64 {
    events
        .iter()
        .rev()
        .find(|event| event.kind == TURN_ENDED)
        .map_or(0, |event| event.seq)
}

/// Payload of a `config-changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigChangedPayload {
    /// New `provider/model`, if the model changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// New permission mode, if it changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// New agent definition name, if it changed (CT-09).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// New mode of operation, if it changed (CT-09).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moo: Option<String>,
}

/// Payload of a `notice` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticePayload {
    /// Severity.
    pub level: NoticeLevel,
    /// Message text.
    pub text: String,
}

/// Payload of a `sys.core-started` event (daemon-authored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysCoreStartedPayload {
    /// Core process pid.
    pub pid: i64,
}

/// Payload of a `sys.core-exited` event (daemon-authored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysCoreExitedPayload {
    /// Exit code, when the core exited normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// Signal number, when the core was killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i64>,
    /// Whether a turn was running at the time.
    pub during_turn: bool,
}

/// Which invariant a [`Violation`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolationKind {
    /// INV-01: `seq` gap, duplicate, or non-increasing.
    SeqGap,
    /// INV-02: a tool call has more than one `tool-result`.
    DuplicateToolResult,
    /// A `tool-result` names a tool call no assistant message made.
    OrphanToolResult,
    /// INV-03: a result is logged after the next assistant message.
    LateToolResult,
    /// INV-04: a turn-started has no (or two) matching turn-ended.
    TurnMismatch,
    /// INV-05: `compaction.cut_seq` does not name an assistant-message.
    BadCutSeq,
    /// INV-21: a resource ended twice, or ended without starting.
    ResourceEnded,
    /// INV-22: a v2 compaction range is invalid.
    BadCompactionRange,
    /// INV-23: a `turn-note` outside a turn.
    TurnNoteOutsideTurn,
    /// INV-24: a nested script call has no (or a duplicate)
    /// `script-call-result` once its parent call closed.
    ScriptCallUnpaired,
    /// INV-24: a nested script call got a second result.
    DuplicateScriptCallResult,
    /// INV-25: a nested script call lies outside its parent
    /// call's `tool-started`..`tool-result` span.
    ScriptCallOutsideParent,
    /// INV-26: a steering `user-message` outside a turn.
    SteerOutsideTurn,
    /// INV-27: a question has no (or a duplicate) answer once
    /// its turn ended.
    QuestionUnpaired,
    /// INV-28: a wake turn without a prior waiting turn-end and
    /// wait-resolved for its wait, or with a turn still open.
    BadWakeTurn,
    /// INV-29: a payload string contains the tail-context
    /// marker (the tail must never be logged, D8).
    TailContextLeaked,
    /// A known kind's payload did not parse into its struct.
    MalformedPayload,
}

/// One broken event-log invariant found by [`check_invariants`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The invariant that was violated.
    pub kind: ViolationKind,
    /// Seq of the offending event, when known.
    pub seq: Option<i64>,
    /// Human-readable explanation.
    pub message: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.seq {
            Some(seq) => write!(f, "event {seq}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

fn parse<T>(event: &Event, violations: &mut Vec<Violation>) -> Option<T>
where
    T: serde::de::DeserializeOwned,
{
    match serde_json::from_value::<T>(event.payload.clone()) {
        Ok(payload) => Some(payload),
        Err(err) => {
            violations.push(Violation {
                kind: ViolationKind::MalformedPayload,
                seq: Some(event.seq),
                message: format!("{} payload does not parse: {err}", event.kind),
            });
            None
        }
    }
}

/// Checks invariants 1-5 from task I-07 over one session's events in
/// seq order (INV-01 to INV-05 in `docs/04-...`):
///
/// 1. `seq` is gap-free and strictly increasing (a slice starting
///    above 1 is accepted, so suffixes from `load_last_events` check
///    cleanly);
/// 2. at most one `tool-result` per tool call;
/// 3. a call's results precede the next `assistant-message`;
/// 4. every `turn-started` has exactly one matching `turn-ended`
///    (a log captured mid-crash, before recovery, will report the
///    open turn here — that is the expected signal, not a bug);
/// 5. `compaction.cut_seq` names an `assistant-message`.
///
/// 24. every `script-call-started` has exactly one
///     `script-call-result` once its parent `tool-result`
///     exists, and never a duplicate (INV-24);
/// 25. a nested script call lies between its parent's
///     `tool-started` and `tool-result` (INV-25);
/// 26. a steering `user-message` lies inside a turn (INV-26);
/// 27. every `question-asked` is answered before its turn
///     ends (INV-27);
/// 28. a wake turn follows its waiting `turn-ended` and a
///     `wait-resolved` for the wait (INV-28);
/// 29. no payload string contains the tail-context marker
///     `<session-context` (INV-29).
///
/// Unknown and `plugin.*` kinds are ignored beyond invariants
/// 1 and 29. INV-02 and INV-03 match the exact `tool-result`
/// kind only: `script-call-result` is a nested-call kind and
/// never counts as a tool result (decision D4).
#[must_use]
pub fn check_invariants(events: &[Event]) -> Vec<Violation> {
    // INV-29: no payload string anywhere contains the
    // tail-context marker; the tail is never logged (D8).
    fn contains_tail_marker(value: &Value) -> bool {
        match value {
            Value::String(text) => text.contains("<session-context"),
            Value::Array(items) => items.iter().any(contains_tail_marker),
            Value::Object(map) => map
                .iter()
                .any(|(key, item)| key.contains("<session-context") || contains_tail_marker(item)),
            _ => false,
        }
    }

    let mut violations = Vec::new();

    // INV-01: gap-free, strictly increasing by 1.
    for pair in events.windows(2) {
        let (prev, next) = (&pair[0], &pair[1]);
        if next.seq != prev.seq + 1 {
            violations.push(Violation {
                kind: ViolationKind::SeqGap,
                seq: Some(next.seq),
                message: format!(
                    "seq jumps from {} to {} (expected {})",
                    prev.seq,
                    next.seq,
                    prev.seq + 1
                ),
            });
        }
    }

    // Collect tool calls in order, with their owning message seq and
    // the seq of the following assistant message.
    let mut call_owner: HashMap<String, i64> = HashMap::new();
    let mut following_assistant: HashMap<String, Option<i64>> = HashMap::new();
    let assistant_seqs: Vec<i64> = events
        .iter()
        .filter(|event| event.kind == ASSISTANT_MESSAGE)
        .map(|event| event.seq)
        .collect();
    // Next-assistant map in one reverse pass (b5 P3): the old
    // per-message linear scan was O(A^2) over full logs. Events
    // are in seq order (the seq-jump check above records any
    // disorder), so walking the seqs backwards gives each
    // message's successor directly.
    let mut next_assistant_by_seq: HashMap<i64, Option<i64>> = HashMap::new();
    let mut successor: Option<i64> = None;
    for seq in assistant_seqs.iter().rev() {
        next_assistant_by_seq.insert(*seq, successor);
        successor = Some(*seq);
    }
    for event in events.iter().filter(|e| e.kind == ASSISTANT_MESSAGE) {
        let Some(payload) = parse::<AssistantMessagePayload>(event, &mut violations) else {
            continue;
        };
        let next_assistant = next_assistant_by_seq.get(&event.seq).copied().flatten();
        for block in &payload.content {
            if let IrBlock::ToolCall { id, .. } = block {
                call_owner.insert(id.clone(), event.seq);
                following_assistant.insert(id.clone(), next_assistant);
            }
        }
    }

    // INV-02, INV-03 and orphan results. Matching is on the
    // exact `tool-result` kind only (never by prefix), so
    // `script-call-result` events cannot count here (D4).
    let mut tool_result_seqs: HashMap<String, i64> = HashMap::new();
    for event in events.iter().filter(|e| e.kind == TOOL_RESULT) {
        let Some(payload) = parse::<ToolResultPayload>(event, &mut violations) else {
            continue;
        };
        // One clone of the id: tool_result_seqs doubles as the
        // seen set (its first seq wins, as or_insert did before).
        let already_seen = tool_result_seqs.contains_key(&payload.tool_call_id);
        if !already_seen {
            tool_result_seqs.insert(payload.tool_call_id.clone(), event.seq);
        }
        if already_seen {
            violations.push(Violation {
                kind: ViolationKind::DuplicateToolResult,
                seq: Some(event.seq),
                message: format!(
                    "tool call {} has more than one tool-result",
                    payload.tool_call_id
                ),
            });
        }
        match call_owner.get(&payload.tool_call_id) {
            None => violations.push(Violation {
                kind: ViolationKind::OrphanToolResult,
                seq: Some(event.seq),
                message: format!("tool-result for unknown tool call {}", payload.tool_call_id),
            }),
            Some(owner_seq) if event.seq <= *owner_seq => violations.push(Violation {
                kind: ViolationKind::LateToolResult,
                seq: Some(event.seq),
                message: format!(
                    "tool-result for {} is not after its assistant-message at {}",
                    payload.tool_call_id, owner_seq
                ),
            }),
            Some(_) => {
                if let Some(Some(next_seq)) = following_assistant.get(&payload.tool_call_id)
                    && event.seq >= *next_seq
                {
                    violations.push(Violation {
                        kind: ViolationKind::LateToolResult,
                        seq: Some(event.seq),
                        message: format!(
                            "tool-result for {} at {} is not before the next \
                             assistant-message at {}",
                            payload.tool_call_id, event.seq, next_seq
                        ),
                    });
                }
            }
        }
    }

    // INV-04: turns pair up exactly once. Parsed payloads are
    // kept for INV-28 so each payload parses (and can report
    // malformed) exactly once.
    let mut open_turns: HashMap<String, i64> = HashMap::new();
    let mut turn_starts: Vec<(i64, TurnStartedPayload)> = Vec::new();
    let mut turn_ends: Vec<(i64, TurnEndedPayload)> = Vec::new();
    for event in events {
        match event.kind.as_str() {
            TURN_STARTED => {
                if let Some(payload) = parse::<TurnStartedPayload>(event, &mut violations) {
                    if open_turns
                        .insert(payload.turn_id.clone(), event.seq)
                        .is_some()
                    {
                        violations.push(Violation {
                            kind: ViolationKind::TurnMismatch,
                            seq: Some(event.seq),
                            message: format!(
                                "turn {} started twice without ending",
                                payload.turn_id
                            ),
                        });
                    }
                    turn_starts.push((event.seq, payload));
                }
            }
            TURN_ENDED => {
                if let Some(payload) = parse::<TurnEndedPayload>(event, &mut violations) {
                    if open_turns.remove(&payload.turn_id).is_none() {
                        violations.push(Violation {
                            kind: ViolationKind::TurnMismatch,
                            seq: Some(event.seq),
                            message: format!(
                                "turn-ended for {} without a turn-started",
                                payload.turn_id
                            ),
                        });
                    }
                    turn_ends.push((event.seq, payload));
                }
            }
            _ => {}
        }
    }
    for (turn_id, seq) in open_turns {
        violations.push(Violation {
            kind: ViolationKind::TurnMismatch,
            seq: Some(seq),
            message: format!("turn {turn_id} has no matching turn-ended"),
        });
    }

    // INV-05: compaction cuts land on assistant messages (v1 only).
    let assistant_set: HashSet<i64> = assistant_seqs.iter().copied().collect();
    for event in events.iter().filter(|e| e.kind == COMPACTION) {
        if let Some(payload) = parse::<CompactionPayload>(event, &mut violations) {
            if let Some(cut_seq) = payload.cut_seq
                && !assistant_set.contains(&cut_seq)
            {
                violations.push(Violation {
                    kind: ViolationKind::BadCutSeq,
                    seq: Some(event.seq),
                    message: format!(
                        "compaction cut_seq {cut_seq} does not name an assistant-message"
                    ),
                });
            }
            // INV-22: a v2 range is before the event and well formed.
            if payload.v == Some(2) {
                match payload.range {
                    None => violations.push(Violation {
                        kind: ViolationKind::BadCompactionRange,
                        seq: Some(event.seq),
                        message: "v2 compaction has no range".to_owned(),
                    }),
                    Some(range) => {
                        if range.from_seq > range.to_seq {
                            violations.push(Violation {
                                kind: ViolationKind::BadCompactionRange,
                                seq: Some(event.seq),
                                message: format!(
                                    "compaction range {}..{} has from_seq > to_seq",
                                    range.from_seq, range.to_seq
                                ),
                            });
                        }
                        if range.to_seq >= event.seq {
                            violations.push(Violation {
                                kind: ViolationKind::BadCompactionRange,
                                seq: Some(event.seq),
                                message: format!(
                                    "compaction range ends at {} but the event is at {}",
                                    range.to_seq, event.seq
                                ),
                            });
                        }
                    }
                }
            }
        }
    }

    // INV-21: each started resource ends at most once, and never
    // ends without starting.
    let mut started_resources: HashSet<(String, String)> = HashSet::new();
    let mut ended_resources: HashSet<(String, String)> = HashSet::new();
    for event in events {
        match event.kind.as_str() {
            RESOURCE_STARTED => {
                if let Some(payload) = parse::<ResourceStartedPayload>(event, &mut violations) {
                    started_resources.insert((payload.kind, payload.id));
                }
            }
            RESOURCE_ENDED => {
                if let Some(payload) = parse::<ResourceEndedPayload>(event, &mut violations) {
                    let key = (payload.kind, payload.id);
                    if !started_resources.contains(&key) {
                        violations.push(Violation {
                            kind: ViolationKind::ResourceEnded,
                            seq: Some(event.seq),
                            message: format!(
                                "resource {} {} ended without a resource-started",
                                key.0, key.1
                            ),
                        });
                    } else if !ended_resources.insert(key.clone()) {
                        violations.push(Violation {
                            kind: ViolationKind::ResourceEnded,
                            seq: Some(event.seq),
                            message: format!("resource {} {} ended twice", key.0, key.1),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    // INV-23: turn-note only between turn-started and turn-ended.
    let mut open_turn_count = 0i64;
    for event in events {
        match event.kind.as_str() {
            TURN_STARTED => open_turn_count += 1,
            TURN_ENDED => open_turn_count = (open_turn_count - 1).max(0),
            TURN_NOTE if open_turn_count == 0 => violations.push(Violation {
                kind: ViolationKind::TurnNoteOutsideTurn,
                seq: Some(event.seq),
                message: "turn-note outside a turn".to_owned(),
            }),
            _ => {}
        }
    }

    // INV-24 and INV-25: nested script calls pair by
    // (script_id, call_id) -- call_id counts from 1 per script
    // (CT-03), so the same call_id in two scripts is two calls --
    // and lie inside their parent call's span.
    let mut tool_started_seqs: HashMap<String, i64> = HashMap::new();
    for event in events.iter().filter(|e| e.kind == TOOL_STARTED) {
        if let Some(payload) = parse::<ToolStartedPayload>(event, &mut violations) {
            tool_started_seqs
                .entry(payload.tool_call_id)
                .or_insert(event.seq);
        }
    }
    let mut script_started: Vec<(i64, ScriptCallStartedPayload)> = Vec::new();
    let mut script_result_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut script_result_first: HashMap<(String, String), i64> = HashMap::new();
    for event in events {
        match event.kind.as_str() {
            SCRIPT_CALL_STARTED => {
                if let Some(payload) = parse::<ScriptCallStartedPayload>(event, &mut violations) {
                    script_started.push((event.seq, payload));
                }
            }
            SCRIPT_CALL_RESULT => {
                if let Some(payload) = parse::<ScriptCallResultPayload>(event, &mut violations) {
                    let count = script_result_counts
                        .entry((payload.script_id.clone(), payload.call_id.clone()))
                        .or_insert(0);
                    *count += 1;
                    if *count > 1 {
                        violations.push(Violation {
                            kind: ViolationKind::DuplicateScriptCallResult,
                            seq: Some(event.seq),
                            message: format!(
                                "script call {}/{} has more than one script-call-result",
                                payload.script_id, payload.call_id
                            ),
                        });
                    }
                    script_result_first
                        .entry((payload.script_id, payload.call_id))
                        .or_insert(event.seq);
                }
            }
            _ => {}
        }
    }
    let script_started_ids: HashSet<(&str, &str)> = script_started
        .iter()
        .map(|(_, payload)| (payload.script_id.as_str(), payload.call_id.as_str()))
        .collect();
    for ((script_id, call_id), seq) in &script_result_first {
        if !script_started_ids.contains(&(script_id.as_str(), call_id.as_str())) {
            violations.push(Violation {
                kind: ViolationKind::ScriptCallUnpaired,
                seq: Some(*seq),
                message: format!(
                    "script-call-result for {script_id}/{call_id} has no script-call-started"
                ),
            });
        }
    }
    for (seq, payload) in &script_started {
        // INV-24 (missing): a violation only once the parent
        // call closed (`tool-result` logged), the same
        // closed-by-a-later-marker rule INV-02 uses.
        let script_key = (payload.script_id.clone(), payload.call_id.clone());
        if script_result_counts.get(&script_key).copied().unwrap_or(0) == 0
            && tool_result_seqs.contains_key(&payload.parent_call_id)
        {
            violations.push(Violation {
                kind: ViolationKind::ScriptCallUnpaired,
                seq: Some(*seq),
                message: format!(
                    "script call {}/{} (parent {}) has no script-call-result",
                    payload.script_id, payload.call_id, payload.parent_call_id
                ),
            });
        }
        // INV-25: tool-started(parent) < started < tool-result(parent).
        let parent_start = tool_started_seqs.get(&payload.parent_call_id);
        let parent_result = tool_result_seqs.get(&payload.parent_call_id);
        let inside = matches!(
            (parent_start, parent_result),
            (Some(start), Some(result)) if *start < *seq && *seq < *result
        );
        if !inside {
            violations.push(Violation {
                kind: ViolationKind::ScriptCallOutsideParent,
                seq: Some(*seq),
                message: format!(
                    "script call {} at {seq} is not between tool-started {parent_start:?} \
                     and tool-result {parent_result:?} of parent {}",
                    payload.call_id, payload.parent_call_id
                ),
            });
        }
    }

    // INV-26: steering user-messages lie inside a turn.
    let mut open_turn_count = 0i64;
    for event in events {
        match event.kind.as_str() {
            TURN_STARTED => open_turn_count += 1,
            TURN_ENDED => open_turn_count = (open_turn_count - 1).max(0),
            USER_MESSAGE => {
                if let Some(payload) = parse::<UserMessagePayload>(event, &mut violations)
                    && payload.steer
                    && open_turn_count == 0
                {
                    violations.push(Violation {
                        kind: ViolationKind::SteerOutsideTurn,
                        seq: Some(event.seq),
                        message: "steering user-message outside a turn".to_owned(),
                    });
                }
            }
            _ => {}
        }
    }

    // INV-27: question pairing by prompt_id, with the same
    // closed-by-a-later-marker rule as INV-24 (a later
    // turn-ended without an answer is the violation).
    let mut question_asked: HashMap<String, i64> = HashMap::new();
    let mut question_answer_counts: HashMap<String, usize> = HashMap::new();
    let mut question_answer_first: HashMap<String, i64> = HashMap::new();
    for event in events {
        match event.kind.as_str() {
            QUESTION_ASKED => {
                if let Some(payload) = parse::<QuestionAskedPayload>(event, &mut violations) {
                    question_asked.entry(payload.prompt_id).or_insert(event.seq);
                }
            }
            QUESTION_ANSWERED => {
                if let Some(payload) = parse::<QuestionAnsweredPayload>(event, &mut violations) {
                    let count = question_answer_counts
                        .entry(payload.prompt_id.clone())
                        .or_insert(0);
                    *count += 1;
                    if *count > 1 {
                        violations.push(Violation {
                            kind: ViolationKind::QuestionUnpaired,
                            seq: Some(event.seq),
                            message: format!(
                                "question {} has more than one question-answered",
                                payload.prompt_id
                            ),
                        });
                    }
                    question_answer_first
                        .entry(payload.prompt_id)
                        .or_insert(event.seq);
                }
            }
            _ => {}
        }
    }
    for (prompt_id, seq) in &question_answer_first {
        if !question_asked.contains_key(prompt_id) {
            violations.push(Violation {
                kind: ViolationKind::QuestionUnpaired,
                seq: Some(*seq),
                message: format!("question-answered for {prompt_id} has no question-asked"),
            });
        }
    }
    // Precomputed once (INV-27): the latest turn-ended seq, so
    // each asked question is an O(1) lookup, not a rescan.
    let last_turn_end_seq: Option<i64> = turn_ends.iter().map(|(end_seq, _)| *end_seq).max();
    for (prompt_id, seq) in &question_asked {
        if question_answer_counts.get(prompt_id).copied().unwrap_or(0) == 0
            && last_turn_end_seq.is_some_and(|end_seq| end_seq > *seq)
        {
            violations.push(Violation {
                kind: ViolationKind::QuestionUnpaired,
                seq: Some(*seq),
                message: format!("question {prompt_id} has no question-answered"),
            });
        }
    }

    // INV-28: wake turns. With a wait_id: a prior turn-ended
    // {reason: waiting, wait.wait_id} and a wait-resolved for
    // it between that turn-ended and the wake. Without one
    // (auto-resume): no turn may be open.
    let mut wait_resolved_seqs: HashMap<String, Vec<i64>> = HashMap::new();
    for event in events.iter().filter(|e| e.kind == WAIT_RESOLVED) {
        if let Some(payload) = parse::<WaitResolvedPayload>(event, &mut violations) {
            wait_resolved_seqs
                .entry(payload.wait_id)
                .or_default()
                .push(event.seq);
        }
    }
    // Precomputed once (INV-28): waiting turn-ended seqs by
    // wait_id, so each wake turn scans only its own wait's ends
    // instead of rescanning every turn-ended.
    let mut waiting_end_seqs: HashMap<String, Vec<i64>> = HashMap::new();
    for (seq, ended) in &turn_ends {
        if ended.reason == "waiting"
            && let Some(wait) = &ended.wait
        {
            waiting_end_seqs
                .entry(wait.wait_id.clone())
                .or_default()
                .push(*seq);
        }
    }
    let starts_by_seq: HashMap<i64, &TurnStartedPayload> = turn_starts
        .iter()
        .map(|(seq, payload)| (*seq, payload))
        .collect();
    let mut open_turn_count = 0i64;
    for event in events {
        match event.kind.as_str() {
            TURN_STARTED => {
                if let Some(payload) = starts_by_seq.get(&event.seq)
                    && payload.trigger == "wake"
                {
                    match &payload.wait_id {
                        Some(wait_id) => {
                            let waiting_end = waiting_end_seqs.get(wait_id).and_then(|seqs| {
                                seqs.iter().copied().filter(|seq| *seq < event.seq).max()
                            });
                            let resolved_between = waiting_end.is_some_and(|end| {
                                wait_resolved_seqs.get(wait_id).is_some_and(|seqs| {
                                    seqs.iter().any(|seq| *seq > end && *seq < event.seq)
                                })
                            });
                            if !resolved_between {
                                violations.push(Violation {
                                    kind: ViolationKind::BadWakeTurn,
                                    seq: Some(event.seq),
                                    message: format!(
                                        "wake turn {} for wait {wait_id} has no waiting \
                                         turn-ended with a wait-resolved before it",
                                        payload.turn_id
                                    ),
                                });
                            }
                        }
                        None if open_turn_count > 0 => {
                            violations.push(Violation {
                                kind: ViolationKind::BadWakeTurn,
                                seq: Some(event.seq),
                                message: format!(
                                    "wake turn {} started while a previous turn is still open",
                                    payload.turn_id
                                ),
                            });
                        }
                        None => {}
                    }
                }
                open_turn_count += 1;
            }
            TURN_ENDED => open_turn_count = (open_turn_count - 1).max(0),
            _ => {}
        }
    }

    for event in events {
        if contains_tail_marker(&event.payload) {
            violations.push(Violation {
                kind: ViolationKind::TailContextLeaked,
                seq: Some(event.seq),
                message: "payload contains the tail-context marker <session-context".to_owned(),
            });
        }
    }

    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(seq: i64, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts: "2026-12-08T22:41:07.123Z".to_owned(),
            kind: kind.to_owned(),
            payload,
        }
    }

    fn user(seq: i64) -> Event {
        ev(
            seq,
            USER_MESSAGE,
            serde_json::json!({ "content": [{ "type": "text", "text": "hi" }] }),
        )
    }

    fn assistant(seq: i64, calls: &[&str]) -> Event {
        let content: Vec<Value> = calls
            .iter()
            .map(|id| {
                serde_json::json!({
                    "type": "tool_call", "id": id, "name": "shell",
                    "input": { "command": "true" },
                })
            })
            .collect();
        ev(
            seq,
            ASSISTANT_MESSAGE,
            serde_json::json!({
                "provider": "anthropic", "model": "m", "message_id": null,
                "content": content, "stop_reason": "tool_use",
                "usage": { "input_tokens": 3 },
                "interrupted": false,
            }),
        )
    }

    fn result(seq: i64, call_id: &str) -> Event {
        ev(
            seq,
            TOOL_RESULT,
            serde_json::json!({
                "tool_call_id": call_id, "name": "shell", "content": "ok",
                "is_error": false, "blob": null, "synthetic": false,
                "duration_ms": 1,
                "ui": { "summary": "exit 0", "body_kind": "none", "body": "" },
            }),
        )
    }

    fn turn(seq: i64, kind: &str, turn_id: &str) -> Event {
        if kind == TURN_STARTED {
            ev(
                seq,
                kind,
                serde_json::json!({ "turn_id": turn_id, "trigger": "input" }),
            )
        } else {
            ev(
                seq,
                kind,
                serde_json::json!({
                    "turn_id": turn_id, "reason": "end_turn", "detail": null,
                }),
            )
        }
    }

    #[test]
    fn clean_log_passes() {
        let events = vec![
            turn(1, TURN_STARTED, "t-1"),
            user(2),
            assistant(3, &["call_a"]),
            result(4, "call_a"),
            assistant(5, &[]),
            turn(6, TURN_ENDED, "t-1"),
        ];
        assert!(check_invariants(&events).is_empty());
    }

    #[test]
    fn seq_gap_is_reported() {
        let events = vec![user(1), user(3)];
        let violations = check_invariants(&events);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].kind, ViolationKind::SeqGap);
        assert_eq!(violations[0].seq, Some(3));
    }

    #[test]
    fn duplicate_result_is_reported() {
        let events = vec![assistant(1, &["c1"]), result(2, "c1"), result(3, "c1")];
        let violations = check_invariants(&events);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::DuplicateToolResult)
        );
    }

    #[test]
    fn late_result_is_reported() {
        // Result for c1 logged after the next assistant-message (seq 3).
        let events = vec![assistant(1, &["c1"]), assistant(2, &[]), result(3, "c1")];
        let violations = check_invariants(&events);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::LateToolResult),
            "{violations:?}"
        );
    }

    #[test]
    fn orphan_result_is_reported() {
        let events = vec![result(1, "nope")];
        let violations = check_invariants(&events);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::OrphanToolResult)
        );
    }

    #[test]
    fn open_turn_is_reported() {
        let events = vec![turn(1, TURN_STARTED, "t-1"), user(2)];
        let violations = check_invariants(&events);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::TurnMismatch)
        );
    }

    #[test]
    fn bad_cut_seq_is_reported_and_good_one_passes() {
        let good = vec![
            assistant(1, &[]),
            ev(
                2,
                COMPACTION,
                serde_json::json!({
                    "summary": "s", "cut_seq": 1, "tokens_before_est": 9,
                    "provider": "p", "model": "m", "usage": {},
                }),
            ),
        ];
        assert!(check_invariants(&good).is_empty());

        let bad = vec![
            user(1),
            ev(
                2,
                COMPACTION,
                serde_json::json!({
                    "summary": "s", "cut_seq": 1, "tokens_before_est": 9,
                    "provider": "p", "model": "m", "usage": {},
                }),
            ),
        ];
        let violations = check_invariants(&bad);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::BadCutSeq),
            "{violations:?}"
        );
    }

    #[test]
    fn plugin_and_unknown_kinds_are_ignored() {
        let events = vec![
            ev(1, "plugin.todo.set", serde_json::json!({ "items": [] })),
            ev(2, "something.new", serde_json::json!({})),
        ];
        assert!(check_invariants(&events).is_empty());
    }

    #[test]
    fn usage_missing_fields_default_to_zero() {
        let usage: Usage =
            serde_json::from_value(serde_json::json!({ "input_tokens": 5 })).expect("parse usage");
        assert_eq!(usage.input_tokens, 5);
        assert_eq!(usage.output_tokens, 0);
    }

    #[test]
    fn ir_block_round_trip_including_input_raw() {
        let block: IrBlock = serde_json::from_value(serde_json::json!({
            "type": "tool_call", "id": "toolu_1", "name": "shell",
            "input": {}, "input_raw": "{\"command\":",
        }))
        .expect("parse block");
        let value = serde_json::to_value(&block).expect("serialise block");
        assert_eq!(value["input_raw"], "{\"command\":");

        let reasoning: IrBlock = serde_json::from_value(serde_json::json!({
            "type": "reasoning", "text": "hmm",
            "opaque": {
                "provider": "anthropic",
                "data": { "type": "thinking", "thinking": "hmm", "signature": "sig" },
            },
        }))
        .expect("parse reasoning");
        let value = serde_json::to_value(&reasoning).expect("serialise reasoning");
        assert_eq!(value["opaque"]["data"]["signature"], "sig");
    }

    fn ir_fixture(name: &str) -> Value {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/ir")
            .join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        serde_json::from_str(&text).expect("fixture is valid JSON")
    }

    #[test]
    fn image_and_document_blocks_round_trip() {
        for name in ["image.json", "document.json"] {
            let value = ir_fixture(name);
            let block: IrBlock = serde_json::from_value(value.clone()).expect("parse block");
            let back = serde_json::to_value(&block).expect("serialise block");
            assert_eq!(back, value, "round trip of {name}");
        }
        let image: IrBlock = serde_json::from_value(ir_fixture("image.json")).expect("image");
        match image {
            IrBlock::Image {
                media_type,
                width,
                height,
                ..
            } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(width, Some(1280));
                assert_eq!(height, Some(720));
            }
            other => panic!("expected image, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_content_accepts_text_and_blocks() {
        let blocks: ToolResultPayload =
            serde_json::from_value(ir_fixture("tool-result-blocks.json")).expect("blocks");
        assert!(matches!(blocks.content, ToolResultContent::Blocks(_)));
        assert!(blocks.content.text().starts_with("Read shot.png"));
        let back = serde_json::to_value(&blocks).expect("serialise");
        assert_eq!(back, ir_fixture("tool-result-blocks.json"));

        let text: ToolResultPayload = serde_json::from_value(serde_json::json!({
            "tool_call_id": "c1", "name": "shell", "content": "ok", "is_error": false,
            "ui": {"summary": "", "body_kind": "none", "body": ""},
        }))
        .expect("text form");
        assert_eq!(text.content, ToolResultContent::Text("ok".to_owned()));
    }

    #[test]
    fn tool_result_ui_carries_a_structured_diff() {
        let payload: ToolResultPayload = serde_json::from_value(serde_json::json!({
            "tool_call_id": "c1", "name": "edit_file", "content": "edited a.txt",
            "is_error": false,
            "ui": {
                "summary": "edited a.txt (+1 −1)", "body_kind": "diff",
                "body": "@@ a.txt\n- b\n+ B\n",
                "diff": [{
                    "path": "a.txt", "status": "modified", "old_path": null,
                    "binary": false, "additions": 1, "deletions": 1,
                    "hunks": [{
                        "old_start": 1, "old_lines": 2,
                        "new_start": 1, "new_lines": 2,
                        "lines": [
                            {"kind": "context", "text": "a",
                             "old_lineno": 1, "new_lineno": 1},
                            {"kind": "deleted", "text": "b",
                             "old_lineno": 2, "new_lineno": null},
                            {"kind": "added", "text": "B",
                             "old_lineno": null, "new_lineno": 2}
                        ]
                    }]
                }]
            }
        }))
        .expect("payload with a structured diff");
        assert_eq!(payload.ui.diff.len(), 1);
        let line = &payload.ui.diff[0].hunks[0].lines[1];
        assert_eq!(line.old_lineno, Some(2));
        assert_eq!(line.new_lineno, None);
        let back = serde_json::to_value(&payload).expect("serialise");
        assert_eq!(
            back["ui"]["diff"][0]["hunks"][0]["lines"][2]["kind"],
            "added"
        );

        // Backward compatibility: a UI without a diff writes no key.
        let plain: ToolResultPayload = serde_json::from_value(serde_json::json!({
            "tool_call_id": "c1", "name": "shell", "content": "ok",
            "is_error": false,
            "ui": {"summary": "", "body_kind": "none", "body": ""},
        }))
        .expect("plain payload");
        assert!(plain.ui.diff.is_empty());
        let value = serde_json::to_value(&plain).expect("serialise plain");
        assert!(value["ui"].get("diff").is_none());
    }

    #[test]
    fn v1_compaction_payload_still_parses() {
        let payload: CompactionPayload = serde_json::from_value(serde_json::json!({
            "summary": "s", "cut_seq": 3, "tokens_before_est": 9,
            "provider": "p", "model": "m", "usage": {},
        }))
        .expect("v1");
        assert_eq!(payload.v, None);
        assert_eq!(payload.cut_seq, Some(3));
        let value = serde_json::to_value(&payload).expect("serialise v1");
        assert!(value.get("v").is_none());
        assert!(value.get("range").is_none());
    }

    #[test]
    fn inv21_resource_ended_at_most_once() {
        let started = ev(
            1,
            RESOURCE_STARTED,
            serde_json::json!({"kind": "proc", "id": "p3", "name": "repl", "detail": {}}),
        );
        let ended = ev(
            2,
            RESOURCE_ENDED,
            serde_json::json!({"kind": "proc", "id": "p3", "outcome": "exited", "detail": {}}),
        );
        assert!(check_invariants(&[started.clone(), ended.clone()]).is_empty());
        let violations = check_invariants(&[started, ended.clone(), ended]);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::ResourceEnded),
            "{violations:?}"
        );
        let orphan = check_invariants(&[ev(
            1,
            RESOURCE_ENDED,
            serde_json::json!({"kind": "child", "id": "s1", "outcome": "failed", "detail": {}}),
        )]);
        assert!(
            orphan
                .iter()
                .any(|v| v.kind == ViolationKind::ResourceEnded),
            "{orphan:?}"
        );
    }

    #[test]
    fn inv22_v2_compaction_range() {
        let good = ev(
            5,
            COMPACTION,
            serde_json::json!({
                "v": 2, "mode": "full", "range": {"from_seq": 1, "to_seq": 4},
                "summary": "s", "tokens_before_est": 9, "provider": "p", "model": "m",
                "usage": {},
            }),
        );
        assert!(check_invariants(&[good]).is_empty());
        let bad = ev(
            5,
            COMPACTION,
            serde_json::json!({
                "v": 2, "mode": "full", "range": {"from_seq": 6, "to_seq": 5},
                "summary": "s", "tokens_before_est": 9, "provider": "p", "model": "m",
                "usage": {},
            }),
        );
        let violations = check_invariants(&[bad]);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::BadCompactionRange),
            "{violations:?}"
        );
    }

    #[test]
    fn turn_note_typed_subagent_fields_round_trip() {
        let payload: TurnNotePayload = serde_json::from_value(serde_json::json!({
            "source": "subagent", "ref": "s:t-1",
            "text": "Background agent helper (s) finished (error).",
            "agent": "helper", "sid": "s", "outcome": "error",
        }))
        .expect("subagent note");
        assert_eq!(payload.agent.as_deref(), Some("helper"));
        assert_eq!(payload.sid.as_deref(), Some("s"));
        assert_eq!(payload.outcome.as_deref(), Some("error"));
        let value = serde_json::to_value(&payload).expect("serialise");
        assert_eq!(value["outcome"], "error");

        // An old note without the typed fields still parses, and writes
        // none of them back.
        let plain: TurnNotePayload = serde_json::from_value(serde_json::json!({
            "source": "system", "text": "hi",
        }))
        .expect("old note");
        assert!(plain.agent.is_none());
        let value = serde_json::to_value(&plain).expect("serialise plain");
        assert!(value.get("agent").is_none());
        assert!(value.get("sid").is_none());
        assert!(value.get("outcome").is_none());
    }

    #[test]
    fn inv23_turn_note_only_inside_a_turn() {
        let note = ev(
            1,
            TURN_NOTE,
            serde_json::json!({"source": "system", "ref": null, "text": "hi"}),
        );
        assert!(
            check_invariants(std::slice::from_ref(&note))
                .iter()
                .any(|v| v.kind == ViolationKind::TurnNoteOutsideTurn)
        );
        let events = vec![
            turn(1, TURN_STARTED, "t-1"),
            ev(
                2,
                TURN_NOTE,
                serde_json::json!({"source": "system", "text": "hi"}),
            ),
            turn(3, TURN_ENDED, "t-1"),
        ];
        assert!(check_invariants(&events).is_empty());
    }

    #[test]
    fn turn_boundary_is_the_last_turn_ended() {
        assert_eq!(last_turn_boundary(&[]), 0);
        let events = vec![
            turn(1, TURN_STARTED, "t-1"),
            user(2),
            turn(3, TURN_ENDED, "t-1"),
            turn(4, TURN_STARTED, "t-2"),
            user(5),
        ];
        assert_eq!(last_turn_boundary(&events), 3);
    }

    #[test]
    fn event_wire_shape() {
        let event = result(4, "c1");
        let value = serde_json::to_value(&event).expect("serialise event");
        assert_eq!(value["seq"], 4);
        assert_eq!(value["kind"], "tool-result");
        assert!(value["ts"].as_str().expect("ts text").ends_with('Z'));
    }

    fn invariant_fixture(name: &str) -> Vec<Event> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/proto/invariants")
            .join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        serde_json::from_str(&text).expect("fixture is a JSON event array")
    }

    fn assert_fixture_clean(name: &str) {
        let violations = check_invariants(&invariant_fixture(name));
        assert!(violations.is_empty(), "{name}: {violations:?}");
    }

    fn assert_fixture_violation(name: &str, kind: ViolationKind) {
        let violations = check_invariants(&invariant_fixture(name));
        assert!(
            violations.iter().any(|v| v.kind == kind),
            "{name}: expected {kind:?}, got {violations:?}"
        );
    }

    #[test]
    fn inv24_script_call_pairing_fixtures() {
        assert_fixture_clean("inv24-positive.json");
        assert_fixture_violation("inv24-negative.json", ViolationKind::ScriptCallUnpaired);
    }

    #[test]
    fn inv24_duplicate_result_is_reported() {
        let events = vec![
            assistant(1, &["call_p"]),
            ev(
                2,
                TOOL_STARTED,
                serde_json::json!({
                    "tool_call_id": "call_p", "name": "execute",
                    "ui": {"title": "Execute", "summary": "run"},
                }),
            ),
            ev(
                3,
                SCRIPT_CALL_STARTED,
                serde_json::json!({
                    "parent_call_id": "call_p", "script_id": "s-0",
                    "call_id": "sc-1", "name": "read_file",
                    "ui": {"title": "Read file", "summary": "a.rs"},
                }),
            ),
            ev(
                4,
                SCRIPT_CALL_RESULT,
                serde_json::json!({
                    "parent_call_id": "call_p", "script_id": "s-0",
                    "call_id": "sc-1", "name": "read_file", "is_error": false,
                    "content": "x", "synthetic": false, "duration_ms": 1,
                    "ui": {"summary": "ok", "body_kind": "none", "body": ""},
                }),
            ),
            ev(
                5,
                SCRIPT_CALL_RESULT,
                serde_json::json!({
                    "parent_call_id": "call_p", "script_id": "s-0",
                    "call_id": "sc-1", "name": "read_file", "is_error": false,
                    "content": "x", "synthetic": false, "duration_ms": 1,
                    "ui": {"summary": "ok", "body_kind": "none", "body": ""},
                }),
            ),
            result(6, "call_p"),
        ];
        let violations = check_invariants(&events);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::DuplicateScriptCallResult),
            "{violations:?}"
        );
    }

    #[test]
    fn inv24_call_id_pairing_is_per_script() {
        // Regression (acceptance fix): call_id counts from 1 per
        // script (CT-03), so sc-1 in two scripts pairs
        // independently and must produce no violations. A
        // duplicate within one script still violates (see
        // inv24_duplicate_result_is_reported above).
        fn started(seq: i64, parent: &str, script: &str) -> Event {
            ev(
                seq,
                SCRIPT_CALL_STARTED,
                serde_json::json!({
                    "parent_call_id": parent, "script_id": script,
                    "call_id": "sc-1", "name": "read_file",
                    "ui": {"title": "Read file", "summary": "a.rs"},
                }),
            )
        }
        fn script_result(seq: i64, parent: &str, script: &str) -> Event {
            ev(
                seq,
                SCRIPT_CALL_RESULT,
                serde_json::json!({
                    "parent_call_id": parent, "script_id": script,
                    "call_id": "sc-1", "name": "read_file", "is_error": false,
                    "content": "x", "synthetic": false, "duration_ms": 1,
                    "ui": {"summary": "ok", "body_kind": "none", "body": ""},
                }),
            )
        }
        fn tool_started(seq: i64, call_id: &str) -> Event {
            ev(
                seq,
                TOOL_STARTED,
                serde_json::json!({
                    "tool_call_id": call_id, "name": "execute",
                    "ui": {"title": "Execute", "summary": "run"},
                }),
            )
        }
        let events = vec![
            turn(1, TURN_STARTED, "t-1"),
            assistant(2, &["call_p1", "call_p2"]),
            tool_started(3, "call_p1"),
            tool_started(4, "call_p2"),
            started(5, "call_p1", "s-aaa"),
            script_result(6, "call_p1", "s-aaa"),
            started(7, "call_p2", "s-bbb"),
            script_result(8, "call_p2", "s-bbb"),
            result(9, "call_p1"),
            result(10, "call_p2"),
            assistant(11, &[]),
            turn(12, TURN_ENDED, "t-1"),
        ];
        let violations = check_invariants(&events);
        assert!(violations.is_empty(), "{violations:?}");
    }

    #[test]
    fn inv25_script_call_inside_parent_fixtures() {
        assert_fixture_clean("inv25-positive.json");
        assert_fixture_violation(
            "inv25-negative.json",
            ViolationKind::ScriptCallOutsideParent,
        );
    }

    #[test]
    fn inv26_steer_user_message_inside_turn_fixtures() {
        assert_fixture_clean("inv26-positive.json");
        assert_fixture_violation("inv26-negative.json", ViolationKind::SteerOutsideTurn);
    }

    #[test]
    fn inv27_question_pairing_fixtures() {
        assert_fixture_clean("inv27-positive.json");
        assert_fixture_violation("inv27-negative.json", ViolationKind::QuestionUnpaired);
    }

    #[test]
    fn inv28_wake_turn_fixtures() {
        assert_fixture_clean("inv28-positive.json");
        assert_fixture_violation("inv28-negative.json", ViolationKind::BadWakeTurn);
    }

    #[test]
    fn inv28_wake_without_wait_id_requires_no_open_turn() {
        // Auto-resume: prior turn ended, no wait_id -> clean.
        let clean = vec![
            turn(1, TURN_STARTED, "t-1"),
            turn(2, TURN_ENDED, "t-1"),
            ev(
                3,
                TURN_STARTED,
                serde_json::json!({"turn_id": "t-2", "trigger": "wake"}),
            ),
            turn(4, TURN_ENDED, "t-2"),
        ];
        let violations = check_invariants(&clean);
        assert!(violations.is_empty(), "{violations:?}");
        // Wake while t-1 is still open -> BadWakeTurn.
        let bad = vec![
            turn(1, TURN_STARTED, "t-1"),
            ev(
                2,
                TURN_STARTED,
                serde_json::json!({"turn_id": "t-2", "trigger": "wake"}),
            ),
            turn(3, TURN_ENDED, "t-2"),
            turn(4, TURN_ENDED, "t-1"),
        ];
        let violations = check_invariants(&bad);
        assert!(
            violations
                .iter()
                .any(|v| v.kind == ViolationKind::BadWakeTurn),
            "{violations:?}"
        );
    }

    #[test]
    fn inv29_no_tail_marker_in_payloads_fixtures() {
        assert_fixture_clean("inv29-positive.json");
        assert_fixture_violation("inv29-negative.json", ViolationKind::TailContextLeaked);
    }

    #[test]
    fn inv03_ignores_script_call_results() {
        // Regression trap (CT-09): INV-03 matches `tool-result`
        // only. A late script-call-result is INV-24/25 territory,
        // never a LateToolResult or DuplicateToolResult.
        let events = vec![
            assistant(1, &["call_p"]),
            assistant(2, &[]),
            ev(
                3,
                SCRIPT_CALL_RESULT,
                serde_json::json!({
                    "parent_call_id": "call_p", "script_id": "s-0",
                    "call_id": "sc-1", "name": "read_file", "is_error": false,
                    "content": "x", "synthetic": false, "duration_ms": 1,
                    "ui": {"summary": "ok", "body_kind": "none", "body": ""},
                }),
            ),
        ];
        let violations = check_invariants(&events);
        assert!(
            !violations.iter().any(|v| matches!(
                v.kind,
                ViolationKind::LateToolResult | ViolationKind::DuplicateToolResult
            )),
            "{violations:?}"
        );
    }

    fn round_trip_payload<T>(value: &Value)
    where
        T: serde::de::DeserializeOwned + serde::Serialize,
    {
        let parsed: T = serde_json::from_value(value.clone()).expect("parse payload");
        let written = serde_json::to_value(&parsed).expect("serialise payload");
        assert_eq!(&written, value, "round trip");
    }

    #[test]
    fn v3_event_payloads_round_trip() {
        round_trip_payload::<UserMessagePayload>(&serde_json::json!({
            "content": [{"type": "text", "text": "hi"}], "steer": true,
        }));
        round_trip_payload::<TurnStartedPayload>(&serde_json::json!({
            "turn_id": "t-1", "trigger": "wake", "wait_id": "w-0123456789abcdef",
        }));
        round_trip_payload::<TurnEndedPayload>(&serde_json::json!({
            "turn_id": "t-1", "reason": "waiting",
            "wait": {
                "wait_id": "w-0123456789abcdef", "children": [],
                "any_child": false, "procs": [],
                "deadline_ms": 1733900000,
                "created_at": "2026-12-08T22:41:07.123Z",
            },
        }));
        round_trip_payload::<AssistantMessagePayload>(&serde_json::json!({
            "provider": "opencode-go", "model": "test-model-a",
            "content": [], "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 0, "output_tokens": 0,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
            },
            "interrupted": false,
            "request_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "tail_sha256": null,
            "request_blob": "b-0123456789abcdef",
        }));
        round_trip_payload::<ConfigChangedPayload>(&serde_json::json!({
            "agent": "plan", "moo": "plan",
        }));
        round_trip_payload::<ApprovalRequestedPayload>(&serde_json::json!({
            "prompt_id": "p-1", "tool_call_id": "c1", "title": "Run?",
            "detail": "cmd", "choices": [],
            "classifier": {
                "category": "network", "confidence": 0.95, "reasons": ["egress"],
            },
        }));
        round_trip_payload::<QuestionAskedPayload>(&serde_json::json!({
            "prompt_id": "p-1", "tool_call_id": "c1", "question": "Which?",
            "choices": [{"id": "c1", "key": "1", "label": "Blue"}],
            "allow_text": true, "timeout_s": null,
        }));
        round_trip_payload::<QuestionAnsweredPayload>(&serde_json::json!({
            "prompt_id": "p-1", "tool_call_id": "c1", "choice": "__text",
            "text": "the blue one", "by": "user",
        }));
        round_trip_payload::<WaitResolvedPayload>(&serde_json::json!({
            "wait_id": "w-1", "outcome": "timeout", "detail": "deadline",
        }));
        round_trip_payload::<ScriptCallStartedPayload>(&serde_json::json!({
            "parent_call_id": "call_p", "script_id": "s-1", "call_id": "sc-1",
            "name": "read_file",
            "ui": {"title": "Read file", "summary": "a.rs"},
        }));
        round_trip_payload::<ScriptCallResultPayload>(&serde_json::json!({
            "parent_call_id": "call_p", "script_id": "s-1", "call_id": "sc-1",
            "name": "read_file", "is_error": false, "content": "ok",
            "synthetic": false, "duration_ms": 3,
            "ui": {"summary": "ok", "body_kind": "none", "body": ""},
        }));
        round_trip_payload::<CheckpointPayload>(&serde_json::json!({
            "checkpoint_id": "ck-1", "tree": "abc", "reason": "turn-start",
            "turn_id": null, "step": null, "changed": true, "skipped": 0,
        }));
        round_trip_payload::<UndoPayload>(&serde_json::json!({
            "from_checkpoint": "ck-2", "to_checkpoint": "ck-1",
            "new_checkpoint": null, "restored": [], "deleted": [],
            "conflicts": [], "forced": false, "redo": false,
        }));
        round_trip_payload::<RewindPayload>(&serde_json::json!({
            "to_turn_id": "t-1", "fork_seq": 12, "new_sid": null,
            "restored_checkpoint": "ck-1", "conflicts": [], "v": 1,
        }));
        round_trip_payload::<PlanProposedPayload>(&serde_json::json!({
            "plan_id": "pl-0123456789abcdef", "text": "do it",
            "tool_call_id": "c1",
        }));
        round_trip_payload::<PlanResolvedPayload>(&serde_json::json!({
            "plan_id": "pl-0123456789abcdef", "choice": "revise", "text": null,
        }));
    }
}
