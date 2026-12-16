//! Connection-scoped state: whether a frame is dirty, whether the terminal
//! is focused, and the throttles that keep child discovery from RPC-ing on
//! every refresh.
//!
//! The watched root is the only session this state describes. A listing
//! failure or a refused child-watch enable is recorded against that root and
//! its timestamp, so a persistent failure is retried at a bounded rate
//! instead of once per frame.

use std::time::Instant;

use identity::SessionKey;

/// Facts about the live connection that paint and child discovery share.
pub(crate) struct Connection {
    /// Set by `refresh` when a painted-relevant snapshot field changed;
    /// the update arm consumes it instead of redrawing unconditionally.
    pub(super) refresh_dirty: bool,
    /// Whether the terminal is focused; activity redraws pause unfocused.
    pub(super) focused: bool,
    /// Whether the last painted frame showed the changes pane covering
    /// the conversation (recorded in `draw` from the painted geometry).
    pub(super) changes_covering: bool,
    /// Root session currently watched for child activity (A8), if any.
    pub(super) watched_root: Option<SessionKey>,
    /// Last throttled `list_children` poll for the retained parent
    /// while a child is displayed. The snapshot cannot name a sibling
    /// the catalog has not listed yet, so discovering one takes an
    /// explicit ask; this bounds how often refresh asks.
    pub(super) parent_children_listed_at: Option<Instant>,
    /// Last throttled missing-child listing attempt, so a persistently
    /// missing child summary does not pay a `list_children` RPC on
    /// every refresh.
    pub(super) missing_children_listed_at: Option<Instant>,
    /// Last failed child-watch enable (root, when), throttling its
    /// retry to once a second instead of one refused RPC per refresh.
    pub(super) child_watch_enable_failed_at: Option<(SessionKey, Instant)>,
    /// Consecutive `list_children` failures for the watched root,
    /// reset on success (audit2 #109); logged on the first failure
    /// and every 60th after that so a persistently failing listing
    /// is visible without flooding the log.
    pub(super) child_listing_failures: u32,
    /// The last server error already surfaced, so it is announced once.
    last_error_seen: Option<String>,
}

impl Connection {
    pub(super) fn new() -> Self {
        Self {
            refresh_dirty: false,
            focused: true,
            changes_covering: false,
            watched_root: None,
            parent_children_listed_at: None,
            missing_children_listed_at: None,
            child_watch_enable_failed_at: None,
            child_listing_failures: 0,
            last_error_seen: None,
        }
    }

    #[cfg(test)]
    pub(super) fn last_error_seen(&self) -> Option<&str> {
        self.last_error_seen.as_deref()
    }

    /// Returns a server error the first time it is seen, so a persistent
    /// failure is announced once instead of on every refresh.
    pub(super) fn new_error(&mut self, error: Option<String>) -> Option<String> {
        if error == self.last_error_seen {
            return None;
        }
        self.last_error_seen = error.clone();
        error
    }
}
