//! Scoped navigation and operations for admitted, undelivered prompts.
//!
//! Two authorities publish a queue: the OpenCode server inbox, and the shared
//! core's durable local queue for Codex. [`crate::queues::QueueProjection`]
//! turns either publication into the same bounded rows. This module renders
//! those rows and dispatches the operations each row actually allows.

use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use client_core::QueueMutation;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use harness_api::Delivery;
use identity::SessionKey;
use runtime::ConnectionStatus;
use runtime::InboxMutationOutcome;
use runtime::QueueRecallOutcome;
use runtime::QueueRequest;
use runtime::ServerSnapshot;
use tokio::task::JoinSet;

use super::App;
use super::Completion;
use super::Route;
use super::Settling;
use super::SettlingKind;
/// The queue overlay's reader state.
///
/// The selection always names a row of the projection last shown, a
/// confirmation always names the exact row it was asked about, and a
/// mutation in flight blocks a second one. Keeping the three together is
/// what lets those statements be checked in one place.
#[derive(Debug, Default)]
pub(crate) struct Queue {
    selection: Option<QueueIdentity>,
    confirmation: Option<QueueIdentity>,
    pending: bool,
}

impl Queue {
    pub(crate) const fn new() -> Self {
        Self {
            selection: None,
            confirmation: None,
            pending: false,
        }
    }

    /// The row the reader is on, if any.
    pub(crate) fn selection(&self) -> Option<&QueueIdentity> {
        self.selection.as_ref()
    }

    /// The row awaiting a remove confirmation, if any.
    pub(crate) fn confirmation(&self) -> Option<&QueueIdentity> {
        self.confirmation.as_ref()
    }

    /// Takes the pending confirmation, if any.
    pub(crate) fn take_confirmation(&mut self) -> Option<QueueIdentity> {
        self.confirmation.take()
    }

    /// Sets or clears the row awaiting confirmation.
    pub(crate) fn confirm(&mut self, identity: Option<QueueIdentity>) {
        self.confirmation = identity;
    }

    /// Sets or clears the selected row.
    pub(crate) fn select(&mut self, identity: Option<QueueIdentity>) {
        self.selection = identity;
    }

    /// Whether a queue mutation is in flight.
    pub(crate) fn pending(&self) -> bool {
        self.pending
    }

    /// Records that a queue mutation started or settled.
    pub(crate) fn set_pending(&mut self, pending: bool) {
        self.pending = pending;
    }

    /// Opens the overlay on `projection`: selects its initial row and
    /// drops any stale confirmation.
    pub(crate) fn begin(&mut self, projection: &QueueProjection) {
        self.selection = projection.initial_selection();
        self.confirmation = None;
    }

    /// Forgets the selection and confirmation, e.g. on a session or
    /// server switch where the old rows no longer exist.
    pub(crate) fn reset(&mut self) {
        self.selection = None;
        self.confirmation = None;
    }
}
use crate::queues::QueueAuthority;
use crate::queues::QueueIdentity;
use crate::queues::QueueProjection;
use crate::service::ClientService;

impl App {
    /// Whether a queue projection may be shown for this snapshot.
    ///
    /// The server inbox is shown only under `Feature::Inbox`. A durable
    /// local queue publication is a different authority with its own
    /// evidence in the snapshot, so it stays visible. That local queue
    /// is generic to every harness without an inbox (the runtime queues
    /// locally exactly when the connection does not support the inbox
    /// feature), so any such harness gets one once a prompt sent while
    /// busy lands in it; before that there is nothing to show.
    pub(super) fn queue_shown(snapshot: &ServerSnapshot, projection: &QueueProjection) -> bool {
        projection.authority == Some(QueueAuthority::Local)
            || snapshot
                .capabilities
                .state(harness_api::Feature::Inbox)
                .reason()
                .is_none()
    }

    /// Whether a queue action may run: shown in the freshly read
    /// snapshot and in the visible one the reader acted on. The second
    /// check keeps a hidden queue unactionable through keys or mouse
    /// even between refreshes.
    fn queue_visible(&self, snapshot: &ServerSnapshot, projection: &QueueProjection) -> bool {
        Self::queue_shown(snapshot, projection)
            && self
                .conversation
                .snapshot
                .as_ref()
                .is_some_and(|visible| Self::queue_shown(visible, projection))
    }

    pub(super) fn open_queue(&mut self) {
        let shown = self.queue_projection().is_some_and(|(_, projection)| {
            self.conversation
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| Self::queue_shown(snapshot, &projection))
        });
        if !shown {
            let reason = self
                .feature_reason(harness_api::Feature::Inbox)
                .unwrap_or("no queue is published for this session");
            self.notice_error(format!("Queue is not available on this harness · {reason}"));
            return;
        }
        match self.queue_projection() {
            Some((_, projection)) => self.queue.begin(&projection),
            None => self.queue.reset(),
        }
        self.notice.clear();
        self.screen.base_for_overlay();
        self.screen.route = Route::Queue;
    }

    /// The queue of the open session from whichever authority publishes it.
    pub(super) fn queue_projection(&self) -> Option<(SessionKey, QueueProjection)> {
        let session = self.conversation.session.clone()?;
        let snapshot = self.conversation.snapshot.as_deref()?;
        QueueProjection::for_session(snapshot, &session).map(|projection| (session, projection))
    }

    pub(super) fn queue_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        key: KeyEvent,
    ) -> Result<()> {
        if key.code == KeyCode::Esc {
            if self.queue.take_confirmation().is_none() {
                self.screen.close_overlay();
            }
            return Ok(());
        }
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        let Some(snapshot) = service.snapshot(session.server()) else {
            return Ok(());
        };
        let Some(projection) = QueueProjection::for_session(&snapshot, &session) else {
            return Ok(());
        };
        if !self.queue_visible(&snapshot, &projection) {
            self.screen.close_overlay();
            self.notice_error(
                "Queue is not available on this harness · this harness does not support the action",
            );
            return Ok(());
        }
        if self.queue.confirmation().is_none() && matches!(key.code, KeyCode::Up | KeyCode::Down) {
            let current = self
                .queue
                .selection()
                .and_then(|identity| projection.index_of(identity));
            let index = match (key.code, current) {
                (KeyCode::Up, Some(index)) => index.saturating_sub(1),
                (KeyCode::Down, Some(index)) => {
                    (index + 1).min(projection.entries.len().saturating_sub(1))
                }
                _ => 0,
            };
            self.queue.select(
                projection
                    .entries
                    .get(index)
                    .map(|entry| entry.identity.clone()),
            );
            return Ok(());
        }
        if self.queue.pending() || key.kind != KeyEventKind::Press {
            return Ok(());
        }
        if let Some(identity) = self.queue.confirmation().cloned() {
            if key.code != KeyCode::Char('y') {
                return Ok(());
            }
            self.queue.confirm(None);
            return self.dispatch_remove(
                service,
                effects,
                session,
                &snapshot,
                &projection,
                &identity,
            );
        }
        let Some(identity) = self.queue.selection().cloned() else {
            return Ok(());
        };
        let Some(entry) = projection.get(&identity) else {
            anyhow::bail!("the selected prompt is no longer pending");
        };
        match key.code {
            KeyCode::Char('x') if entry.actions.remove => {
                self.queue.confirm(Some(identity));
                Ok(())
            }
            KeyCode::Char('s') if entry.actions.steer => {
                let QueueIdentity::Server(inbox_id) = &identity else {
                    return Ok(());
                };
                let mutation = QueueMutation::SetDelivery {
                    inbox_id: inbox_id.clone(),
                    delivery: Delivery::Steer,
                };
                self.dispatch_server(service, effects, session, &snapshot, mutation, None)
            }
            KeyCode::Char('s')
                if projection.authority == Some(QueueAuthority::Local)
                    && projection.paused.is_some() =>
            {
                self.dispatch_local(service, effects, session, &snapshot, QueueRequest::Resume)
            }
            _ => Ok(()),
        }
    }

    /// Reference `promoteNextQueued`: the steer keys on an empty composer send
    /// the oldest prompt still waiting in the queue now. Returns whether there
    /// was one, so the caller can fall back to steering the composer.
    pub(super) fn steer_next_queued(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<bool> {
        let Some((session, snapshot)) = self.queue_view(service) else {
            return Ok(false);
        };
        let Some(projection) = QueueProjection::for_session(&snapshot, &session) else {
            return Ok(false);
        };
        if !self.queue_visible(&snapshot, &projection) {
            return Ok(false);
        }
        let Some(next) = projection.next() else {
            return Ok(false);
        };
        if self.queue.pending() {
            return Ok(true);
        }
        match &next.identity {
            QueueIdentity::Server(inbox_id) => {
                let mutation = QueueMutation::SetDelivery {
                    inbox_id: inbox_id.clone(),
                    delivery: Delivery::Steer,
                };
                self.dispatch_server(service, effects, session, &snapshot, mutation, None)?;
            }
            QueueIdentity::Local { .. } => {
                // Only a paused local queue has an action here. Anything else
                // dispatches nothing, so report not handled and let the composer
                // steer fallback run.
                if projection.paused.is_none() {
                    return Ok(false);
                }
                self.dispatch_local(service, effects, session, &snapshot, QueueRequest::Resume)?;
            }
        }
        Ok(true)
    }

    /// Reference `recallQueuedUp`: Up on an empty composer cancels the newest
    /// queued prompt and, once the authority confirms, puts its text back in
    /// the composer to edit. A local queue entry is recalled atomically with
    /// this reader's durable draft. Returns whether there was one, so the
    /// caller can fall back to prompt history.
    pub(super) fn recall_newest_queued(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
    ) -> Result<bool> {
        let Some((session, snapshot)) = self.queue_view(service) else {
            return Ok(false);
        };
        let Some(projection) = QueueProjection::for_session(&snapshot, &session) else {
            return Ok(false);
        };
        if !self.queue_visible(&snapshot, &projection) {
            return Ok(false);
        }
        let Some(entry) = projection
            .entries
            .iter()
            .rev()
            .find(|entry| entry.actions.recall)
        else {
            return Ok(false);
        };
        if self.queue.pending() {
            return Ok(true);
        }
        match &entry.identity {
            QueueIdentity::Local { id, revision } => {
                self.dispatch_local_recall(service, effects, session, &snapshot, *id, *revision)?;
            }
            QueueIdentity::Server(inbox_id) => {
                let text = entry.text.clone();
                let mutation = QueueMutation::Cancel {
                    inbox_id: inbox_id.clone(),
                };
                self.dispatch_server(service, effects, session, &snapshot, mutation, Some(text))?;
            }
        }
        Ok(true)
    }

    fn queue_view(&self, service: &ClientService) -> Option<(SessionKey, Arc<ServerSnapshot>)> {
        let session = self.conversation.session.clone()?;
        let snapshot = service.snapshot(session.server())?;
        Some((session, snapshot))
    }

    /// Removes one entry the projection said was removable.
    fn dispatch_remove(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: SessionKey,
        snapshot: &ServerSnapshot,
        projection: &QueueProjection,
        identity: &QueueIdentity,
    ) -> Result<()> {
        let Some(entry) = projection.get(identity) else {
            anyhow::bail!("the selected prompt is no longer pending");
        };
        anyhow::ensure!(
            entry.actions.remove,
            "the selected prompt can no longer be removed"
        );
        match identity {
            QueueIdentity::Server(inbox_id) => {
                let mutation = QueueMutation::Cancel {
                    inbox_id: inbox_id.clone(),
                };
                self.dispatch_server(service, effects, session, snapshot, mutation, None)
            }
            QueueIdentity::Local { id, revision } => self.dispatch_local(
                service,
                effects,
                session,
                snapshot,
                QueueRequest::Remove {
                    id: *id,
                    revision: *revision,
                },
            ),
        }
    }

    /// Sends one server-inbox mutation. `recalled` carries the text of a
    /// cancelled prompt that goes back into the composer when the cancel
    /// succeeds.
    fn dispatch_server(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: SessionKey,
        snapshot: &ServerSnapshot,
        mutation: QueueMutation,
        recalled: Option<String>,
    ) -> Result<()> {
        let inbox = &snapshot.inbox;
        let id = match &mutation {
            QueueMutation::SetDelivery { inbox_id, .. } | QueueMutation::Cancel { inbox_id } => {
                inbox_id
            }
        };
        anyhow::ensure!(
            snapshot.status == ConnectionStatus::Ready,
            "the harness is not connected"
        );
        let selected =
            client_core::resolve_selected_item(Some(id.as_str()), inbox, |item| item.id.as_str())
                .context("the selected item is no longer pending")?;
        anyhow::ensure!(
            &selected.session_id == session.session(),
            "the selected prompt belongs to a different session"
        );
        let prepared = service
            .coordinator_mut()
            .prepare_queue_mutation(&session, mutation)?;
        self.queue.set_pending(true);
        let task = effects.spawn(async move {
            let (text, recalled) = match prepared.dispatch().await.result {
                Ok(InboxMutationOutcome::Succeeded) if recalled.is_some() => {
                    (super::Notice::info(String::new()), recalled)
                }
                Ok(InboxMutationOutcome::Succeeded) => {
                    (super::Notice::info("Queue updated".to_owned()), None)
                }
                Ok(InboxMutationOutcome::Unknown { reason }) => (
                    super::Notice::error(format!("Queue update unknown · {reason}")),
                    None,
                ),
                Ok(
                    InboxMutationOutcome::Failed { reason }
                    | InboxMutationOutcome::LocalOverload { reason },
                ) => (super::Notice::error(reason), None),
                Err(error) => (super::Notice::error(error.to_string()), None),
            };
            Completion::Queue {
                session,
                text,
                recalled,
            }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: None,
                kind: SettlingKind::Queue,
            },
        );
        Ok(())
    }

    /// Sends one operation to the durable local queue.
    fn dispatch_local(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: SessionKey,
        snapshot: &ServerSnapshot,
        request: QueueRequest,
    ) -> Result<()> {
        anyhow::ensure!(
            snapshot.status == ConnectionStatus::Ready,
            "the harness is not connected"
        );
        let target = snapshot
            .active
            .as_ref()
            .filter(|active| active.key == session)
            .map(|active| active.target.clone())
            .context("the local queue belongs to a different session")?;
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
            .context("the harness is not attached")?;
        self.queue.set_pending(true);
        let task = effects.spawn(async move {
            let text = match handle.queue(target, request).await {
                Ok(Ok(_queue)) => super::Notice::info("Queue updated".to_owned()),
                Ok(Err(reason)) => super::Notice::error(format!("Queue update failed · {reason}")),
                Err(error) => super::Notice::error(format!("Queue update failed · {error}")),
            };
            Completion::Queue {
                session,
                text,
                recalled: None,
            }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: None,
                kind: SettlingKind::Queue,
            },
        );
        Ok(())
    }

    /// Recalls one undispatched local entry into this reader's durable draft.
    fn dispatch_local_recall(
        &mut self,
        service: &mut ClientService,
        effects: &mut JoinSet<Completion>,
        session: SessionKey,
        snapshot: &ServerSnapshot,
        id: u64,
        revision: u64,
    ) -> Result<()> {
        anyhow::ensure!(
            snapshot.status == ConnectionStatus::Ready,
            "the harness is not connected"
        );
        let target = snapshot
            .active
            .as_ref()
            .filter(|active| active.key == session)
            .map(|active| active.target.clone())
            .context("the local queue belongs to a different session")?;
        let handle = service
            .coordinator()
            .servers()
            .handle(session.server())
            .cloned()
            .context("the harness is not attached")?;
        let scope = crate::draft_store::scope(&session);
        self.queue.set_pending(true);
        let task = effects.spawn(async move {
            match scope
                .recall_local_queue_entry(&handle, target, id, revision)
                .await
            {
                Ok(QueueRecallOutcome::Recalled(record)) => Completion::Queue {
                    session,
                    text: super::Notice::info("Recalled the queued prompt".to_owned()),
                    recalled: Some(record.text),
                },
                Ok(QueueRecallOutcome::Refused(refusal)) => Completion::Queue {
                    session,
                    text: super::Notice::error(format!("Recall refused · {refusal}")),
                    recalled: None,
                },
                Ok(QueueRecallOutcome::Unavailable(reason)) => Completion::Queue {
                    session,
                    text: super::Notice::error(format!("Recall unavailable · {reason}")),
                    recalled: None,
                },
                Err(error) => Completion::Queue {
                    session,
                    text: super::Notice::error(format!("Recall failed · {error}")),
                    recalled: None,
                },
                Ok(_) => Completion::Queue {
                    session,
                    text: super::Notice::error("Recall did not complete".to_owned()),
                    recalled: None,
                },
            }
        });
        self.settling.insert(
            task.id(),
            Settling {
                session: None,
                kind: SettlingKind::Queue,
            },
        );
        Ok(())
    }
}
