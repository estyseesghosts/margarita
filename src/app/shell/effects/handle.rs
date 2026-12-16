//! The one handle for background work.
//!
//! Every spawned operation goes through this type, so the shell has a single
//! place to start, join, count and abort tasks. The `JoinSet` inside never
//! escapes: no caller can hold a task handle that outlives the effects it
//! belongs to.
//!
//! Each operation gets a named constructor as it moves here; for now the
//! generic `spawn` is the only entry point, and call sites still carry their
//! own completion values.

use std::future::Future;

use tokio::task::AbortHandle;
use tokio::task::Id;
use tokio::task::JoinError;
use tokio::task::JoinSet;

use identity::SessionKey;
use runtime::InboxMutationOutcome;
use runtime::QueueRecallOutcome;

use crate::app::notice::Notice;
use crate::app::shell::operations::switch_notice;

use super::super::Completion;

/// The set of operations running on behalf of the shell.
pub(in crate::app::shell) struct Effects {
    tasks: JoinSet<Completion>,
}

impl Effects {
    pub(in crate::app::shell) fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
        }
    }

    /// Spawns one operation. The returned handle identifies the task for
    /// settling bookkeeping and can abort it.
    pub(in crate::app::shell) fn spawn<F>(&mut self, future: F) -> AbortHandle
    where
        F: Future<Output = Completion> + Send + 'static,
    {
        self.tasks.spawn(future)
    }

    pub(in crate::app::shell) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    #[cfg(test)]
    pub(in crate::app::shell) fn len(&self) -> usize {
        self.tasks.len()
    }

    /// Aborts every task, e.g. when the event loop is exiting.
    pub(in crate::app::shell) fn abort_all(&mut self) {
        self.tasks.abort_all();
    }

    pub(in crate::app::shell) async fn join_next(
        &mut self,
    ) -> Option<Result<Completion, JoinError>> {
        self.tasks.join_next().await
    }

    pub(in crate::app::shell) async fn join_next_with_id(
        &mut self,
    ) -> Option<Result<(Id, Completion), JoinError>> {
        self.tasks.join_next_with_id().await
    }
}

impl Effects {
    /// Persists one draft, expanded or removed, and reports the outcome.
    pub(in crate::app::shell) fn save_draft(
        &mut self,
        storage: storage_redb::StorageHandle,
        session: SessionKey,
        text: String,
        revision: u64,
    ) {
        self.spawn(async move {
            let scope = crate::draft_store::scope(&session);
            let result = if text.is_empty() {
                storage
                    .remove_draft(session.server(), scope.key(), revision)
                    .await
                    .map(|_| ())
            } else {
                let record = crate::draft_store::draft_record(&text, revision);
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

    /// Writes one session's deferred model choice.
    pub(in crate::app::shell) fn save_pending_model(
        &mut self,
        storage: storage_redb::StorageHandle,
        session: SessionKey,
        model: Option<harness_api::ModelRef>,
    ) {
        let key = pending_model_key(&session);
        self.spawn(async move {
            let result = match model {
                Some(model) => match encode_pending_model(&model) {
                    Some(value) => storage.write_preference(key, value).await,
                    None => storage.update_preference(key, |_| None).await.map(|_| ()),
                },
                None => storage.update_preference(key, |_| None).await.map(|_| ()),
            };
            Completion::PendingModelSaved {
                session,
                result: result.map_err(|error| error.to_string()),
            }
        });
    }

    /// Reads one session's persisted deferred model choice.
    pub(in crate::app::shell) fn load_pending_model(
        &mut self,
        storage: storage_redb::StorageHandle,
        session: SessionKey,
    ) {
        let key = pending_model_key(&session);
        self.spawn(async move {
            let result = match storage.read_preference(key).await {
                Ok(Some(value)) => decode_pending_model(&value)
                    .map(Some)
                    .ok_or_else(|| "stored pending model is corrupt".to_owned()),
                Ok(None) => Ok(None),
                Err(error) => Err(error.to_string()),
            };
            Completion::PendingModelLoaded { session, result }
        });
    }

    /// Dispatches one prepared prompt and reports its admission.
    pub(in crate::app::shell) fn send_prompt<F>(
        &mut self,
        dispatch: F,
        revision: u64,
    ) -> tokio::task::AbortHandle
    where
        F: Future<Output = client_core::OperationOutcome<runtime::SubmissionOutcome>>
            + Send
            + 'static,
    {
        self.spawn(async move {
            Completion::Prompt {
                result: Box::new(dispatch.await),
                revision,
            }
        })
    }

    /// Opens one session in the background: subscribes to its detail stream
    /// and, when a storage handle is attached, reads its stored composer and
    /// submissions. The completion carries every captured value so a later
    /// open cannot be mistaken for this one.
    pub(in crate::app::shell) fn open_session(
        &mut self,
        handle: Option<runtime::ServerHandle>,
        session: SessionKey,
        captured: client_core::draft_recovery::ComposerCapture,
        awaiting: Vec<u64>,
        storage: Option<storage_redb::StorageHandle>,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let (detail, detail_error) = match &handle {
                Some(handle) => match handle.subscribe_session(session.clone()).await {
                    Ok(detail) => (Some(detail), None),
                    Err(error) => (None, Some(error.to_string())),
                },
                None => (None, Some("the server is not attached".to_owned())),
            };
            let stored = match storage {
                Some(storage) => {
                    let scope = crate::draft_store::scope(&session);
                    async {
                        let draft = storage.read_draft(session.server(), scope.key()).await?;
                        let submissions = storage
                            .read_submissions(session.server(), scope.key())
                            .await?;
                        Ok::<_, storage_redb::StorageError>(
                            client_core::draft_recovery::StoredComposer { draft, submissions },
                        )
                    }
                    .await
                    .map_err(|error| error.to_string())
                }
                None => Ok(client_core::draft_recovery::StoredComposer {
                    draft: None,
                    submissions: Vec::new(),
                }),
            };
            Completion::Opened {
                session,
                detail,
                detail_error,
                stored,
                captured,
                awaiting,
            }
        })
    }

    /// Dispatches one prepared agent switch and reports the selection.
    pub(in crate::app::shell) fn switch_agent(
        &mut self,
        prepared: client_core::PreparedAgentSwitch,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            Completion::Notice {
                session: Some(session),
                text: switch_notice(prepared.dispatch().await),
            }
        })
    }

    /// Reads one session diff and reports it against its ticket.
    pub(in crate::app::shell) fn diff(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        from: Option<identity::MessageId>,
        ticket: client_core::DiffTicket,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let outcome = handle
                .session_diff(target, from, None, None)
                .await
                .unwrap_or_else(|error| runtime::DiffOutcome::Unavailable {
                    reason: error.to_string(),
                });
            Completion::Diff { ticket, outcome }
        })
    }

    /// Loads one older transcript page and reports it for its session.
    pub(in crate::app::shell) fn load_older(
        &mut self,
        access: client_core::SessionAccess,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match access.load_older().await {
                Ok(runtime::HistoryOutcome::Loaded { added, more }) => {
                    let suffix = if more { " · more available" } else { "" };
                    Notice::info(format!("Loaded {added} older messages{suffix}"))
                }
                Ok(runtime::HistoryOutcome::Exhausted) => {
                    Notice::info("No older messages".to_owned())
                }
                Ok(runtime::HistoryOutcome::Unavailable { reason }) => Notice::error(reason),
                Err(error) => Notice::error(error.to_string()),
            };
            Completion::OlderLoaded { session, text }
        })
    }

    /// Dispatches one prepared agent switch and reports it with the local
    /// revision it was admitted at.
    pub(in crate::app::shell) fn agent_switch(
        &mut self,
        prepared: client_core::PreparedAgentSwitch,
        session: SessionKey,
        revision: u64,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let outcome = prepared.dispatch().await;
            let succeeded = matches!(outcome.result, Ok(Ok(())));
            Completion::AgentSwitch {
                session,
                revision,
                text: switch_notice(outcome),
                succeeded,
            }
        })
    }

    /// Dispatches one prepared interrupt and reports it with the press it
    /// settles.
    pub(in crate::app::shell) fn interrupt(
        &mut self,
        prepared: client_core::PreparedInterrupt,
        session: SessionKey,
        press: u64,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = prepared
                .dispatch()
                .await
                .result
                .map_err(|error| error.to_string());
            Completion::Interrupt {
                session,
                press,
                result,
            }
        })
    }

    /// Dispatches one prepared command and reports its outcome at `revision`.
    pub(in crate::app::shell) fn command<F>(
        &mut self,
        dispatch: F,
        revision: u64,
    ) -> tokio::task::AbortHandle
    where
        F: Future<Output = client_core::OperationOutcome<runtime::CommandOutcome>> + Send + 'static,
    {
        self.spawn(async move {
            Completion::Command {
                result: dispatch.await,
                revision,
            }
        })
    }

    /// Dispatches one prepared interaction reply (permission or form) and
    /// reports it for its session.
    pub(in crate::app::shell) fn interaction<F>(
        &mut self,
        dispatch: F,
        session: SessionKey,
    ) -> tokio::task::AbortHandle
    where
        F: Future<Output = client_core::OperationOutcome<runtime::InteractionReplyOutcome>>
            + Send
            + 'static,
    {
        self.spawn(async move {
            Completion::Interaction {
                session,
                result: dispatch.await,
            }
        })
    }

    /// Retries the failing history tail for one session.
    pub(in crate::app::shell) fn refresh_session(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        session: SessionKey,
    ) {
        self.spawn(async move {
            let text = match handle.refresh_session(target).await {
                Ok(_) => Notice::info(String::new()),
                Err(error) => Notice::error(error.to_string()),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        });
    }

    /// Looks up mention candidates after the typing pause. The returned
    /// handle is kept so the next keystroke can abort this lookup.
    pub(in crate::app::shell) fn mention_files(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        query: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            let result = match handle.find_files(directory, query.clone()).await {
                Ok(Ok(entries)) => Ok(entries),
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.to_string()),
            };
            Completion::MentionFiles {
                session,
                query,
                result,
            }
        })
    }

    /// Dispatches one prepared server-inbox queue mutation and reports the
    /// outcome. `recalled` carries the text of a cancelled prompt that goes
    /// back into the composer when the cancel succeeds.
    pub(in crate::app::shell) fn queue_server_mutation(
        &mut self,
        prepared: client_core::PreparedQueueMutation,
        session: SessionKey,
        recalled: Option<String>,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let (text, recalled) = match prepared.dispatch().await.result {
                Ok(InboxMutationOutcome::Succeeded) if recalled.is_some() => {
                    (Notice::info(String::new()), recalled)
                }
                Ok(InboxMutationOutcome::Succeeded) => {
                    (Notice::info("Queue updated".to_owned()), None)
                }
                Ok(InboxMutationOutcome::Unknown { reason }) => (
                    Notice::error(format!("Queue update unknown · {reason}")),
                    None,
                ),
                Ok(
                    InboxMutationOutcome::Failed { reason }
                    | InboxMutationOutcome::LocalOverload { reason },
                ) => (Notice::error(reason), None),
                Err(error) => (Notice::error(error.to_string()), None),
            };
            Completion::Queue {
                session,
                text,
                recalled,
            }
        })
    }

    /// Sends one operation to the durable local queue.
    pub(in crate::app::shell) fn queue_local_mutation(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        request: runtime::QueueRequest,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match handle.queue(target, request).await {
                Ok(Ok(_queue)) => Notice::info("Queue updated".to_owned()),
                Ok(Err(reason)) => Notice::error(format!("Queue update failed · {reason}")),
                Err(error) => Notice::error(format!("Queue update failed · {error}")),
            };
            Completion::Queue {
                session,
                text,
                recalled: None,
            }
        })
    }

    /// Recalls one undispatched local entry into this reader's durable draft.
    pub(in crate::app::shell) fn queue_local_recall(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        id: u64,
        revision: u64,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        let scope = crate::draft_store::scope(&session);
        self.spawn(async move {
            match scope
                .recall_local_queue_entry(&handle, target, id, revision)
                .await
            {
                Ok(QueueRecallOutcome::Recalled(record)) => Completion::Queue {
                    session,
                    text: Notice::info("Recalled the queued prompt".to_owned()),
                    recalled: Some(record.text),
                },
                Ok(QueueRecallOutcome::Refused(refusal)) => Completion::Queue {
                    session,
                    text: Notice::error(format!("Recall refused · {refusal}")),
                    recalled: None,
                },
                Ok(QueueRecallOutcome::Unavailable(reason)) => Completion::Queue {
                    session,
                    text: Notice::error(format!("Recall unavailable · {reason}")),
                    recalled: None,
                },
                Err(error) => Completion::Queue {
                    session,
                    text: Notice::error(format!("Recall failed · {error}")),
                    recalled: None,
                },
                Ok(_) => Completion::Queue {
                    session,
                    text: Notice::error("Recall did not complete".to_owned()),
                    recalled: None,
                },
            }
        })
    }

    /// Dispatches one prepared named compaction command (the typed
    /// `/compact <arguments>` path) and reports its outcome as a compaction.
    pub(in crate::app::shell) fn compaction_command(
        &mut self,
        prepared: client_core::PreparedNamedCommand,
        revision: u64,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            // A compaction outcome, not a plain command: only the
            // compaction arm clears `compaction_requests`. Emitting
            // `Command` here wedged every later `/compact` for the
            // session behind the guard.
            Completion::Compaction {
                result: prepared.dispatch().await,
                revision,
                session,
            }
        })
    }

    /// Dispatches one prepared compaction and reports its outcome with the
    /// revision the request was admitted at.
    pub(in crate::app::shell) fn compaction(
        &mut self,
        prepared: client_core::PreparedCompaction,
        revision: u64,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            Completion::Compaction {
                result: prepared.dispatch().await,
                revision,
                session,
            }
        })
    }
}

impl Default for Effects {
    fn default() -> Self {
        Self::new()
    }
}

/// The storage key of one session's persisted pending model.
pub(in crate::app::shell) fn pending_model_key(session: &SessionKey) -> String {
    format!(
        "pending-model:{}:{}",
        session.server(),
        session.session().as_str()
    )
}

/// Encodes a pending model for storage.
pub(in crate::app::shell) fn encode_pending_model(model: &harness_api::ModelRef) -> Option<String> {
    serde_json::to_string(model).ok()
}

/// Decodes a persisted pending model. A corrupt record reads as none.
pub(in crate::app::shell) fn decode_pending_model(value: &str) -> Option<harness_api::ModelRef> {
    serde_json::from_str(value).ok()
}
