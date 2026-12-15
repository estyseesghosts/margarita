//! Durable state: the storage handle, pending draft saves and the one
//! session open in flight.
//!
//! Storage work is deliberately separate from painting. A draft deadline is
//! never a reason to redraw, and an open in flight is keyed by session so a
//! stale completion for another session cannot hide this one's indicator.

use std::collections::BTreeMap;
use std::time::Instant;

use identity::SessionKey;

/// The storage handle and the work queued against it.
pub(crate) struct Persistence {
    pub(super) storage: Option<storage_redb::StorageHandle>,
    /// Drafts edited since their last save, and when each save is due.
    pub(super) draft_saves: BTreeMap<SessionKey, Instant>,
    /// The session whose open is in flight in the background, if any.
    /// Keyed by session so a stale open completion for another
    /// session cannot hide this one's indicator.
    pub(super) opening: Option<SessionKey>,
}

impl Persistence {
    pub(super) fn new(storage: Option<storage_redb::StorageHandle>) -> Self {
        Self {
            storage,
            draft_saves: BTreeMap::new(),
            opening: None,
        }
    }

    /// The next draft-save deadline, if any draft is waiting to be written.
    pub(super) fn next_draft_deadline(&self) -> Option<Instant> {
        self.draft_saves.values().min().copied()
    }
}
