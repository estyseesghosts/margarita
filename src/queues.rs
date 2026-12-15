//! One projection of the two queue authorities.
//!
//! OpenCode keeps the inbox on the server. Codex has no server queue, so the
//! shared core keeps a durable local queue and publishes it. This module turns
//! either publication into the same bounded list of labelled entries and
//! allowed actions. It never sends, resumes or removes anything itself.

use identity::MessageId;
use runtime::ServerSnapshot;
use storage_redb::QueuePause;
use storage_redb::QueueRecord;
use storage_redb::QueuedState;

/// Which authority owns the entries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QueueAuthority {
    /// The server inbox. Delivery is a server decision.
    Server,
    /// The durable local queue. Delivery is this client's decision.
    Local,
}

/// What one entry currently allows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct QueueActions {
    /// An unsent entry may be sent into the running turn.
    pub(crate) steer: bool,
    /// An unsent entry may be removed after confirmation.
    pub(crate) remove: bool,
    /// An undispatched local entry may be recalled into the composer.
    pub(crate) recall: bool,
}

/// One row in the queue overlay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueueEntry {
    /// Renderer-owned selection identity.
    pub(crate) identity: QueueIdentity,
    /// The prompt text, unchanged.
    pub(crate) text: String,
    /// A precise state word.
    pub(crate) state: String,
    /// Whether dispatch would take this entry next.
    pub(crate) dispatchable: bool,
    /// Whether the entry still owes a dispatch (delivered history does not).
    pub(crate) pending: bool,
    /// Which actions are safe now.
    pub(crate) actions: QueueActions,
}

/// Renderer-owned selection identity. The two authorities may reuse a raw ID.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum QueueIdentity {
    Server(MessageId),
    Local { id: u64, revision: u64 },
}

/// The complete bounded projection of one session's queue.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct QueueProjection {
    pub(crate) authority: Option<QueueAuthority>,
    /// Set while dispatch is deliberately stopped.
    pub(crate) paused: Option<QueuePause>,
    /// Entries in dispatch order.
    pub(crate) entries: Vec<QueueEntry>,
}

impl QueueProjection {
    /// Projects the queue for one open session.
    ///
    /// A local queue publication wins because the server refuses it for
    /// OpenCode; otherwise the server inbox is authoritative.
    #[must_use]
    pub(crate) fn for_session(
        snapshot: &ServerSnapshot,
        session: &identity::SessionKey,
    ) -> Option<Self> {
        if snapshot
            .active
            .as_ref()
            .is_none_or(|active| &active.key != session)
        {
            return None;
        }
        if let Some(queue) = &snapshot.queue {
            return Some(Self::local(
                &queue.record,
                queue.paused.or(queue.record.paused),
            ));
        }
        Some(Self::server(&snapshot.inbox))
    }

    /// Projects a durable local queue.
    #[must_use]
    pub(crate) fn local(record: &QueueRecord, paused: Option<QueuePause>) -> Self {
        Self {
            authority: Some(QueueAuthority::Local),
            paused,
            entries: record.entries.iter().map(local_entry).collect(),
        }
    }

    /// Projects the server-backed inbox.
    #[must_use]
    pub(crate) fn server(inbox: &[harness_api::InboxUser]) -> Self {
        Self {
            authority: Some(QueueAuthority::Server),
            paused: None,
            entries: inbox
                .iter()
                .map(|item| {
                    let (state, actions) = match item.delivery {
                        harness_api::Delivery::Steer => {
                            ("steering".to_owned(), QueueActions::default())
                        }
                        harness_api::Delivery::Queue => (
                            "queued".to_owned(),
                            QueueActions {
                                steer: true,
                                remove: true,
                                recall: true,
                            },
                        ),
                    };
                    QueueEntry {
                        identity: QueueIdentity::Server(item.id.clone()),
                        text: item.payload.text.clone(),
                        state,
                        dispatchable: item.delivery == harness_api::Delivery::Queue,
                        pending: item.delivery == harness_api::Delivery::Queue,
                        actions,
                    }
                })
                .collect(),
        }
    }

    /// The entry the overlay should select on open: the first pending,
    /// actionable entry, falling back to the first row only when nothing
    /// is pending or actionable (delivered history is not selected over a
    /// waiting prompt).
    #[must_use]
    pub(crate) fn initial_selection(&self) -> Option<QueueIdentity> {
        self.entries
            .iter()
            .find(|entry| {
                entry.pending
                    && (entry.actions.steer || entry.actions.remove || entry.actions.recall)
            })
            .or_else(|| self.entries.first())
            .map(|entry| entry.identity.clone())
    }

    /// The next entry dispatch would take, if any.
    #[must_use]
    pub(crate) fn next(&self) -> Option<&QueueEntry> {
        self.entries.iter().find(|entry| entry.dispatchable)
    }

    /// One entry by its renderer-owned identity.
    #[must_use]
    pub(crate) fn get(&self, identity: &QueueIdentity) -> Option<&QueueEntry> {
        self.entries
            .iter()
            .find(|entry| &entry.identity == identity)
    }

    /// The row index of one renderer-owned identity.
    #[must_use]
    pub(crate) fn index_of(&self, identity: &QueueIdentity) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| &entry.identity == identity)
    }

    /// Entries that still owe a dispatch, oldest first.
    pub(crate) fn pending_entries(&self) -> impl Iterator<Item = &QueueEntry> {
        self.entries.iter().filter(|entry| entry.pending)
    }

    /// How many prompts still owe a dispatch.
    #[must_use]
    pub(crate) fn pending_count(&self) -> usize {
        self.pending_entries().count()
    }

    /// A precise pause explanation, if dispatch is stopped.
    #[must_use]
    pub(crate) fn paused_label(&self) -> Option<&'static str> {
        self.paused.map(|paused| match paused {
            QueuePause::Failed => "paused after a refusal; review and resume",
            QueuePause::Interrupted => "paused after an interrupt; resume explicitly",
            QueuePause::Uncertain => "paused with an unknown outcome; review before resuming",
            QueuePause::NotResumed => "not resumed since this client connected",
        })
    }
}

fn local_entry(prompt: &storage_redb::QueuedPrompt) -> QueueEntry {
    let (state, dispatchable, actions) = match &prompt.state {
        QueuedState::Queued => (
            "queued".to_owned(),
            true,
            QueueActions {
                steer: false,
                remove: true,
                recall: true,
            },
        ),
        QueuedState::Submitting => ("sending".to_owned(), false, QueueActions::default()),
        QueuedState::Unknown => (
            "unknown outcome; never resent".to_owned(),
            false,
            QueueActions {
                steer: false,
                remove: true,
                recall: false,
            },
        ),
        QueuedState::Failed(reason) => (
            format!("failed: {reason}"),
            false,
            QueueActions {
                steer: false,
                remove: true,
                recall: true,
            },
        ),
        QueuedState::Delivered(id) => {
            (format!("delivered as {id}"), false, QueueActions::default())
        }
    };
    QueueEntry {
        identity: QueueIdentity::Local {
            id: prompt.id,
            revision: prompt.revision,
        },
        text: prompt.text.clone(),
        state,
        dispatchable,
        pending: !matches!(prompt.state, QueuedState::Delivered(_)),
        actions,
    }
}

#[cfg(test)]
mod tests {
    use harness_api::Delivery;
    use harness_api::InboxTime;
    use harness_api::InboxUser;
    use harness_api::InboxUserPayload;
    use identity::MessageId;
    use identity::SessionId;
    use storage_redb::QueuePause;
    use storage_redb::QueueRecord;

    use super::QueueAuthority;
    use super::QueueIdentity;
    use super::QueueProjection;

    fn server_item(id: &str, text: &str, delivery: Delivery) -> InboxUser {
        InboxUser {
            id: MessageId::try_new(id).expect("message id"),
            session_id: SessionId::try_new("ses_1").expect("session id"),
            time: InboxTime { created: 1.0 },
            payload: InboxUserPayload {
                text: text.to_owned(),
                files: Vec::new(),
            },
            delivery,
        }
    }

    fn record(failed: bool) -> QueueRecord {
        let second = if failed {
            serde_json::json!({"id": 2, "revision": 4, "state": {"Failed": "busy"},
                               "text": "held", "files": []})
        } else {
            serde_json::json!({"id": 2, "revision": 4, "state": "Queued",
                               "text": "held", "files": []})
        };
        serde_json::from_value(serde_json::json!({
            "revision": 3,
            "paused": null,
            "entries": [
                {"id": 1, "revision": 1, "state": {"Delivered": "msg_1"},
                 "text": "delivered", "files": []},
                second,
            ]
        }))
        .expect("queue record")
    }

    #[test]
    fn the_server_inbox_marks_queue_and_steer_distinctly() {
        let queue = QueueProjection::server(&[
            server_item("m1", "first", Delivery::Queue),
            server_item("m2", "second", Delivery::Steer),
        ]);
        assert_eq!(queue.authority, Some(QueueAuthority::Server));
        assert_eq!(queue.entries.len(), 2);
        assert_eq!(queue.entries[0].state, "queued");
        assert_eq!(queue.entries[1].state, "steering");
        assert!(queue.entries[0].actions.remove);
        assert!(
            queue.entries[0].actions.recall,
            "a queued server prompt can be recalled"
        );
        assert!(!queue.entries[1].actions.remove);
        assert_eq!(queue.pending_count(), 1, "a steering prompt is not pending");
        assert!(queue.next().is_some());
        assert!(queue.paused_label().is_none());
    }

    #[test]
    fn a_local_queue_keeps_exact_state_and_pause() {
        let queue = QueueProjection::local(&record(false), Some(QueuePause::Interrupted));
        assert_eq!(queue.authority, Some(QueueAuthority::Local));
        assert_eq!(queue.entries.len(), 2);
        assert_eq!(
            queue.entries[0].identity,
            QueueIdentity::Local { id: 1, revision: 1 }
        );
        assert_eq!(queue.entries[0].state, "delivered as msg_1");
        assert!(!queue.entries[0].actions.remove, "delivered is history");
        assert_eq!(queue.entries[1].state, "queued");
        assert!(queue.entries[1].actions.recall);
        assert_eq!(queue.paused, Some(QueuePause::Interrupted));
        assert!(queue.paused_label().expect("pause").contains("interrupt"));
    }

    #[test]
    fn a_failed_entry_is_not_offered_as_sendable() {
        let queue = QueueProjection::local(&record(true), None);
        assert_eq!(queue.entries[1].state, "failed: busy");
        assert!(
            queue.entries[1].actions.recall,
            "delivery was refused, so the text can be recalled"
        );
        assert!(queue.entries[1].actions.remove);
        assert!(queue.next().is_none(), "a failed entry is not dispatched");
    }

    #[test]
    fn the_overlay_opens_on_the_first_pending_actionable_entry() {
        let local = QueueProjection::local(&record(false), None);
        assert_eq!(
            local.initial_selection(),
            Some(QueueIdentity::Local { id: 2, revision: 4 }),
            "delivered history does not take the opening selection from a queued prompt"
        );
        let server = QueueProjection::server(&[
            server_item("m1", "steering", Delivery::Steer),
            server_item("m2", "waiting", Delivery::Queue),
        ]);
        assert_eq!(
            server.initial_selection(),
            Some(QueueIdentity::Server(
                MessageId::try_new("m2").expect("message id")
            )),
            "a steering entry is not the opening selection over a waiting one"
        );
    }

    #[test]
    fn queue_identity_is_authority_scoped() {
        let server = QueueProjection::server(&[server_item("2", "server", Delivery::Queue)]);
        let local = QueueProjection::local(&record(false), None);
        assert_ne!(
            server.entries[0].identity, local.entries[1].identity,
            "the same raw id under two authorities is not the same entry"
        );
    }

    #[test]
    fn an_unknown_entry_is_listed_but_never_sent_again() {
        let record: QueueRecord = serde_json::from_value(serde_json::json!({
            "revision": 5,
            "paused": "Uncertain",
            "entries": [
                {"id": 7, "revision": 2, "state": "Unknown",
                 "text": "may have reached the harness", "files": []}
            ]
        }))
        .expect("queue record");
        let queue = QueueProjection::local(&record, Some(QueuePause::Uncertain));
        assert_eq!(queue.entries.len(), 1);
        assert_eq!(queue.entries[0].state, "unknown outcome; never resent");
        assert!(queue.entries[0].pending, "it still needs review");
        assert!(queue.entries[0].actions.remove, "it can be removed");
        assert!(!queue.entries[0].dispatchable);
        assert!(queue.next().is_none());
        assert!(queue.paused_label().expect("pause").contains("review"));
    }

    #[test]
    fn a_stale_entry_revision_is_not_the_same_selection() {
        let current = QueueProjection::local(&record(false), None);
        let mut edited = record(false);
        edited.entries[1].revision = 5;
        let after_edit = QueueProjection::local(&edited, None);
        let old = current.entries[1].identity.clone();
        assert!(
            after_edit.get(&old).is_none(),
            "a queue edited by another client is not the row the reader selected"
        );
        assert_ne!(old, after_edit.entries[1].identity);
    }

    #[test]
    fn a_server_and_local_entry_keep_the_same_raw_id_distinct() {
        // Both authorities may assign `2`; selection must not cross them.
        let server = QueueProjection::server(&[server_item("2", "server", Delivery::Queue)]);
        let local = QueueProjection::local(&record(false), None);
        let local_id = QueueIdentity::Local { id: 2, revision: 4 };
        assert!(server.get(&local_id).is_none());
        assert!(local.get(&local_id).is_some());
        assert_ne!(server.entries[0].identity, local_id);
    }
}
