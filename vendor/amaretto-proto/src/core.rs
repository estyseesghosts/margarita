//! Daemon <-> core message catalogue (task I-06).
//!
//! The core is the child process; the daemon is the parent. Frames
//! travel on the core's stdin (daemon->core) and stdout
//! (core->daemon). The core's stderr is a plain-text log, not
//! protocol. Daemon<->core frames omit `sid` (each core serves one
//! session).
//!
//! # Daemon -> core
//!
//! | `t` | kind | body | Notes |
//! |---|---|---|---|
//! | `init` | notify | `{"protocol": 1, "session": SessionMeta, "config": CoreConfig, "project": ProjectConfig, "env_summary": {...}}` | Always the first frame. |
//! | `replay.batch` | notify | `{"events": [Event]}` | Zero or more, in seq order, each at most 4 MiB serialised. |
//! | `replay.end` | notify | `{"last_seq": 42}` | After this, the core repairs history (L-13), then sends `ready`. |
//! | `input` | notify | `{"text": "..."}` | User input. |
//! | `command` | notify | `{"text": "/model openrouter/x", "delivery": "steer"?}` | | Slash command. `delivery` steer steers it into the running turn; otherwise it runs after the turn ends, queued. |
//! | `respond` | notify | `{"prompt_id": "p-...", "choice": "approve_once", "client": "c3"}` | The first response only. |
//! | `interrupt` | notify | `{}` | |
//! | `shutdown` | notify | `{"reason": "idle" \| "daemon_exit"}` | The core must exit within 2 s. |
//! | `reply` | reply | as in I-04 | Answers a core request. |
//! | `queue.list` | request | `{}` | `{"entries": [QueueEntry]}` | Lists the steer and deferred queues; answered at the next mailbox wait. |
//! | `queue.cancel` | request | `{"id": "q-..."}` | `{"cancelled": bool}` | Removes a still-queued entry; unknown or delivered ids cancel nothing. |
//! | `queue.update` | request | `{"id": "q-...", "delivery": "steer" \| "queue"}` | `{"updated": bool}` | Moves a still-queued entry to the other queue (a queued prompt becomes a steer, a steer becomes a queued input); unknown ids and same-queue moves update nothing. |
//! | `http.head` | notify | `{"req_id": 41, "status": 200, "headers": {...}}` | Header names lowercase; only allow-listed headers forwarded. |
//! | `http.sse` | notify | `{"req_id": 41, "event": "...", "data": "..."}` | `data` is the raw SSE data string. |
//! | `http.end` | notify | `{"req_id": 41, "ok": true}` or with `error`/`body` | Exactly one per stream, always last. |
//! | `proc.out` | notify | `{"proc_id": 52, "stream": "stdout", "data": "..."}` | Chunks at most 16 KiB. |
//! | `proc.exit` | notify | `{"proc_id": 52, "exit_code": ..., "signal": ..., "timed_out": false, "killed": false, "dropped_bytes": 0, "tail": "..."}` | Exactly one per process, always last. |
//!
//! # Core -> daemon
//!
//! | `t` | kind | body | reply `result` | Notes |
//! |---|---|---|---|---|
//! | `ready` | notify | `{"commands": [CommandInfo]}` | - | |
//! | `log.append` | request | `{"kind": "assistant-message", "payload": {...}}` | `{"seq": 43, "ts": "...Z"}` | Commit point. |
//! | `log.read` | request | `{"after_seq": 42, "limit": 500}` | `{"events": [Event], "last_seq": 43}` | Internal. Committed events with `seq > after_seq`, ascending; `limit` 1..=500 (larger is clamped); a page is also cut at about 4 MiB serialised. `events` is empty when the core is caught up. Used by `log-event` to reconcile after a timed-out `log.append`. |
//! | `live` | notify | `{"live": LiveFrame}` | - | Relayed to clients. |
//! | `prompt` | request | `{"prompt": Prompt}` | `{}` | Answer arrives later as `respond`. |
//! | `prompt.cancel` | notify | `{"prompt_id": "p-..."}` | - | |
//! | `status` | notify | `{"status": Status, "turn": "..."}` | - | |
//! | `commands` | notify | `{"commands": [CommandInfo]}` | - | After `/reload`. |
//! | `notice` | notify | `{"level": "...", "text": "..."}` | - | Not logged. |
//! | `models.catalog` | request | `{}` | `{"providers": [...], "models": [...]}` | Fresh config load for /models; resolved settings per model. |
//! | `session.model.set` | request | `{"model": "p/m#v"}` | `{"model": "p/m#v", "pending_model": "p/m#v" or null}` | Records the selection; the core applies it before the next user message. |
//! | `session.set_meta` | request | `{"title": "..." \| null, "model": "p/m" \| null}` | `{}` | |
//! | `http.stream` | request | `{"provider": "...", "method": "POST", "path": "/v1/messages", "headers": {...}, "body": {...}}` | `{}` (accepted) | Then `http.head`?, `http.sse`*, `http.end`. Auth headers are rejected. |
//! | `http.cancel` | notify | `{"req_id": 41}` | - | |
//! | `proc.spawn` | request | `{"argv": [...], "cwd": "/abs", "env_add": {}, "timeout_ms": 120000, "max_output_bytes": 1048576, "ui_tool_call_id": "..." \| null, "sandbox": "none"}` | `{"pid": 4242}` | Then `proc.out`*, `proc.exit`. |
//! | `proc.kill` | notify | `{"proc_id": 52}` | - | Kills the process group. |
//! | `proc.detach` | request | `{"proc_id": 52, "name": "..." \| null, "ring_bytes": 4194304}` | `{"proc_id": "p7", "pid": 1234}` | Promotes a request-owned proc to a session-owned one; idempotent by spawn request id. |
//! | `proc.detached` | notify | `{"proc_id": 52, "session_proc_id": "p7", "pid": 1234}` | - | Sent when an interrupt detaches a `detachable` proc, before the `interrupt` frame. |
//! | `fs.read` | request | `{"path": "/abs", "max_bytes": 10485760}` | `{"content": "...", "size": 123, "mtime_ms": 1}` | |
//! | `fs.write` | request | `{"path": "/abs", "content": "...", "expected_mtime_ms": 1 \| null, "create_only": true}` | `{"size": 124, "mtime_ms": 1}` | Atomic. `create_only` (optional; absent or false is the default) fails with `conflict` when the target already exists, and is mutually exclusive with `expected_mtime_ms`. |
//! | `fs.stat` | request | `{"path": "/abs"}` | `{"exists": true, "kind": "file", "size": 1, "mtime_ms": 1}` | Missing file is not an error. |
//! | `fs.glob` | request | `{"root": "/abs", "pattern": "src/**/*.rs", "limit": 200}` | `{"paths": [...], "truncated": false}` | Respects `.gitignore`. |
//! | `fs.grep` | request | `{"root": "/abs", "pattern": "regex", "glob": "*.rs" \| null, "case_insensitive": false, "limit": 200}` | `{"matches": [...], "truncated": false}` | |
//! | `blob.put` | request | `{"content": "..."}` | `{"handle": "b-<sha256>", "size": 12345}` | |
//! | `blob.get` | request | `{"handle": "b-...", "offset": 0, "limit": 65536}` | `{"content": "...", "total_size": 12345}` | Byte offset/limit. |

use crate::client::{
    Attachment, CommandInfo, EmptyBody, Prompt, SessionMeta, SessionState, Status, TurnState,
};
use crate::errors::ErrorBody;
use crate::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;

/// `init` frame type (always first, daemon -> core).
pub const INIT: &str = "init";
/// `replay.batch` frame type.
pub const REPLAY_BATCH: &str = "replay.batch";
/// `replay.end` frame type.
pub const REPLAY_END: &str = "replay.end";
/// `input` frame type (daemon -> core).
pub const INPUT: &str = "input";
/// `command` frame type (daemon -> core).
pub const COMMAND: &str = "command";
/// `respond` frame type (daemon -> core).
pub const RESPOND: &str = "respond";
/// `interrupt` frame type (daemon -> core).
pub const INTERRUPT: &str = "interrupt";
/// `shutdown` frame type (daemon -> core).
pub const SHUTDOWN: &str = "shutdown";
/// `reply` frame type.
pub const REPLY: &str = "reply";
/// `http.head` frame type (daemon -> core).
pub const HTTP_HEAD: &str = "http.head";
/// `http.sse` frame type (daemon -> core).
pub const HTTP_SSE: &str = "http.sse";
/// `http.end` frame type (daemon -> core).
pub const HTTP_END: &str = "http.end";
/// `proc.out` frame type (daemon -> core).
pub const PROC_OUT: &str = "proc.out";
/// `proc.exit` frame type (daemon -> core).
pub const PROC_EXIT: &str = "proc.exit";
/// `ready` frame type (core -> daemon).
pub const READY: &str = "ready";
/// `live` frame type (core -> daemon, relayed to clients).
pub const LIVE: &str = "live";
/// `prompt` frame type (core -> daemon request).
pub const PROMPT: &str = "prompt";
/// `status` frame type (core -> daemon).
pub const STATUS: &str = "status";
/// `commands` frame type (core -> daemon).
pub const COMMANDS: &str = "commands";
/// `notice` frame type (core -> daemon, relayed to clients).
pub const NOTICE: &str = "notice";
/// `log.append` frame type (core -> daemon).
pub const LOG_APPEND: &str = "log.append";
/// `log.read` frame type (core -> daemon, internal reconcile read).
pub const LOG_READ: &str = "log.read";
/// `prompt.cancel` frame type (core -> daemon).
pub const PROMPT_CANCEL: &str = "prompt.cancel";
/// `models.catalog` frame type (core -> daemon request): the fresh
/// model catalog for /models.
pub const MODELS_CATALOG: &str = "models.catalog";
/// `session.set_meta` frame type (core -> daemon).
pub const SESSION_SET_META: &str = "session.set_meta";
/// `http.stream` frame type (core -> daemon).
pub const HTTP_STREAM: &str = "http.stream";
/// `http.cancel` frame type (core -> daemon).
pub const HTTP_CANCEL: &str = "http.cancel";
/// `proc.spawn` frame type (core -> daemon).
pub const PROC_SPAWN: &str = "proc.spawn";
/// `proc.kill` frame type (core -> daemon).
pub const PROC_KILL: &str = "proc.kill";
/// `proc.detach` frame type (core -> daemon request): promotes a
/// request-owned process to a session-owned one so it survives
/// interrupts and core exits.
pub const PROC_DETACH: &str = "proc.detach";
/// `proc.detached` frame type (daemon -> core notification): a
/// detachable request-owned process was promoted on interrupt.
pub const PROC_DETACHED: &str = "proc.detached";
/// `fs.read` frame type (core -> daemon).
pub const FS_READ: &str = "fs.read";
/// `fs.write` frame type (core -> daemon).
pub const FS_WRITE: &str = "fs.write";
/// `fs.stat` frame type (core -> daemon).
pub const FS_STAT: &str = "fs.stat";
/// `fs.glob` frame type (core -> daemon).
pub const FS_GLOB: &str = "fs.glob";
/// `fs.grep` frame type (core -> daemon).
pub const FS_GREP: &str = "fs.grep";
/// `blob.put` frame type (core -> daemon).
pub const BLOB_PUT: &str = "blob.put";
/// `blob.get` frame type (core -> daemon).
pub const BLOB_GET: &str = "blob.get";
/// `blob.stat` frame type (core -> daemon).
pub const BLOB_STAT: &str = "blob.stat";
/// `fs.read_blob` frame type (core -> daemon).
pub const FS_READ_BLOB: &str = "fs.read_blob";
/// `http.request` frame type (core -> daemon).
pub const HTTP_REQUEST: &str = "http.request";
/// `proc.write` frame type (core -> daemon).
pub const PROC_WRITE: &str = "proc.write";
/// `proc.resize` frame type (core -> daemon).
pub const PROC_RESIZE: &str = "proc.resize";
/// `proc.read` frame type (core -> daemon).
pub const PROC_READ: &str = "proc.read";
/// `proc.screen` frame type (core -> daemon).
pub const PROC_SCREEN: &str = "proc.screen";
/// `proc.list` frame type (core -> daemon).
pub const PROC_LIST: &str = "proc.list";
/// `session.spawn_child` frame type (core -> daemon).
pub const SESSION_SPAWN_CHILD: &str = "session.spawn_child";
/// `session.child_input` frame type (core -> daemon).
pub const SESSION_CHILD_INPUT: &str = "session.child_input";
/// `session.child_interrupt` frame type (core -> daemon).
pub const SESSION_CHILD_INTERRUPT: &str = "session.child_interrupt";
/// `session.child_stop` frame type (core -> daemon).
pub const SESSION_CHILD_STOP: &str = "session.child_stop";
/// `session.children` frame type (core -> daemon).
pub const SESSION_CHILDREN: &str = "session.children";
/// `child.update` frame type (daemon -> core).
pub const CHILD_UPDATE: &str = "child.update";
/// `steer` frame type (daemon -> core notification, CT-02).
pub const STEER: &str = "steer";
/// `wait.timeout` frame type (daemon -> core notification, CT-02).
pub const WAIT_TIMEOUT: &str = "wait.timeout";
/// `fs.stat_many` frame type (core -> daemon request, CT-02).
pub const FS_STAT_MANY: &str = "fs.stat_many";
/// `session.wait` frame type (core -> daemon request, CT-02).
pub const SESSION_WAIT: &str = "session.wait";
/// `session.rewind` frame type (core -> daemon request, CT-02).
pub const SESSION_REWIND: &str = "session.rewind";
/// `view` frame type (core -> daemon notification, CT-02).
pub const VIEW: &str = "view";
/// `script.run` frame type (core -> daemon request, CT-03).
pub const SCRIPT_RUN: &str = "script.run";
/// `script.call` frame type (daemon -> core notification, CT-03).
pub const SCRIPT_CALL: &str = "script.call";
/// `script.call_result` frame type (core -> daemon request, CT-03).
pub const SCRIPT_CALL_RESULT: &str = "script.call_result";
/// `script.end` frame type (daemon -> core notification, CT-03).
pub const SCRIPT_END: &str = "script.end";
/// `script.cancel` frame type (core -> daemon notification, CT-03).
pub const SCRIPT_CANCEL: &str = "script.cancel";
/// `snapshot.take` frame type (core -> daemon request, CT-04).
pub const SNAPSHOT_TAKE: &str = "snapshot.take";
/// `snapshot.diff` frame type (core -> daemon request, CT-04).
pub const SNAPSHOT_DIFF: &str = "snapshot.diff";
/// `snapshot.restore` frame type (core -> daemon request, CT-04).
pub const SNAPSHOT_RESTORE: &str = "snapshot.restore";
/// `snapshot.list` frame type (core -> daemon request, CT-04).
pub const SNAPSHOT_LIST: &str = "snapshot.list";
/// `worktree.status` frame type (core -> daemon request, CT-04).
pub const WORKTREE_STATUS: &str = "worktree.status";
/// `worktree.diff` frame type (core -> daemon request, CT-04).
pub const WORKTREE_DIFF: &str = "worktree.diff";
/// `worktree.integrate` frame type (core -> daemon request, CT-04).
pub const WORKTREE_INTEGRATE: &str = "worktree.integrate";
/// `worktree.remove` frame type (core -> daemon request, CT-04).
pub const WORKTREE_REMOVE: &str = "worktree.remove";
/// `session.goal.get` frame type (daemon -> core request,
/// structured goal access).
pub const SESSION_GOAL_GET: &str = "session.goal.get";
/// `session.goal.set` frame type (daemon -> core request).
pub const SESSION_GOAL_SET: &str = "session.goal.set";
/// `session.goal.pause` frame type (daemon -> core request).
pub const SESSION_GOAL_PAUSE: &str = "session.goal.pause";
/// `session.goal.resume` frame type (daemon -> core request).
pub const SESSION_GOAL_RESUME: &str = "session.goal.resume";
/// `session.goal.clear` frame type (daemon -> core request).
pub const SESSION_GOAL_CLEAR: &str = "session.goal.clear";
/// `session.mcp.list` frame type (daemon -> core request).
pub const SESSION_MCP_LIST: &str = "session.mcp.list";

// Queue inspection (queue.list / queue.cancel).
// Appended in the queue workstream's own section. These are
// daemon -> core *requests*: the daemon allocates the id, the
// core answers with a `reply` frame carrying the same id.

/// `queue.list` frame type (daemon -> core request).
pub const QUEUE_LIST: &str = "queue.list";
/// `queue.cancel` frame type (daemon -> core request).
pub const QUEUE_CANCEL: &str = "queue.cancel";
/// `queue.update` frame type (daemon -> core request).
pub const QUEUE_UPDATE: &str = "queue.update";

/// Shared queue entry shape (see `client::QueueEntry`).
pub type QueueEntry = crate::client::QueueEntry;
/// Which queue a [`QueueEntry`] came from.
pub type QueueKind = crate::client::QueueKind;

/// Body of a `queue.list` request: empty.
pub type QueueListReq = EmptyBody;

/// `result` of a `queue.list` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueListRes {
    /// Queued steers oldest first, then deferred messages
    /// oldest first.
    #[serde(default)]
    pub entries: Vec<QueueEntry>,
}

/// Body of a `queue.cancel` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueCancelReq {
    /// Id of the queue entry to cancel.
    pub id: String,
}

/// `result` of a `queue.cancel` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueCancelRes {
    /// True when an entry was still queued and was removed.
    pub cancelled: bool,
}

/// Body of a `queue.update` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueUpdateReq {
    /// Id of the still-queued entry to move.
    pub id: String,
    /// The queue to move it to, `steer` or `queue`.
    pub delivery: crate::client::QueueDelivery,
}

/// `result` of a `queue.update` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueUpdateRes {
    /// True when the entry moved to the other queue.
    pub updated: bool,
}

/// `commands` notification body (identical on both connections).
pub type CommandsNotif = crate::client::CommandsNotif;
/// `notice` notification body (identical on both connections).
pub type NoticeNotif = crate::client::NoticeNotif;
/// `live` notification body (identical on both connections).
pub type LiveNotif = crate::client::LiveNotif;

/// Why the daemon is shutting the core down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    /// Idle reaping.
    Idle,
    /// The daemon is exiting.
    DaemonExit,
}

impl fmt::Display for ShutdownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Idle => "idle",
            Self::DaemonExit => "daemon_exit",
        })
    }
}

/// Which pipe of a tool process produced output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// Environment summary sent in `init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSummary {
    /// Operating system (`linux`, `macos`).
    pub os: String,
    /// CPU architecture (`x86_64`, `aarch64`).
    pub arch: String,
    /// User's shell (`/bin/bash`).
    pub shell: String,
    /// Home directory.
    pub home: String,
    /// Amaretto config directory.
    pub config_dir: String,
    /// Fasl cache directory (`<state>/fasl-cache`, mode 0700).
    #[serde(default)]
    pub cache_dir: String,
}

/// Body of an `init` notification. `config` is the daemon-derived
/// CoreConfig and `project` the ProjectConfig (task I-09), carried
/// as opaque JSON here so `proto` does not depend on the daemon's
/// config types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InitNotif {
    /// Wire protocol version.
    pub protocol: u64,
    /// Session metadata.
    pub session: SessionMeta,
    /// CoreConfig (no secrets, defaults filled in).
    pub config: Value,
    /// ProjectConfig (`.amaretto.json`, honoured keys only).
    pub project: Value,
    /// Environment summary.
    pub env_summary: EnvSummary,
    /// Resources and notifications delivered exactly once at boot (CT-04).
    #[serde(default)]
    pub resources: InitResources,
}

/// Resources delivered in `init` (CT-04). The daemon clears its
/// pending list after writing `init`, so these are delivered once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InitResources {
    /// Session-owned processes, running or exited within 24 h.
    #[serde(default)]
    pub procs: Vec<ProcInfo>,
    /// Child sessions of this session.
    #[serde(default)]
    pub children: Vec<ChildInfo>,
    /// Notifications queued while no core was attached.
    #[serde(default)]
    pub pending_notifications: Vec<PendingNotification>,
}

/// One notification queued for delivery at the next `init`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingNotification {
    /// Notification frame type (`proc.exit` or `child.update`).
    pub t: String,
    /// Notification body, verbatim.
    pub body: Value,
}

/// Body of a `replay.batch` notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayBatchNotif {
    /// Events in seq order.
    pub events: Vec<Event>,
}

/// Body of a `replay.end` notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEndNotif {
    /// Seq of the last replayed event (0 when the log is empty).
    pub last_seq: i64,
}

/// Body of an `input` notification (daemon -> core).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputNotif {
    /// User text.
    pub text: String,
    /// Committed attachment blobs (CT-03), empty when absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
}

/// Body of a `command` notification (daemon -> core).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandNotif {
    /// Slash-command text.
    pub text: String,
    /// Steer into the running turn; absent means queue after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::client::QueueDelivery>,
}

/// Who answered a prompt (CT-02).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RespondBy {
    /// A user answered.
    #[default]
    User,
    /// The prompt timed out.
    Timeout,
    /// The prompt was cancelled.
    Cancelled,
}

impl RespondBy {
    /// True for the user answerer (the default, omitted on the wire).
    #[must_use]
    pub fn is_user(&self) -> bool {
        *self == Self::User
    }
}

/// Body of a `respond` notification (daemon -> core).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RespondNotif {
    /// Prompt being answered.
    pub prompt_id: String,
    /// Chosen choice id.
    pub choice: String,
    /// Connection id of the answering client (`c3`).
    pub client: String,
    /// Free text; non-null only with choice "__text" (CT-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Who answered (CT-02); the user default is omitted on the wire.
    #[serde(default, skip_serializing_if = "RespondBy::is_user")]
    pub by: RespondBy,
}

/// Body of a `steer` notification (daemon -> core, CT-02). Exactly
/// the `input` body; the daemon sends it only while a turn runs.
pub type SteerNotif = InputNotif;

/// Body of a `wait.timeout` notification (daemon -> core, CT-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitTimeoutNotif {
    /// Registered wait whose deadline passed.
    pub wait_id: String,
}

/// A registered wait (CT-02). The core owns the meaning; the daemon
/// watches children, processes and the deadline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitSpec {
    /// Wait id (w- followed by 16 lowercase hex characters).
    pub wait_id: String,
    /// Wake when any listed child ends a turn or exits; empty is none.
    #[serde(default)]
    pub children: Vec<String>,
    /// Wake when any child of this session ends a turn or exits.
    #[serde(default)]
    pub any_child: bool,
    /// Wake when any listed session-owned process exits.
    #[serde(default)]
    pub procs: Vec<String>,
    /// Unix milliseconds deadline, or null for no deadline.
    #[serde(default)]
    pub deadline_ms: Option<i64>,
    /// Creation timestamp (RFC 3339 UTC).
    pub created_at: String,
}

/// Body of a `session.wait` request (core -> daemon, CT-02).
/// Null clears the registered wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWaitReq {
    /// The wait to register, or null to clear it.
    #[serde(default)]
    pub wait: Option<WaitSpec>,
}

/// Body of a `session.rewind` request (core -> daemon, CT-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRewindReq {
    /// Parent seq to fork the new session at.
    pub fork_seq: i64,
    /// Checkpoint to restore in the new session, if any.
    #[serde(default)]
    pub restore_checkpoint: Option<String>,
    /// Restore even when conflicts were detected.
    #[serde(default)]
    pub force: bool,
}

/// Result of a `session.rewind` request (CT-02). When conflicts is
/// non-empty and force was false, nothing was forked or restored and
/// new_sid is null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRewindRes {
    /// New forked session id, when a fork happened.
    pub new_sid: Option<String>,
    /// Whether the checkpoint restore ran.
    pub restored: bool,
    /// Conflicting paths, in detection order.
    pub conflicts: Vec<String>,
}

/// Body of a `view` notification (core -> daemon, CT-02). Relayed to
/// clients; not stored and not an event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewNotif {
    /// "diff" (git-style unified diff) or "text" (plain text).
    pub kind: String,
    /// View title.
    pub title: String,
    /// View body, at most 2 MiB.
    pub body: String,
    /// Free-form metadata, for example files for a diff.
    #[serde(default)]
    pub meta: Value,
}

/// Body of a `fs.stat_many` request (core -> daemon, CT-02):
/// 1 to 512 absolute paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsStatManyReq {
    /// Absolute paths to stat, in request order.
    pub paths: Vec<String>,
}

/// Result of a `fs.stat_many` request (CT-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsStatManyRes {
    /// One entry per requested path, in request order.
    pub stats: Vec<StatEntry>,
}

/// One `fs.stat_many` result entry (CT-02). A missing path has
/// exists false and null kind, size and mtime_ms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatEntry {
    /// The requested path.
    pub path: String,
    /// Whether the path exists.
    pub exists: bool,
    /// "file", "dir", "other", or null when missing.
    pub kind: Option<String>,
    /// Size in bytes, or null when missing or on error.
    pub size: Option<i64>,
    /// Modification time in unix milliseconds, or null.
    pub mtime_ms: Option<i64>,
    /// Null, "permission_denied", or "io".
    pub error: Option<String>,
}

/// Limits for one script run (CT-03). Ranges are checked by
/// ScriptLimits::validate; out-of-range limits are a bad_request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptLimits {
    /// Wall seconds counting only time with no nested call outstanding (1..7200).
    #[serde(default = "default_script_wall_s")]
    pub wall_s: u64,
    /// Milliseconds executing JavaScript (100..60000).
    #[serde(default = "default_script_cpu_ms")]
    pub cpu_ms: u64,
    /// Memory cap in MiB (8..512).
    #[serde(default = "default_script_memory_mb")]
    pub memory_mb: u64,
    /// Maximum nested calls (1..2000).
    #[serde(default = "default_script_max_calls")]
    pub max_calls: u64,
    /// Maximum nested calls in flight (1..16).
    #[serde(default = "default_script_max_concurrent")]
    pub max_concurrent: u64,
    /// Maximum result bytes (1024..1048576).
    #[serde(default = "default_script_max_result_bytes")]
    pub max_result_bytes: u64,
    /// Maximum log bytes (0..262144).
    #[serde(default = "default_script_max_log_bytes")]
    pub max_log_bytes: u64,
}

fn default_script_wall_s() -> u64 {
    1800
}

fn default_script_cpu_ms() -> u64 {
    5000
}

fn default_script_memory_mb() -> u64 {
    64
}

fn default_script_max_calls() -> u64 {
    200
}

fn default_script_max_concurrent() -> u64 {
    4
}

fn default_script_max_result_bytes() -> u64 {
    65536
}

fn default_script_max_log_bytes() -> u64 {
    16384
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            wall_s: default_script_wall_s(),
            cpu_ms: default_script_cpu_ms(),
            memory_mb: default_script_memory_mb(),
            max_calls: default_script_max_calls(),
            max_concurrent: default_script_max_concurrent(),
            max_result_bytes: default_script_max_result_bytes(),
            max_log_bytes: default_script_max_log_bytes(),
        }
    }
}

impl ScriptLimits {
    /// Returns one violation string per out-of-range field; an
    /// empty list means the limits are usable.
    #[must_use]
    pub fn validate(&self) -> Vec<String> {
        let mut violations = Vec::new();
        let mut check = |name: &str, value: u64, lo: u64, hi: u64| {
            if value < lo || value > hi {
                violations.push(format!("{name} must be in {lo}..={hi} (got {value})"));
            }
        };
        check("wall_s", self.wall_s, 1, 7200);
        check("cpu_ms", self.cpu_ms, 100, 60000);
        check("memory_mb", self.memory_mb, 8, 512);
        check("max_calls", self.max_calls, 1, 2000);
        check("max_concurrent", self.max_concurrent, 1, 16);
        check("max_result_bytes", self.max_result_bytes, 1024, 1048576);
        check("max_log_bytes", self.max_log_bytes, 0, 262144);
        violations
    }
}

/// One tool offered to a script (CT-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueEntry {
    /// Tool name the core receives in script.call (never the JS path).
    pub name: String,
    /// JS property path under tools; MCP is ["mcp", server, tool].
    pub path: Vec<String>,
    /// First paragraph of the description, at most 400 chars.
    pub description: String,
    /// TypeScript-style signature shown to the model.
    pub signature: String,
}

/// Tools a script run may call (CT-03).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalogue {
    /// Ordinary tools.
    #[serde(default)]
    pub tools: Vec<CatalogueEntry>,
    /// MCP tools, sanitised to JS identifier path segments.
    #[serde(default)]
    pub mcp: Vec<CatalogueEntry>,
}

/// Body of a `script.run` request (core -> daemon, CT-03). The reply
/// is {} once the run is registered; compile errors arrive later as
/// script.end with outcome syntax_error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRunReq {
    /// Script id (s- followed by 16 lowercase hex characters).
    pub script_id: String,
    /// The execute tool call; used in daemon logs only.
    pub tool_call_id: String,
    /// JavaScript source, at most 256 KiB UTF-8.
    pub code: String,
    /// Tools this run may reach through script.call.
    pub catalogue: Catalogue,
    /// Run limits; missing means the defaults.
    #[serde(default)]
    pub limits: ScriptLimits,
}

/// Body of a `script.call` notification (daemon -> core, CT-03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptCallNotif {
    /// Script making the call.
    pub script_id: String,
    /// Call id (`sc-<n>`, counting from 1 per script).
    pub call_id: String,
    /// Catalogue entry name, never the JS path.
    pub tool: String,
    /// Tool arguments as a JSON object.
    #[serde(default)]
    pub args: Value,
}

/// Failure of one nested script call (CT-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptCallError {
    /// Human-readable detail.
    pub message: String,
    /// denied, tool_error, invalid_args, unknown_tool or interrupted.
    pub code: String,
}

/// Body of a `script.call_result` request (core -> daemon, CT-03).
/// value is serialised as explicit null (never omitted): a
/// legitimate result can be {"ok": true, "value": null}.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptCallResultReq {
    /// Script the call belongs to.
    pub script_id: String,
    /// Call id being answered.
    pub call_id: String,
    /// Whether the call succeeded.
    pub ok: bool,
    /// JSON result value; null with ok false, or a legitimate null.
    #[serde(default)]
    pub value: Option<Value>,
    /// Failure detail when ok is false, else null.
    #[serde(default)]
    pub error: Option<ScriptCallError>,
}

/// How a script run ended (CT-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptOutcome {
    /// The awaited return value completed.
    Ok,
    /// The script threw.
    Error,
    /// The source did not compile.
    SyntaxError,
    /// Wall-clock limit while no nested call was outstanding.
    Timeout,
    /// JavaScript CPU limit.
    CpuLimit,
    /// Memory limit.
    MemoryLimit,
    /// Nested-call count limit.
    CallLimit,
    /// Cancelled by the core.
    Cancelled,
}

/// Error detail in a `script.end` notification (CT-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptEndError {
    /// Error message.
    pub message: String,
    /// Stack text, when available.
    #[serde(default)]
    pub stack: Option<String>,
}

/// Body of a `script.end` notification (daemon -> core, CT-03).
/// Exactly one per accepted script.run, unless the core exited first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptEndNotif {
    /// Script that ended.
    pub script_id: String,
    /// How it ended.
    pub outcome: ScriptOutcome,
    /// JSON of the awaited return value for ok (undefined becomes
    /// null); explicit null otherwise.
    #[serde(default)]
    pub value: Option<Value>,
    /// Failure detail, when any.
    #[serde(default)]
    pub error: Option<ScriptEndError>,
    /// Captured console output.
    pub logs: String,
    /// Whether logs were truncated at the cap.
    pub logs_truncated: bool,
    /// Nested calls made.
    pub calls: u64,
    /// Run duration in milliseconds.
    pub duration_ms: u64,
}

/// Body of a `script.cancel` notification (core -> daemon, CT-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptCancelNotif {
    /// Script to interrupt.
    pub script_id: String,
}

/// One file skipped by a snapshot take (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFile {
    /// Root-relative path.
    pub path: String,
    /// too_large or unreadable.
    pub reason: String,
}

/// Body of a `snapshot.take` request (core -> daemon, CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotTakeReq {
    /// turn-start, pre-step, turn-end, undo, redo, manual, rewind or
    /// integrate.
    pub reason: String,
    /// Optional label; explicit null when absent.
    #[serde(default)]
    pub label: Option<String>,
}

/// Result of a `snapshot.take` request (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotTakeRes {
    /// New checkpoint id (ck- followed by 16 lowercase hex).
    pub checkpoint_id: String,
    /// Git tree hash.
    pub tree: String,
    /// Git commit hash.
    pub commit: String,
    /// Previous checkpoint id, when any.
    pub previous: Option<String>,
    /// Whether the tree changed since the previous checkpoint.
    pub changed: bool,
    /// Files in the snapshot.
    pub files: u64,
    /// Files skipped, with reasons.
    pub skipped: Vec<SkippedFile>,
    /// Duration in milliseconds.
    pub duration_ms: u64,
}

/// How a file differs between two trees (CT-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffStatus {
    /// Present only in the new tree.
    Added,
    /// Present in both with different content.
    Modified,
    /// Present only in the old tree.
    Deleted,
    /// Renamed (old_path set).
    Renamed,
    /// Kind changed (file became a symlink, and similar).
    TypeChanged,
}

/// One file entry in a diff (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    /// Root-relative path (the new path for renames).
    pub path: String,
    /// Difference kind.
    pub status: DiffStatus,
    /// Previous path for renames; explicit null otherwise.
    pub old_path: Option<String>,
    /// Whether the file is binary.
    pub binary: bool,
    /// Added lines.
    pub additions: u64,
    /// Removed lines.
    pub deletions: u64,
}

/// Body of a `snapshot.diff` request (core -> daemon, CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDiffReq {
    /// Start checkpoint id.
    pub from: String,
    /// End checkpoint id, or "working".
    pub to: String,
    /// Path filter, or null for all paths.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    /// Maximum patch bytes.
    pub max_bytes: u64,
    /// Unified-diff context lines.
    pub context_lines: u64,
}

/// Result of a `snapshot.diff` request (CT-04); also the result
/// shape of `worktree.diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDiffRes {
    /// Per-file entries.
    pub files: Vec<DiffFile>,
    /// Unified diff patch text.
    pub patch: String,
    /// Whether the patch was cut at max_bytes.
    pub truncated: bool,
}

/// Body of a `snapshot.restore` request (core -> daemon, CT-04).
/// After applying, the daemon takes a checkpoint with this reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRestoreReq {
    /// Checkpoint to restore.
    pub to: String,
    /// Expected current checkpoint for the conflict check, if any.
    #[serde(default)]
    pub expect: Option<String>,
    /// Path filter, or null for the whole tree.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    /// Apply even on conflicts.
    #[serde(default)]
    pub force: bool,
    /// Report what would happen without writing.
    #[serde(default)]
    pub dry_run: bool,
    /// undo, redo or rewind.
    pub reason: String,
}

/// Result of a `snapshot.restore` request (CT-04). A refused
/// restore is applied false with conflicts, never an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRestoreRes {
    /// Whether the restore was applied.
    pub applied: bool,
    /// Restored paths.
    pub restored: Vec<String>,
    /// Deleted paths.
    pub deleted: Vec<String>,
    /// Conflicting paths.
    pub conflicts: Vec<String>,
    /// Checkpoint taken after applying, when any.
    pub checkpoint_id: Option<String>,
}

/// Body of a `snapshot.list` request (core -> daemon, CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotListReq {
    /// Maximum checkpoints to return, newest first.
    pub limit: u64,
}

/// One checkpoint in a `snapshot.list` reply (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointInfo {
    /// Checkpoint id.
    pub checkpoint_id: String,
    /// Git tree hash.
    pub tree: String,
    /// Git commit hash.
    pub commit: String,
    /// Why the checkpoint was taken.
    pub reason: String,
    /// Optional label; explicit null when absent.
    pub label: Option<String>,
    /// Creation timestamp (RFC 3339 UTC).
    pub created_at: String,
}

/// Result of a `snapshot.list` request (CT-04), newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotListRes {
    /// Checkpoints, newest first.
    pub checkpoints: Vec<CheckpointInfo>,
}

/// Body of a `worktree.status` request (core -> daemon, CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeStatusReq {
    /// Child session owning the worktree.
    pub child_sid: String,
}

/// Result of a `worktree.status` request (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeStatusRes {
    /// Absolute worktree path.
    pub path: String,
    /// Worktree branch (`amaretto/<parent-sid>-<child-sid>`, full sids).
    pub branch: String,
    /// Base commit hash the worktree was created from.
    pub base_commit: String,
    /// Files differing from the base commit.
    pub files: Vec<DiffFile>,
    /// Whether nothing differs.
    pub clean: bool,
}

/// Body of a `worktree.diff` request (core -> daemon, CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDiffReq {
    /// Child session owning the worktree.
    pub child_sid: String,
    /// Maximum patch bytes.
    pub max_bytes: u64,
    /// Unified-diff context lines.
    pub context_lines: u64,
}

/// Body of a `worktree.integrate` request (core -> daemon, CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeIntegrateReq {
    /// Child session owning the worktree.
    pub child_sid: String,
    /// Report without writing files.
    #[serde(default)]
    pub dry_run: bool,
}

/// One integration conflict (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrateConflict {
    /// Root-relative path.
    pub path: String,
    /// content, add_add, modify_delete, rename or binary.
    pub kind: String,
}

/// Result of a `worktree.integrate` request (CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeIntegrateRes {
    /// Whether the integration was applied (false on dry runs and
    /// on conflicts).
    pub applied: bool,
    /// Files the integration touched.
    pub files: Vec<DiffFile>,
    /// Conflicts blocking the integration.
    pub conflicts: Vec<IntegrateConflict>,
    /// Parent checkpoint taken before integrating, when any.
    pub parent_checkpoint: Option<String>,
}

/// Body of a `worktree.remove` request (core -> daemon, CT-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRemoveReq {
    /// Child session owning the worktree.
    pub child_sid: String,
    /// Keep the amaretto branch after removing the worktree.
    #[serde(default)]
    pub keep_branch: bool,
}

/// Body of a `shutdown` notification (daemon -> core).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownNotif {
    /// Why the core should exit.
    pub reason: ShutdownReason,
}

/// Body of an `http.head` notification (daemon -> core).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpHeadNotif {
    /// Request id of the originating `http.stream`.
    pub req_id: u64,
    /// HTTP status code.
    pub status: u64,
    /// Allow-listed response headers, names lowercase.
    pub headers: HashMap<String, String>,
}

/// Body of an `http.sse` notification (daemon -> core).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpSseNotif {
    /// Request id of the originating `http.stream`.
    pub req_id: u64,
    /// SSE event name (`message` when absent in the stream).
    pub event: String,
    /// Raw SSE data string.
    pub data: String,
}

/// Body of an `http.end` notification (daemon -> core). Exactly one
/// per stream, always last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpEndNotif {
    /// Request id of the originating `http.stream`.
    pub req_id: u64,
    /// Whether the stream completed successfully.
    pub ok: bool,
    /// Failure detail when `ok` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
    /// First 64 KiB of a non-2xx body, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// A process id: the numeric request id for request-owned processes,
/// or the stable session-scoped `"p<n>"` string for session-owned ones
/// (CT-01). Both the Lisp and the Rust sides must accept both kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProcId {
    /// Request-owned process: the `proc.spawn` request id.
    Num(u64),
    /// Session-owned process: a stable daemon-assigned id.
    Str(String),
}

impl fmt::Display for ProcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Num(id) => write!(f, "{id}"),
            Self::Str(id) => f.write_str(id),
        }
    }
}

/// How a process exited (the old `proc.exit` body without `proc_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcExit {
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
    /// Last 32 KiB of combined output when `dropped_bytes > 0`.
    pub tail: String,
}

/// Body of a `proc.out` notification (daemon -> core).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcOutNotif {
    /// Process id.
    pub proc_id: ProcId,
    /// Which pipe produced the data.
    pub stream: ProcStream,
    /// Lossily UTF-8-decoded output chunk.
    pub data: String,
}

/// Body of a `proc.exit` notification (daemon -> core). Exactly one
/// per process, always last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcExitNotif {
    /// Process id.
    pub proc_id: ProcId,
    /// Exit details.
    #[serde(flatten)]
    pub exit: ProcExit,
}

/// Body of a `ready` notification (core -> daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyNotif {
    /// Commands offered by the loaded profile.
    pub commands: Vec<CommandInfo>,
}

/// Body of a `log.append` request (core -> daemon). The commit point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogAppendReq {
    /// Event kind (must not start with `sys.`).
    pub kind: String,
    /// Event payload object.
    pub payload: Value,
}

/// `result` of a `log.append` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogAppendRes {
    /// Assigned event seq.
    pub seq: i64,
    /// Assigned timestamp.
    pub ts: String,
}

/// Body of a `log.read` request (core -> daemon, internal). Asks for
/// the committed events after `after_seq` of this session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogReadReq {
    /// Highest seq the core already holds; events after it are returned.
    pub after_seq: i64,
    /// Maximum events in the page, 1..=500 (the daemon clamps larger values).
    pub limit: i64,
}

/// `result` of a `log.read` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogReadRes {
    /// Committed events with `seq > after_seq`, ascending, in one page.
    pub events: Vec<Event>,
    /// The session's highest committed seq at read time (0 when none).
    pub last_seq: i64,
}

/// Body of a `prompt` request (core -> daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptReq {
    /// The approval prompt.
    pub prompt: Prompt,
}

/// Body of a `prompt.cancel` notification (core -> daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptCancelNotif {
    /// Prompt id to cancel.
    pub prompt_id: String,
}

/// Body of a `status` notification (core -> daemon).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusCoreNotif {
    /// New status.
    pub status: Status,
    /// New turn state.
    pub turn: TurnState,
}

/// Body of a `session.set_meta` request (core -> daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetMetaReq {
    /// New title, when changing it.
    #[serde(default)]
    pub title: Option<String>,
    /// New `provider/model`, when changing it.
    #[serde(default)]
    pub model: Option<String>,
}

/// Body of an `http.stream` request (core -> daemon). The daemon
/// adds auth and provider headers; auth headers from the core are
/// rejected with `forbidden_header`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpStreamReq {
    /// Provider name.
    pub provider: String,
    /// HTTP method (`POST` in v1).
    pub method: String,
    /// Request path (`/v1/messages`).
    pub path: String,
    /// Request headers (never auth headers).
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// JSON request body object.
    pub body: Value,
    /// MCP server whose URL and credentials to use (CT-02). Mutually
    /// exclusive with `provider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
}

/// Body of a general `http.request` (core -> daemon, non-streaming).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpRequestReq {
    /// HTTP method (`GET`, `POST` or `HEAD`).
    pub method: String,
    /// Absolute URL.
    pub url: String,
    /// Request headers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Optional text body.
    #[serde(default)]
    pub body: Option<String>,
    /// Maximum response bytes.
    pub max_bytes: u64,
    /// Timeout, seconds.
    pub timeout_s: u64,
    /// Maximum redirect hops.
    pub follow_redirects: u64,
    /// `none`, `markdown` or `text` (HTML only).
    pub convert: String,
    /// `webfetch` or `mcp`.
    pub purpose: String,
    /// Required iff `purpose` is `mcp`: the configured server name.
    #[serde(default)]
    pub mcp_server: Option<String>,
}

/// A typed blob reference inside an `http.request` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRef {
    /// Blob handle (`b-<sha256>`).
    pub handle: String,
    /// Media type of the stored bytes.
    pub media_type: String,
    /// Size in bytes.
    pub size: i64,
}

/// `result` of an `http.request`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpResponseRes {
    /// Final HTTP status.
    pub status: u64,
    /// URL after redirects.
    pub final_url: String,
    /// Filtered, lowercased response headers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Response content type.
    pub content_type: String,
    /// Text body (after conversion), when the response is text.
    #[serde(default)]
    pub body: Option<String>,
    /// Typed blob, when the response is binary.
    #[serde(default)]
    pub blob: Option<BlobRef>,
    /// Whether a text body was cut at `max_bytes`.
    pub truncated: bool,
}

/// Body of an `http.cancel` notification (core -> daemon).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpCancelNotif {
    /// Request id to abort.
    pub req_id: u64,
}

/// Terminal size for a PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtySize {
    /// Rows.
    pub rows: u16,
    /// Columns.
    pub cols: u16,
}

/// Body of a `proc.spawn` request (core -> daemon). Every field added
/// in CT-01 is optional with the v1 default, so the existing one-shot
/// shell request is unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcSpawnReq {
    /// Argument vector; `argv[0]` is the program.
    pub argv: Vec<String>,
    /// Absolute working directory.
    pub cwd: String,
    /// Extra environment variables to add.
    #[serde(default)]
    pub env_add: HashMap<String, String>,
    /// Timeout in milliseconds (1..=3_600_000); `0` means none and is
    /// allowed only for `owner: "session"`.
    pub timeout_ms: u64,
    /// Output cap in bytes (1 KiB..=16 MiB).
    pub max_output_bytes: u64,
    /// Tool call id to stream live output under, if any.
    #[serde(default)]
    pub ui_tool_call_id: Option<String>,
    /// Sandbox selection; must be `"none"` in v1.
    pub sandbox: String,
    /// `oneshot` (v1), `background` or `pty`.
    #[serde(default = "default_proc_mode", skip_serializing_if = "is_oneshot")]
    pub mode: String,
    /// `request` (killed on interrupt/core exit, v1) or `session`
    /// (survives both).
    #[serde(
        default = "default_proc_owner",
        skip_serializing_if = "is_request_owner"
    )]
    pub owner: String,
    /// Keep a writable stdin pipe (always true for `pty`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub stdin: bool,
    /// Terminal size for `mode: "pty"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty: Option<PtySize>,
    /// Human label, at most 64 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Ring-buffer capacity for background/pty output.
    #[serde(
        default = "default_ring_bytes",
        skip_serializing_if = "is_default_ring_bytes"
    )]
    pub ring_bytes: u64,
    /// Whether output is also sent as `proc.out` notifications.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub stream: bool,
    /// Configured MCP server to take argv, cwd and env from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
    /// Request-owned spawns only: promote to a session-owned
    /// process instead of killing on interrupt or core exit
    /// (detach-to-background). Ignored for session-owned spawns.
    #[serde(default, skip_serializing_if = "is_false")]
    pub detachable: bool,
}

fn default_proc_mode() -> String {
    "oneshot".to_owned()
}

fn is_oneshot(mode: &str) -> bool {
    mode == "oneshot"
}

fn default_proc_owner() -> String {
    "request".to_owned()
}

fn is_request_owner(owner: &str) -> bool {
    owner == "request"
}

fn default_ring_bytes() -> u64 {
    4_194_304
}

fn is_default_ring_bytes(value: &u64) -> bool {
    *value == default_ring_bytes()
}

const fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// `result` of a `proc.spawn` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcSpawnRes {
    /// Child process id (also its process-group id).
    pub pid: i64,
    /// Numeric request id for request-owned processes, `"p<n>"` for
    /// session-owned ones.
    pub proc_id: ProcId,
}

/// Body of a `proc.detach` request (core -> daemon). Promotion is
/// idempotent by the spawn request id: a second detach for the same
/// numeric id returns the same session-owned identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcDetachReq {
    /// The request-owned process to promote (numeric spawn id).
    pub proc_id: ProcId,
    /// Human label for the promoted process, when the spawner did
    /// not supply one at spawn time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Ring-buffer capacity for output retained after promotion;
    /// pre-promotion output is flushed into the ring on promote.
    #[serde(
        default = "default_ring_bytes",
        skip_serializing_if = "is_default_ring_bytes"
    )]
    pub ring_bytes: u64,
}

/// `result` of a `proc.detach` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcDetachRes {
    /// The retained session-owned identity (`"p<n>"`).
    pub proc_id: ProcId,
    /// Child process id (also its process-group id).
    pub pid: i64,
}

/// Body of a `proc.detached` notification (daemon -> core), sent
/// when an interrupt promotes a detachable process, before the
/// `interrupt` frame reaches the core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcDetachedNotif {
    /// The original request-owned identity (numeric spawn id).
    pub proc_id: ProcId,
    /// The retained session-owned identity (`"p<n>"`).
    pub session_proc_id: String,
    /// Child process id (also its process-group id).
    pub pid: i64,
}

/// Body of a `proc.kill` notification (core -> daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcKillNotif {
    /// Process id (numeric or session-scoped string).
    pub proc_id: ProcId,
}

/// Body of a `proc.write` request (core -> daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcWriteReq {
    /// Session-owned process id.
    pub proc_id: ProcId,
    /// UTF-8 text to write.
    pub data: String,
    /// Close stdin after writing.
    #[serde(default)]
    pub eof: bool,
}

/// `result` of a `proc.write` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcWriteRes {
    /// Bytes written.
    pub written: u64,
}

/// Body of a `proc.resize` request (PTY only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcResizeReq {
    /// Session-owned PTY process id.
    pub proc_id: ProcId,
    /// New rows.
    pub rows: u16,
    /// New columns.
    pub cols: u16,
}

/// Body of a `proc.read` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcReadReq {
    /// Session-owned process id.
    pub proc_id: ProcId,
    /// Byte offset since the process started.
    #[serde(default)]
    pub offset: u64,
    /// Maximum bytes to return.
    pub limit: u64,
    /// Read only the stdout bytes instead of the merged stdout and
    /// stderr output. `offset` then counts stdout bytes only. Absent
    /// or `false` is the merged read used before this field existed,
    /// and `false` is not written, so older frames stay byte-identical.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stdout_only: bool,
}

/// `result` of a `proc.read` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcReadRes {
    /// Output text from OFFSET onward (possibly from the oldest kept
    /// byte when the ring wrapped).
    pub data: String,
    /// Actual start offset of DATA.
    pub offset: u64,
    /// Offset to pass next time.
    pub next_offset: u64,
    /// Bytes lost before DATA because the ring wrapped.
    pub dropped_before: u64,
    /// Whether the process has exited.
    pub exited: bool,
    /// Exit details when it has.
    #[serde(default)]
    pub exit: Option<ProcExit>,
}

/// Body of a `proc.screen` request (PTY only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcScreenReq {
    /// Session-owned PTY process id.
    pub proc_id: ProcId,
}

/// Cursor position on a PTY screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcScreenCursor {
    /// Row.
    pub row: u16,
    /// Column.
    pub col: u16,
}

/// `result` of a `proc.screen` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcScreenRes {
    /// Screen rows.
    pub rows: u16,
    /// Screen columns.
    pub cols: u16,
    /// Screen lines, trailing spaces trimmed.
    pub lines: Vec<String>,
    /// Cursor position.
    pub cursor: ProcScreenCursor,
    /// Terminal title, when set.
    #[serde(default)]
    pub title: Option<String>,
}

/// One session-owned process, as listed by `proc.list` and `init`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcInfo {
    /// Process id.
    pub proc_id: ProcId,
    /// Operating-system process id.
    pub pid: i64,
    /// Human label, when one was given.
    #[serde(default)]
    pub name: Option<String>,
    /// `background` or `pty`.
    pub mode: String,
    /// Argument vector.
    pub argv: Vec<String>,
    /// Working directory.
    pub cwd: String,
    /// Start timestamp (RFC 3339 UTC, milliseconds).
    pub started_at: String,
    /// Whether the process has exited.
    pub exited: bool,
    /// Exit details when it has.
    #[serde(default)]
    pub exit: Option<ProcExit>,
    /// Total bytes ever produced.
    pub total_bytes: u64,
}

/// `result` of a `proc.list` request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcListRes {
    /// Session-owned processes of this session.
    #[serde(default)]
    pub procs: Vec<ProcInfo>,
}

/// Body of an `fs.read` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsReadReq {
    /// Absolute path.
    pub path: String,
    /// Maximum bytes to read (daemon caps at 10 MiB).
    pub max_bytes: u64,
}

/// `result` of an `fs.read` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsReadRes {
    /// File content as UTF-8 text.
    pub content: String,
    /// File size in bytes.
    pub size: i64,
    /// Modification time, milliseconds since the epoch.
    pub mtime_ms: i64,
}

/// Body of an `fs.write` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsWriteReq {
    /// Absolute path.
    pub path: String,
    /// New file content.
    pub content: String,
    /// Expected current mtime for the conflict check, if any.
    #[serde(default)]
    pub expected_mtime_ms: Option<i64>,
    /// When true, refuse to overwrite: the write fails with
    /// `conflict` if the target already exists (the link(2)
    /// / O_EXCL create-only guarantee), leaving any existing
    /// file untouched. Mutually exclusive with
    /// `expected_mtime_ms`. Absent or false keeps the
    /// default unconditional (subject to the mtime check)
    /// write.
    #[serde(default, skip_serializing_if = "is_false")]
    pub create_only: bool,
}

/// `result` of an `fs.write` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsWriteRes {
    /// Bytes written.
    pub size: i64,
    /// Modification time after the rename, milliseconds since epoch.
    pub mtime_ms: i64,
}

/// Body of an `fs.stat` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsStatReq {
    /// Absolute path.
    pub path: String,
}

/// `result` of an `fs.stat` request. A missing path is not an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsStatRes {
    /// Whether the path exists (a broken symlink exists).
    pub exists: bool,
    /// `file`, `dir`, `other`, or `null` when missing.
    #[serde(default)]
    pub kind: Option<String>,
    /// Size in bytes (0 when missing).
    pub size: i64,
    /// Modification time, milliseconds since the epoch (0 when missing).
    pub mtime_ms: i64,
}

/// Body of an `fs.glob` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsGlobReq {
    /// Absolute root directory.
    pub root: String,
    /// Glob pattern matched against root-relative paths.
    pub pattern: String,
    /// Maximum results (daemon caps at 1000).
    pub limit: u64,
}

/// `result` of an `fs.glob` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsGlobRes {
    /// Root-relative, `/`-separated paths, newest mtime first.
    pub paths: Vec<String>,
    /// Whether the walk or result list was truncated.
    pub truncated: bool,
}

/// Body of an `fs.grep` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsGrepReq {
    /// Absolute root directory.
    pub root: String,
    /// Rust-regex pattern.
    pub pattern: String,
    /// Optional filename glob filter.
    #[serde(default)]
    pub glob: Option<String>,
    /// Whether matching is case-insensitive.
    #[serde(default)]
    pub case_insensitive: bool,
    /// Maximum matches (daemon caps at 1000).
    pub limit: u64,
}

/// One `fs.grep` match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrepMatch {
    /// Root-relative path.
    pub path: String,
    /// 1-based line number.
    pub line: i64,
    /// Line text, truncated to 500 characters.
    pub text: String,
}

/// `result` of an `fs.grep` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsGrepRes {
    /// Matches in walk order.
    pub matches: Vec<GrepMatch>,
    /// Whether matching stopped at the limit.
    pub truncated: bool,
}

/// Image dimensions of a typed blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInfo {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// `utf8` or `base64` blob transfer encoding.
fn is_utf8_encoding(encoding: &str) -> bool {
    encoding == "utf8"
}

fn default_encoding() -> String {
    "utf8".to_owned()
}

/// Body of a `blob.put` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPutReq {
    /// Blob content (at most 16 MiB as utf8, 32 MiB as base64).
    pub content: String,
    /// `utf8` (default) or `base64`.
    #[serde(default = "default_encoding", skip_serializing_if = "is_utf8_encoding")]
    pub encoding: String,
    /// Media type of the content, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}

/// `result` of a `blob.put` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPutRes {
    /// Handle (`b-` followed by 64 lowercase hex sha256 characters).
    pub handle: String,
    /// Content size in bytes.
    pub size: i64,
    /// Media type the daemon stored (sniffed when it could be).
    pub media_type: String,
}

/// Body of a `blob.stat` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobStatReq {
    /// Blob handle.
    pub handle: String,
}

/// `result` of a `blob.stat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobStatRes {
    /// Size in bytes.
    pub size: i64,
    /// Stored media type.
    pub media_type: String,
    /// Image dimensions, for images.
    #[serde(default)]
    pub image: Option<ImageInfo>,
}

/// Body of a `blob.get` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobGetReq {
    /// Blob handle.
    pub handle: String,
    /// Byte offset into the content.
    pub offset: u64,
    /// Maximum bytes to return (daemon caps at 1 MiB).
    pub limit: u64,
    /// `utf8` (default) or `base64`.
    #[serde(default = "default_encoding", skip_serializing_if = "is_utf8_encoding")]
    pub encoding: String,
}

/// `result` of a `blob.get` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobGetRes {
    /// Requested byte range, snapped to UTF-8 boundaries.
    pub content: String,
    /// Total blob size in bytes.
    pub total_size: i64,
}

/// Body of an `fs.read_blob` request: read a file as a typed blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsReadBlobReq {
    /// Absolute path.
    pub path: String,
    /// Maximum bytes to read (at most 32 MiB).
    pub max_bytes: u64,
}

/// `result` of an `fs.read_blob` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsReadBlobRes {
    /// Blob handle.
    pub handle: String,
    /// Size in bytes.
    pub size: i64,
    /// Sniffed media type.
    pub media_type: String,
    /// Modification time, milliseconds since the epoch.
    pub mtime_ms: i64,
    /// Image dimensions, for images.
    #[serde(default)]
    pub image: Option<ImageInfo>,
}

/// A completed turn of a child session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastTurn {
    /// Turn id.
    pub turn_id: String,
    /// Why the turn ended.
    pub reason: String,
}

/// Whether a `turn_count` is zero, so the field is left off the wire.
fn is_zero_count(count: &u64) -> bool {
    *count == 0
}

/// One child session of this session (CT-03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildInfo {
    /// Child session id.
    pub child_sid: String,
    /// Human label.
    pub label: String,
    /// Core and turn state.
    pub state: SessionState,
    /// Last completed turn, when any.
    #[serde(default)]
    pub last_turn: Option<LastTurn>,
    /// Text of the child's last assistant message, capped at 64 KiB.
    #[serde(default)]
    pub final_text: Option<String>,
    /// Cost of the child's last status, when known.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// Finished turns this child has reported to the daemon since it
    /// was loaded. Counted per turn end, not per poll, so two turns
    /// that end between polls both count. 0 for a child with no core.
    /// Omitted from the wire when 0, as before this field existed.
    #[serde(default, skip_serializing_if = "is_zero_count")]
    pub turn_count: u64,
    /// Creation timestamp.
    pub started_at: String,
}

/// Default context inheritance for a spawned child (CT-05).
fn default_inherit_fresh() -> String {
    "fresh".to_owned()
}

fn is_inherit_fresh(inherit: &str) -> bool {
    inherit == "fresh"
}

/// A git worktree assigned to a child session (CT-05).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    /// Absolute worktree path.
    pub path: String,
    /// Worktree branch (`amaretto/<parent-sid>-<child-sid>`, full sids).
    pub branch: String,
    /// Base commit hash the worktree was created from.
    pub base_commit: String,
}

/// Body of a `session.spawn_child` request (core -> daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpawnChildReq {
    /// Human label.
    pub label: String,
    /// `provider/model`, or null for the parent's current model.
    #[serde(default)]
    pub model: Option<String>,
    /// Profile name (`subagent`).
    pub profile: String,
    /// `ask`, `auto`, `always` or `readonly`; `full-access` is an
    /// input alias stored and forwarded as `always` (CT-05).
    pub permission_mode: String,
    /// First input sent to the child.
    pub prompt: String,
    /// The parent tool call that spawned it, if any.
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// Agent definition name, or null for the parent to decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `fresh` (default) or `fork` (CT-05). `summary` is built by
    /// the parent core into the prompt; the daemon sees `fresh`.
    #[serde(
        default = "default_inherit_fresh",
        skip_serializing_if = "is_inherit_fresh"
    )]
    pub inherit: String,
    /// Required when inherit is `fork`: the parent assistant-message
    /// seq holding the spawning tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_upto_seq: Option<i64>,
    /// Run the child in its own git worktree (CT-05).
    #[serde(default, skip_serializing_if = "is_false")]
    pub worktree: bool,
    /// The child's working directory (spawn target), absolute or
    /// relative to the parent session's cwd; null (absent) keeps
    /// the parent's cwd. The daemon canonicalises it and refuses
    /// a missing or non-directory target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The user approved bypassing the single-writer rule for
    /// this spawn (see `check_single_writer_outside_git` in the
    /// daemon). Set only by the parent core after its approver
    /// prompt flow answered allow; the daemon is the permission
    /// enforcer's RPC peer, exactly as for every tool decision.
    #[serde(default, skip_serializing_if = "is_false")]
    pub single_writer_approved: bool,
}

/// `result` of a `session.spawn_child` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpawnChildRes {
    /// New child session id.
    pub child_sid: String,
    /// Worktree created for the child, when one was requested and
    /// succeeded (CT-05); omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeInfo>,
}

/// Body of a `session.child_input` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChildInputReq {
    /// Child session id.
    pub child_sid: String,
    /// Input text.
    pub text: String,
}

/// Body of a `session.child_interrupt` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChildInterruptReq {
    /// Child session id.
    pub child_sid: String,
}

/// Body of a `session.child_stop` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChildStopReq {
    /// Child session id.
    pub child_sid: String,
}

/// `result` of a `session.children` request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionChildrenRes {
    /// Child sessions.
    #[serde(default)]
    pub children: Vec<ChildInfo>,
}

/// Body of a `child.update` notification (daemon -> core).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildUpdateNotif {
    /// Child session id.
    pub child_sid: String,
    /// Child core and turn state.
    pub state: SessionState,
    /// Last completed turn, when any.
    #[serde(default)]
    pub last_turn: Option<LastTurn>,
    /// Text of the child's last assistant message, capped at 64 KiB.
    #[serde(default)]
    pub final_text: Option<String>,
}

/// Empty reply body for accepted core requests (`prompt`,
/// `session.set_meta`, `http.stream`).
pub type AcceptedRes = EmptyBody;

// -------------------------------------------------------------------
// Structured goal and MCP access (goal-mcp workstream). The
// daemon forwards the client frames of the same names to the
// core as requests and relays the core's reply unchanged, so
// the wire bodies are the client catalogue's types.

/// Body of a `session.goal.set` daemon -> core request.
pub type SessionGoalSetReq = crate::client::SessionGoalSetReq;
/// `result` of a `session.goal.*` daemon -> core request.
pub type SessionGoalRes = crate::client::SessionGoalRes;
/// `result` of a `session.mcp.list` daemon -> core request.
pub type SessionMcpListRes = crate::client::SessionMcpListRes;
/// One MCP server in a `session.mcp.list` reply.
pub type McpServerInfo = crate::client::McpServerInfo;
/// Standing-goal state in a `session.goal.*` reply.
pub type GoalState = crate::client::GoalState;

// -----------------------------------------------------------------
// Agent catalog and switching (daemon -> core requests).
//
// The daemon forwards the client requests of the same names
// (`crate::client::SESSION_AGENTS_LIST`,
// `crate::client::SESSION_AGENT_SET`) to the core and relays
// the core's `reply` frames back to the requesting client.
// Switching the agent sets the mode of operation too, because
// the definition carries its `mode`.
// -----------------------------------------------------------------

/// `session.agents.list` frame type (daemon -> core request).
pub const SESSION_AGENTS_LIST: &str = "session.agents.list";
/// `session.agent.set` frame type (daemon -> core request).
pub const SESSION_AGENT_SET: &str = "session.agent.set";

/// Body of a `session.agents.list` request (empty body).
pub type SessionAgentsListReq = EmptyBody;
/// `result` of a `session.agents.list` request (core -> daemon).
pub type SessionAgentsListRes = crate::client::SessionAgentsListRes;
/// Body of a `session.agent.set` request (daemon -> core).
pub type SessionAgentSetReq = crate::client::SessionAgentSetReq;
/// `result` of a `session.agent.set` request (core -> daemon).
pub type SessionAgentSetRes = crate::client::SessionAgentSetRes;

/// `session.model.set` frame type (daemon -> core request).
pub const SESSION_MODEL_SET: &str = "session.model.set";
/// Body of a `session.model.set` request (daemon -> core).
pub type SessionModelSetReq = crate::client::SessionModelSetReq;
/// `result` of a `session.model.set` request (core -> daemon).
pub type SessionModelSetRes = crate::client::SessionModelSetRes;
#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use std::path::PathBuf;

    fn fixture(name: &str) -> serde_json::Value {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/proto/core")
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
    fn daemon_to_core_bodies_round_trip() {
        round_trip::<InitNotif>("init.json");
        round_trip::<ReplayBatchNotif>("replay-batch.json");
        round_trip::<ReplayEndNotif>("replay-end.json");
        round_trip::<InputNotif>("input.json");
        round_trip::<SteerNotif>("steer.json");
        round_trip::<ScriptCallNotif>("script-call.json");
        round_trip::<ScriptEndNotif>("script-end.json");
        round_trip::<ScriptEndNotif>("script-end-syntax-error.json");
        round_trip::<WaitTimeoutNotif>("wait-timeout.json");
        round_trip::<CommandNotif>("command.json");
        round_trip::<RespondNotif>("respond.json");
        round_trip::<ShutdownNotif>("shutdown.json");
        round_trip::<HttpHeadNotif>("http-head.json");
        round_trip::<HttpSseNotif>("http-sse.json");
        round_trip::<HttpEndNotif>("http-end-ok.json");
        round_trip::<HttpEndNotif>("http-end-error.json");
        round_trip::<ProcOutNotif>("proc-out.json");
        round_trip::<ProcExitNotif>("proc-exit.json");
    }

    #[test]
    fn core_to_daemon_bodies_round_trip() {
        round_trip::<ReadyNotif>("ready.json");
        round_trip::<LogAppendReq>("log-append-req.json");
        round_trip::<LogAppendRes>("log-append-res.json");
        round_trip::<LogReadReq>("log-read-req.json");
        round_trip::<LogReadRes>("log-read-res.json");
        round_trip::<PromptReq>("prompt-req.json");
        round_trip::<PromptCancelNotif>("prompt-cancel.json");
        round_trip::<StatusCoreNotif>("status.json");
        round_trip::<SessionSetMetaReq>("session-set-meta.json");
        round_trip::<HttpStreamReq>("http-stream.json");
        round_trip::<HttpCancelNotif>("http-cancel.json");
        round_trip::<ProcSpawnReq>("proc-spawn.json");
        round_trip::<ProcSpawnReq>("proc-spawn-background.json");
        round_trip::<ProcSpawnReq>("proc-spawn-pty.json");
        round_trip::<ProcSpawnRes>("proc-spawn-res.json");
        round_trip::<ProcSpawnRes>("proc-spawn-res-session.json");
        round_trip::<ProcDetachReq>("proc-detach-req.json");
        round_trip::<ProcDetachRes>("proc-detach-res.json");
        round_trip::<ProcDetachedNotif>("proc-detached-notif.json");
        round_trip::<ProcKillNotif>("proc-kill.json");
        round_trip::<ProcWriteReq>("proc-write-req.json");
        round_trip::<ProcWriteRes>("proc-write-res.json");
        round_trip::<ProcResizeReq>("proc-resize-req.json");
        round_trip::<ProcReadReq>("proc-read-req.json");
        round_trip::<ProcReadRes>("proc-read-res.json");
        round_trip::<ProcScreenRes>("proc-screen-res.json");
        round_trip::<ProcListRes>("proc-list-res.json");
        round_trip::<HttpRequestReq>("http-request-req.json");
        round_trip::<HttpResponseRes>("http-request-res.json");
        round_trip::<HttpResponseRes>("http-request-res-blob.json");
        round_trip::<FsReadBlobReq>("fs-read-blob-req.json");
        round_trip::<FsReadBlobRes>("fs-read-blob-res.json");
        round_trip::<BlobPutReq>("blob-put-base64-req.json");
        round_trip::<BlobPutRes>("blob-put-res.json");
        round_trip::<BlobStatReq>("blob-stat-req.json");
        round_trip::<BlobStatRes>("blob-stat-res.json");
        round_trip::<BlobGetReq>("blob-get-base64-req.json");
        round_trip::<SessionSpawnChildReq>("child-spawn-req.json");
        round_trip::<SessionSpawnChildReq>("spawn-child-v3.json");
        round_trip::<SessionSpawnChildRes>("child-spawn-res.json");
        round_trip::<SessionChildInputReq>("child-input.json");
        round_trip::<SessionChildInterruptReq>("child-interrupt.json");
        round_trip::<SessionChildStopReq>("child-stop.json");
        round_trip::<SessionChildrenRes>("children-res.json");
        round_trip::<ChildUpdateNotif>("child-update.json");
        round_trip::<FsReadReq>("fs-read-req.json");
        round_trip::<FsReadRes>("fs-read-res.json");
        round_trip::<FsWriteReq>("fs-write-req.json");
        round_trip::<FsWriteReq>("fs-write-create-only-req.json");
        round_trip::<FsWriteRes>("fs-write-res.json");
        round_trip::<FsStatReq>("fs-stat-req.json");
        round_trip::<FsStatRes>("fs-stat-res.json");
        round_trip::<FsStatManyReq>("fs-stat-many.json");
        round_trip::<FsStatManyRes>("fs-stat-many-res.json");
        round_trip::<SessionWaitReq>("session-wait.json");
        round_trip::<SessionRewindReq>("session-rewind.json");
        round_trip::<SessionRewindRes>("session-rewind-res.json");
        round_trip::<ViewNotif>("view.json");
        round_trip::<RespondNotif>("respond-v3.json");
        round_trip::<ScriptRunReq>("script-run.json");
        round_trip::<ScriptCallResultReq>("script-call-result.json");
        round_trip::<ScriptCallResultReq>("script-call-result-error.json");
        round_trip::<ScriptCancelNotif>("script-cancel.json");
        round_trip::<SnapshotTakeReq>("snapshot-take-req.json");
        round_trip::<SnapshotTakeRes>("snapshot-take-res.json");
        round_trip::<SnapshotDiffReq>("snapshot-diff-req.json");
        round_trip::<SnapshotDiffRes>("snapshot-diff-res.json");
        round_trip::<SnapshotRestoreReq>("snapshot-restore-req.json");
        round_trip::<SnapshotRestoreRes>("snapshot-restore-res.json");
        round_trip::<SnapshotListReq>("snapshot-list-req.json");
        round_trip::<SnapshotListRes>("snapshot-list-res.json");
        round_trip::<WorktreeStatusReq>("worktree-status-req.json");
        round_trip::<WorktreeStatusRes>("worktree-status-res.json");
        round_trip::<WorktreeDiffReq>("worktree-diff-req.json");
        round_trip::<WorktreeIntegrateReq>("worktree-integrate-req.json");
        round_trip::<WorktreeIntegrateRes>("worktree-integrate-res.json");
        round_trip::<WorktreeRemoveReq>("worktree-remove-req.json");
        round_trip::<FsGlobReq>("fs-glob-req.json");
        round_trip::<FsGlobRes>("fs-glob-res.json");
        round_trip::<FsGrepReq>("fs-grep-req.json");
        round_trip::<FsGrepRes>("fs-grep-res.json");
        round_trip::<BlobPutReq>("blob-put-req.json");
        round_trip::<BlobPutRes>("blob-put-res.json");
        round_trip::<BlobGetReq>("blob-get-req.json");
        round_trip::<BlobGetRes>("blob-get-res.json");
    }

    #[test]
    fn script_limits_defaults_and_validation() {
        let defaults = ScriptLimits::default();
        assert_eq!(defaults.wall_s, 1800);
        assert_eq!(defaults.cpu_ms, 5000);
        assert_eq!(defaults.memory_mb, 64);
        assert_eq!(defaults.max_calls, 200);
        assert_eq!(defaults.max_concurrent, 4);
        assert_eq!(defaults.max_result_bytes, 65536);
        assert_eq!(defaults.max_log_bytes, 16384);
        assert!(defaults.validate().is_empty());

        let mut bad = defaults;
        bad.wall_s = 0;
        bad.cpu_ms = 99;
        bad.memory_mb = 513;
        bad.max_calls = 2001;
        bad.max_concurrent = 17;
        bad.max_result_bytes = 1023;
        bad.max_log_bytes = 262145;
        let violations = bad.validate();
        assert_eq!(violations.len(), 7, "{violations:?}");
        for name in [
            "wall_s",
            "cpu_ms",
            "memory_mb",
            "max_calls",
            "max_concurrent",
            "max_result_bytes",
            "max_log_bytes",
        ] {
            assert!(
                violations.iter().any(|v| v.starts_with(name)),
                "missing violation for {name}: {violations:?}"
            );
        }
        // Boundary values are valid.
        let edge = ScriptLimits {
            wall_s: 1,
            cpu_ms: 60000,
            memory_mb: 8,
            max_calls: 2000,
            max_concurrent: 16,
            max_result_bytes: 1048576,
            max_log_bytes: 0,
        };
        assert!(edge.validate().is_empty());
    }

    #[test]
    fn script_call_result_null_value_is_serialised() {
        let value = fixture("script-call-result.json");
        let parsed: ScriptCallResultReq =
            serde_json::from_value(value.clone()).expect("parse fixture");
        assert!(parsed.ok);
        assert_eq!(parsed.value, None);
        let written = serde_json::to_value(&parsed).expect("serialise");
        assert_eq!(written["value"], serde_json::Value::Null);
        assert_eq!(written["error"], serde_json::Value::Null);
    }

    #[test]
    fn proc_id_accepts_number_and_string() {
        let num: ProcId = serde_json::from_value(serde_json::json!(52)).expect("number");
        assert_eq!(num, ProcId::Num(52));
        assert_eq!(
            serde_json::to_value(&num).expect("serialise"),
            serde_json::json!(52)
        );
        let text: ProcId = serde_json::from_value(serde_json::json!("p3")).expect("string");
        assert_eq!(text, ProcId::Str("p3".to_owned()));
        assert_eq!(
            serde_json::to_value(&text).expect("serialise"),
            serde_json::json!("p3")
        );
        assert_eq!(num.to_string(), "52");
        assert_eq!(text.to_string(), "p3");
    }

    #[test]
    fn proc_spawn_defaults_are_the_v1_ones() {
        let req: ProcSpawnReq =
            serde_json::from_value(fixture("proc-spawn.json")).expect("parse v1 spawn");
        assert_eq!(req.mode, "oneshot");
        assert_eq!(req.owner, "request");
        assert!(!req.stdin);
        assert!(req.pty.is_none());
        assert!(req.name.is_none());
        assert_eq!(req.ring_bytes, 4_194_304);
        assert!(req.stream);
        assert!(req.mcp_server.is_none());
        assert!(!req.detachable);
    }

    #[test]
    fn shutdown_reason_and_stream_wire_strings() {
        assert_eq!(ShutdownReason::DaemonExit.to_string(), "daemon_exit");
        let value = serde_json::to_value(ProcStream::Stderr).expect("serialise");
        assert_eq!(value, "stderr");
    }
}
