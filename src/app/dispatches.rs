//! What in-flight dispatches hold pending.
//!
//! Every background task that holds state (a draft, the queue, a session
//! open, a rewind view) registers what it holds by task id. A completion or
//! a failed join removes the entry and releases exactly that, so no guard
//! flag can stay set after a task that never reports.
//!
//! The maps are private: callers say what they are doing (tracking a
//! dispatch, beginning a compaction, parking a submission) and the domain
//! keeps the pieces that must agree together.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use identity::SessionKey;

/// The session a settling dispatch holds pending, and whether it is a
/// compaction request (which also holds the compaction guard).
pub(super) struct Settling {
    pub(super) session: Option<SessionKey>,
    pub(super) kind: SettlingKind,
}

/// What a spawned task holds while it runs, so a task that dies without
/// a completion releases exactly that instead of wedging the flag.
pub(super) enum SettlingKind {
    /// A prompt/command dispatch holding its draft (and, for
    /// compaction, the session's compaction request). A prompt also
    /// carries the submitted operation whose entry it parks.
    Draft {
        compaction: bool,
        submitted: Option<client_core::OperationId>,
    },
    /// Session creation in flight (`creating`).
    Creating,
    /// A queue mutation in flight (`Queue::pending`).
    Queue,
    /// A permission/form reply in flight for its session
    /// (`interaction_pending`).
    Interaction,
    /// An older-history page load in flight (`loading_older`).
    LoadingOlder,
    /// A session open in flight (the opening flag holds its session).
    Opening,
    /// A child-watch request in flight for its root.
    ChildWatch,
    /// A child-listing request in flight for its root.
    ChildListing,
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

/// A sent prompt whose admission has not settled yet: the session's local
/// revision and the revision it was stored at.
pub(super) struct StoredSubmission {
    pub(super) session: SessionKey,
    pub(super) revision: u64,
}

/// The dispatch bookkeeping of the shell.
pub(crate) struct Dispatches {
    /// Held state by task, so a failed join can release without a completion.
    settling: BTreeMap<tokio::task::Id, Settling>,
    /// Session creation is in flight; the overview blocks input meanwhile.
    creating: bool,
    /// Sessions with a compaction in flight, guarded against double dispatch.
    compactions: BTreeSet<SessionKey>,
    /// Sent prompts awaiting admission, by the operation that will answer.
    submitted: BTreeMap<client_core::OperationId, StoredSubmission>,
}

impl Dispatches {
    pub(super) fn new() -> Self {
        Self {
            settling: BTreeMap::new(),
            creating: false,
            compactions: BTreeSet::new(),
            submitted: BTreeMap::new(),
        }
    }

    /// Remembers what one spawned task holds, so a failed join can release it.
    pub(super) fn track(&mut self, task: tokio::task::Id, settling: Settling) {
        self.settling.insert(task, settling);
    }

    /// Forgets one finished task and returns what it held, if anything.
    pub(super) fn take(&mut self, task: tokio::task::Id) -> Option<Settling> {
        self.settling.remove(&task)
    }

    /// Holds one interaction reply for its session and remembers the task.
    pub(super) fn track_interaction(&mut self, task: tokio::task::Id, session: SessionKey) {
        self.settling.insert(
            task,
            Settling {
                session: Some(session),
                kind: SettlingKind::Interaction,
            },
        );
    }

    pub(super) fn creating(&self) -> bool {
        self.creating
    }

    pub(super) fn set_creating(&mut self, creating: bool) {
        self.creating = creating;
    }

    /// Whether a compaction is already in flight for this session.
    pub(super) fn compaction_in_flight(&self, session: &SessionKey) -> bool {
        self.compactions.contains(session)
    }

    pub(super) fn begin_compaction(&mut self, session: SessionKey) {
        self.compactions.insert(session);
    }

    pub(super) fn end_compaction(&mut self, session: &SessionKey) {
        self.compactions.remove(session);
    }

    /// Parks one sent prompt until its admission outcome names it.
    pub(super) fn submit(
        &mut self,
        operation: client_core::OperationId,
        session: SessionKey,
        revision: u64,
    ) {
        self.submitted
            .insert(operation, StoredSubmission { session, revision });
    }

    /// Takes the parked prompt for one settled operation, if it was ours.
    pub(super) fn take_submission(
        &mut self,
        operation: &client_core::OperationId,
    ) -> Option<StoredSubmission> {
        self.submitted.remove(operation)
    }

    /// The revisions still awaiting admission for one session.
    pub(super) fn awaiting(&self, session: &SessionKey) -> Vec<u64> {
        self.submitted
            .values()
            .filter(|submission| &submission.session == session)
            .map(|submission| submission.revision)
            .collect()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.settling.is_empty()
    }
}
