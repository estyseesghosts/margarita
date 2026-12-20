//! Permission and interaction state: what the server is asking the
//! reader, what policy governs it, and which interrupt presses are still
//! waiting for confirmation.
//!
//! A pending permission or form is identified by its exact request, not by
//! the session it belongs to, so the inbox and the interrupt bookkeeping live
//! together here rather than scattered across the shell.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::time::Instant;

use identity::SessionKey;

use super::PolicyView;

/// One interrupt press awaiting confirmation.
pub(super) struct PendingInterrupt {
    pub(super) press: u64,
    pub(super) deadline: Instant,
    pub(super) epoch: Option<identity::ConnectionEpoch>,
}

/// Permissions, forms and interrupt presses for every session.
pub(crate) struct Permissions {
    /// The open location's last authoritative permission policy read.
    pub(super) policy: Option<PolicyView>,
    /// The open location's last authoritative permission rules read.
    pub(super) rules: Option<super::RulesView>,
    /// The policy a typed change requested for one session and the next
    /// turn has not reported back yet. Cycling builds on it so the two
    /// halves do not overwrite each other; an authoritative read clears it.
    pub(super) pending: Option<(SessionKey, harness_api::PermissionPolicy)>,
    pub(super) interaction_pending: BTreeSet<SessionKey>,
    /// Sessions with an interrupt press dispatched but not yet
    /// confirmed by a snapshot, keyed by session with the press
    /// identity, deadline and press-time epoch. An entry is recorded
    /// only after `prepare_interrupt` succeeds and the dispatch is
    /// spawned. The success notice waits for the confirmed outcome;
    /// a dispatch failure settles only its own press. Entries expire
    /// on their deadline, on a session or server switch, when the
    /// session is absent from a ready snapshot, and on an epoch
    /// change, so a stale press can never announce a later turn.
    pub(super) pending_interrupts: BTreeMap<SessionKey, PendingInterrupt>,
    /// Monotonic identity of the next interrupt press.
    pub(super) interrupt_press: u64,
    /// Pending permission and form presentation owned by the request inbox.
    pub(super) requests: crate::requests::RequestInbox,
    /// The form identity already refreshed from the server, so an open
    /// overlay reads it once instead of on every snapshot.
    pub(super) refreshed_form: Option<interactions::FormKey>,
}

impl Permissions {
    pub(super) fn new() -> Self {
        Self {
            policy: None,
            rules: None,
            pending: None,
            interaction_pending: BTreeSet::new(),
            pending_interrupts: BTreeMap::new(),
            interrupt_press: 0,
            requests: crate::requests::RequestInbox::default(),
            refreshed_form: None,
        }
    }

    /// Identifies one interrupt press, monotonic for the process.
    pub(super) fn next_press(&mut self) -> u64 {
        self.interrupt_press = self.interrupt_press.wrapping_add(1);
        self.interrupt_press
    }
}
