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
use std::sync::atomic::Ordering;

use anyhow::Context;

use tokio::task::AbortHandle;
use tokio::task::Id;
use tokio::task::JoinError;
use tokio::task::JoinSet;

use identity::ServerId;
use identity::SessionKey;
use runtime::supervisor::ChildWatching;
use runtime::InboxMutationOutcome;
use runtime::QueueRecallOutcome;

use crate::app::notice::Notice;
use crate::app::shell::open::OpenTask;
use crate::app::shell::operations::bounded_read;
use crate::app::shell::operations::switch_notice;
use crate::app::shell::operations::NEW_LOCATION_READ_TIMEOUT;

use super::super::app::PendingPrompt;
use super::super::Completion;

/// The completions of shell-owned effects that update local state rather
/// than a session family.
pub(in crate::app::shell) enum LocalCompletion {
    /// A child-watch enable or disable finished.
    ChildWatch {
        root: SessionKey,
        watching: ChildWatching,
        result: Result<(), String>,
    },
    /// A child listing finished.
    ChildListing {
        root: SessionKey,
        result: Result<(), String>,
    },
    /// The model switch before a prompt finished.
    ModelSwitched {
        session: SessionKey,
        model: harness_api::ModelRef,
        result: Result<(), String>,
        prompt: PendingPrompt,
    },
}

/// One finished effect from either the main or local set.
pub(in crate::app::shell) enum Joined {
    Main(Id, Completion),
    Local(Id, LocalCompletion),
}

/// The set of operations running on behalf of the shell.
pub(in crate::app::shell) struct Effects {
    tasks: JoinSet<Completion>,
    local: JoinSet<LocalCompletion>,
}

impl Effects {
    pub(in crate::app::shell) fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
            local: JoinSet::new(),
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

    pub(in crate::app::shell) fn spawn_local<F>(&mut self, future: F) -> AbortHandle
    where
        F: Future<Output = LocalCompletion> + Send + 'static,
    {
        self.local.spawn(future)
    }

    pub(in crate::app::shell) fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.local.is_empty()
    }

    #[cfg(test)]
    pub(in crate::app::shell) fn len(&self) -> usize {
        self.tasks.len()
    }

    #[cfg(test)]
    pub(in crate::app::shell) fn local_len(&self) -> usize {
        self.local.len()
    }

    #[cfg(test)]
    pub(in crate::app::shell) fn has_main(&self) -> bool {
        !self.tasks.is_empty()
    }

    #[cfg(test)]
    pub(in crate::app::shell) fn has_local(&self) -> bool {
        !self.local.is_empty()
    }

    /// Aborts every task, e.g. when the event loop is exiting.
    pub(in crate::app::shell) fn abort_all(&mut self) {
        self.tasks.abort_all();
        self.local.abort_all();
    }

    pub(in crate::app::shell) async fn join_next(
        &mut self,
    ) -> Option<Result<Completion, JoinError>> {
        self.tasks.join_next().await
    }

    #[cfg(test)]
    pub(in crate::app::shell) async fn join_next_with_id(
        &mut self,
    ) -> Option<Result<(Id, Completion), JoinError>> {
        self.tasks.join_next_with_id().await
    }

    #[cfg(test)]
    pub(in crate::app::shell) async fn join_local_with_id(
        &mut self,
    ) -> Option<Result<(Id, LocalCompletion), JoinError>> {
        self.local.join_next_with_id().await
    }

    /// Waits for the next finished effect in either set.
    pub(in crate::app::shell) async fn join_any_with_id(
        &mut self,
    ) -> Option<Result<Joined, JoinError>> {
        if self.tasks.is_empty() && self.local.is_empty() {
            return std::future::pending().await;
        }
        if self.tasks.is_empty() {
            return self
                .local
                .join_next_with_id()
                .await
                .map(|result| result.map(|(id, local)| Joined::Local(id, local)));
        }
        if self.local.is_empty() {
            return self
                .tasks
                .join_next_with_id()
                .await
                .map(|result| result.map(|(id, completion)| Joined::Main(id, completion)));
        }
        tokio::select! {
            result = self.tasks.join_next_with_id() => {
                result.map(|result| result.map(|(id, completion)| Joined::Main(id, completion)))
            }
            result = self.local.join_next_with_id() => {
                result.map(|result| result.map(|(id, local)| Joined::Local(id, local)))
            }
        }
    }
}

impl Effects {
    /// The notice for an acknowledged child interrupt. Acknowledgement is
    /// not confirmation that the child stopped, so the wording says only
    /// that the interrupt was requested.
    fn child_interrupt_notice() -> Notice {
        Notice::info("Child interrupt requested".to_owned())
    }

    /// Persists one draft, expanded or removed, and reports the outcome.
    pub(in crate::app::shell) fn save_draft(
        &mut self,
        storage: storage_redb::StorageHandle,
        attachments: Option<crate::draft_store::AttachmentStore>,
        session: SessionKey,
        text: String,
        revision: u64,
        pending: Vec<crate::draft_store::AdmittedAttachment>,
    ) {
        self.spawn(async move {
            let scope = crate::draft_store::scope(&session);
            // An attachment keeps the entry alive even when no text
            // accompanies it; only a draft with neither is removed.
            let result: Result<(), String> = if text.is_empty() && pending.is_empty() {
                let cleared = attachments.as_ref().map_or(Ok(()), |store| {
                    store
                        .persist(&scope, revision, &[], crate::draft_store::now_ms())
                        .map(|_| ())
                });
                match cleared {
                    Err(error) => Err(format!("could not clear saved attachments: {error}")),
                    Ok(()) => storage
                        .remove_draft(session.server(), scope.key(), revision)
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string()),
                }
            } else {
                let saved = match &attachments {
                    Some(store) => {
                        store.persist(&scope, revision, &pending, crate::draft_store::now_ms())
                    }
                    None if pending.is_empty() => Ok(Vec::new()),
                    None => Err(std::io::Error::other(
                        "attachments are pending but the attachment cache is not available",
                    )),
                };
                match saved {
                    Err(error) => Err(format!("could not save draft attachments: {error}")),
                    Ok(descriptors) => {
                        let record = crate::draft_store::draft_record(&text, revision, descriptors);
                        storage
                            .write_draft(session.server(), scope.key(), record)
                            .await
                            .map(|_| ())
                            .map_err(|error| error.to_string())
                    }
                }
            };
            Completion::DraftSaved { session, result }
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

    /// Opens one session in the background: asks the supervisor to open
    /// it, subscribes to its detail stream and, when a storage handle is
    /// attached, reads its stored composer and submissions. A newer open
    /// choice supersedes this one before it reaches the server.
    pub(in crate::app::shell) fn open_session(
        &mut self,
        task: OpenTask,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let session = task.session;
            let captured = task.captured;
            let awaiting = task.awaiting;
            if task.generation != task.latest_generation.load(Ordering::SeqCst) {
                return Completion::Opened {
                    session,
                    detail: None,
                    detail_error: None,
                    stored: Ok(client_core::draft_recovery::StoredComposer {
                        draft: None,
                        submissions: Vec::new(),
                    }),
                    captured,
                    awaiting: Vec::new(),
                };
            }
            let mut open_error = None;
            if let Some(handle) = &task.handle {
                if let Err(error) = handle
                    .send(runtime::ServerCommand::OpenSession(session.clone()))
                    .await
                {
                    open_error = Some(format!("request opening session {session}: {error}"));
                }
            }
            let (detail, detail_error) = match open_error {
                Some(error) => (None, Some(error)),
                None => match &task.handle {
                    Some(handle) => match handle.subscribe_session(session.clone()).await {
                        Ok(detail) => (Some(detail), None),
                        Err(error) => (None, Some(error.to_string())),
                    },
                    None => (None, Some("the server is not attached".to_owned())),
                },
            };
            let stored = match task.storage {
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

    /// Enables or disables child watching for one root session.
    pub(in crate::app::shell) fn watch_children(
        &mut self,
        handle: Option<runtime::ServerHandle>,
        root: SessionKey,
        watching: ChildWatching,
    ) -> tokio::task::AbortHandle {
        self.spawn_local(async move {
            let result = match handle {
                Some(handle) => handle
                    .watch_children(root.clone(), watching)
                    .await
                    .map_err(|error| error.to_string()),
                None => match watching {
                    ChildWatching::Unwatch => Ok(()),
                    ChildWatching::Watch => Err("no attached server handle".to_owned()),
                },
            };
            LocalCompletion::ChildWatch {
                root,
                watching,
                result,
            }
        })
    }

    /// Lists one root session's children for the watch reconciliation.
    pub(in crate::app::shell) fn list_children(
        &mut self,
        handle: runtime::ServerHandle,
        root: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn_local(async move {
            let result = handle
                .list_children(root.clone(), harness_api::SessionFilter::default())
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            LocalCompletion::ChildListing { root, result }
        })
    }

    /// Switches one session's model before a prompt is dispatched.
    pub(in crate::app::shell) fn switch_model_for_prompt(
        &mut self,
        prepared: client_core::PreparedModelSwitch,
        session: SessionKey,
        model: harness_api::ModelRef,
        prompt: PendingPrompt,
    ) -> tokio::task::AbortHandle {
        self.spawn_local(async move {
            let result = match prepared.dispatch().await.result {
                Ok(Ok(())) => Ok(()),
                Ok(Err(reason)) => Err(reason),
                Err(error) => Err(error.to_string()),
            };
            LocalCompletion::ModelSwitched {
                session,
                model,
                result,
                prompt,
            }
        })
    }

    /// Records a confirmed model in the shared per-server recent list.
    pub(in crate::app::shell) fn remember_model(
        &mut self,
        storage: storage_redb::StorageHandle,
        server: ServerId,
        model: harness_api::ModelRef,
    ) {
        self.spawn(async move {
            let mut recents = client_core::model_choice::RecentModels::default();
            recents.remember(server, model, super::super::operations::unix_millis());
            drop(
                storage
                    .update_preference(
                        client_core::model_choice::RECENT_MODELS_KEY.to_owned(),
                        move |stored| recents.merge_into_stored(stored.as_deref()),
                    )
                    .await,
            );
            Completion::Notice {
                session: None,
                text: Notice::info(String::new()),
            }
        });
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

    /// Creates one session and carries the navigation intent and pending
    /// draft to the completion.
    pub(in crate::app::shell) fn create_session<F>(
        &mut self,
        dispatch: F,
        intent: client_core::NavigationIntent,
        draft: Option<super::super::NewDraft>,
        follow: super::super::CreateFollow,
    ) -> tokio::task::AbortHandle
    where
        F: Future<Output = client_core::OperationOutcome<runtime::CreateSessionOutcome>>
            + Send
            + 'static,
    {
        self.spawn(async move {
            Completion::Created {
                result: dispatch.await,
                intent,
                draft,
                follow,
            }
        })
    }

    /// Replaces one server connection under the same identity and reports
    /// the request's outcome. The runtime reconciles after this; success
    /// means the replacement was accepted, not that the server is ready.
    pub(in crate::app::shell) fn reconnect(
        &mut self,
        handle: runtime::ServerHandle,
        connector: std::sync::Arc<dyn harness_api::Connector>,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match handle
                .replace_connection(runtime::ConnectionSpec { connector })
                .await
            {
                Ok(()) => Notice::info("Reconnecting…".to_owned()),
                Err(error) => Notice::error(format!("Reconnect failed · {error}")),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Asks the server service to re-read its configuration and reports
    /// the settled outcome. Success means the service accepted the reload
    /// and the runtime reconciled from it; a refusal names its reason and
    /// a lost reply is unknown, never success.
    pub(in crate::app::shell) fn reload_service(
        &mut self,
        handle: runtime::ServerHandle,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match handle.reload_service().await {
                Ok(runtime::CommandOutcome::Succeeded) => {
                    Notice::info("Service reloaded".to_owned())
                }
                Ok(
                    runtime::CommandOutcome::Rejected { reason }
                    | runtime::CommandOutcome::NotAdmitted { reason }
                    | runtime::CommandOutcome::LocalOverload { reason }
                    | runtime::CommandOutcome::Stale { reason },
                ) => Notice::error(format!("Service not reloaded · {reason}")),
                Ok(runtime::CommandOutcome::Unknown { reason }) => {
                    Notice::error(format!("Service reload unknown · {reason}"))
                }
                Ok(_) => Notice::error("Service reload not confirmed".to_owned()),
                Err(error) => Notice::error(format!("Service reload failed · {error}")),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Restarts the server service and reports the settled outcome. The
    /// runtime refuses a service this client does not own with the
    /// owner-naming reason; a refused restart is never reported as done.
    pub(in crate::app::shell) fn restart_service(
        &mut self,
        handle: runtime::ServerHandle,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match handle.restart_service().await {
                Ok(runtime::CommandOutcome::Succeeded) => {
                    Notice::info("Service restarted".to_owned())
                }
                Ok(
                    runtime::CommandOutcome::Rejected { reason }
                    | runtime::CommandOutcome::NotAdmitted { reason }
                    | runtime::CommandOutcome::LocalOverload { reason }
                    | runtime::CommandOutcome::Stale { reason },
                ) => Notice::error(format!("Service not restarted · {reason}")),
                Ok(runtime::CommandOutcome::Unknown { reason }) => {
                    Notice::error(format!("Service restart unknown · {reason}"))
                }
                Ok(_) => Notice::error("Service restart not confirmed".to_owned()),
                Err(error) => Notice::error(format!("Service restart failed · {error}")),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Starts one confirmed native review and reports it.
    pub(in crate::app::shell) fn start_review(
        &mut self,
        handle: runtime::ServerHandle,
        captured: identity::OperationTarget,
        target: harness_api::NativeReviewTarget,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match handle.start_confirmed_review(captured, target).await {
                Ok(runtime::CommandOutcome::Succeeded) => Notice::info("Review started".to_owned()),
                Ok(
                    runtime::CommandOutcome::Rejected { reason }
                    | runtime::CommandOutcome::NotAdmitted { reason }
                    | runtime::CommandOutcome::LocalOverload { reason }
                    | runtime::CommandOutcome::Stale { reason },
                ) => Notice::error(format!("Review not started · {reason}")),
                Ok(runtime::CommandOutcome::Unknown { reason }) => {
                    Notice::error(format!("Review start unknown · {reason}"))
                }
                Ok(_) => Notice::error("Review start not confirmed".to_owned()),
                Err(error) => Notice::error(format!("Review failed · {error}")),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Removes conversation history before one boundary and reports it.
    pub(in crate::app::shell) fn history_revert(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        before: identity::MessageId,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = handle
                .revert_history(target, before)
                .await
                .map_err(|error| error.to_string());
            Completion::HistoryRevert { session, result }
        })
    }

    /// Reads the catalog, default model and pins for one new-session target
    /// and reports them for its scope.
    pub(in crate::app::shell) fn new_location_read<C, D>(
        &mut self,
        catalogs: anyhow::Result<C>,
        default: anyhow::Result<D>,
        storage: Option<storage_redb::StorageHandle>,
        scope: super::super::NewLocationRead,
        pin_location: String,
    ) -> tokio::task::AbortHandle
    where
        C: Future<Output = anyhow::Result<()>> + Send + 'static,
        D: Future<Output = anyhow::Result<Option<harness_api::ModelRef>>> + Send + 'static,
    {
        let pin_server = scope.server;
        self.spawn(async move {
            let result = async {
                bounded_read(
                    catalogs?,
                    NEW_LOCATION_READ_TIMEOUT,
                    "the location catalog read",
                )
                .await?;
                let server_default = bounded_read(
                    default?,
                    NEW_LOCATION_READ_TIMEOUT,
                    "the server default model read",
                )
                .await?;
                let (project_pin, application_pin) = match storage {
                    Some(storage) => {
                        let project = storage
                            .read_preference(crate::model_defaults::key(
                                crate::model_defaults::DefaultScope::Project,
                                pin_server,
                                &pin_location,
                            ))
                            .await
                            .context("read the project model default")?;
                        let application = storage
                            .read_preference(crate::model_defaults::key(
                                crate::model_defaults::DefaultScope::User,
                                pin_server,
                                &pin_location,
                            ))
                            .await
                            .context("read the application model default")?;
                        (
                            crate::model_defaults::decode_for_new_session(
                                project.as_deref(),
                                "project",
                            )
                            .map_err(anyhow::Error::msg)?,
                            crate::model_defaults::decode_for_new_session(
                                application.as_deref(),
                                "user",
                            )
                            .map_err(anyhow::Error::msg)?,
                        )
                    }
                    None => (None, None),
                };
                Ok(super::super::NewLocationDefaults {
                    server_default,
                    project_pin,
                    application_pin,
                })
            }
            .await;
            Completion::NewLocationRead { scope, result }
        })
    }

    /// Changes one session's native goal and reports it, restoring the
    /// typed text on the failure paths.
    pub(in crate::app::shell) fn goal_change(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        action: harness_api::NativeGoalAction,
        session: SessionKey,
        typed: Option<String>,
        echo: Option<String>,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let outcome = handle.change_native_goal(target, action).await;
            let succeeded = matches!(outcome, Ok(runtime::CommandOutcome::Succeeded));
            let restore = if succeeded { None } else { typed };
            // Only a confirmed change is echoed; a failure leaves no row.
            let echo = if succeeded { echo } else { None };
            let text = match outcome {
                Ok(runtime::CommandOutcome::Succeeded) => Notice::info("Goal updated".to_owned()),
                Ok(
                    runtime::CommandOutcome::Rejected { reason }
                    | runtime::CommandOutcome::NotAdmitted { reason }
                    | runtime::CommandOutcome::LocalOverload { reason }
                    | runtime::CommandOutcome::Stale { reason },
                ) => Notice::error(format!("Goal not changed · {reason}")),
                Ok(runtime::CommandOutcome::Unknown { reason }) => {
                    Notice::error(format!("Goal change unknown · {reason}"))
                }
                Ok(_) => Notice::error("Goal change not confirmed".to_owned()),
                Err(error) => Notice::error(format!("Goal change failed · {error}")),
            };
            Completion::GoalChange {
                session,
                text,
                restore,
                echo,
            }
        })
    }

    /// Cycles one session's permission mode and re-reads the policy the
    /// server reports afterwards.
    pub(in crate::app::shell) fn permission_cycle(
        &mut self,
        prepared: client_core::PreparedNamedCommand,
        handle: runtime::ServerHandle,
        location: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let dispatch = match prepared.dispatch().await.result {
                Ok(runtime::CommandOutcome::Succeeded) => Ok(()),
                Ok(runtime::CommandOutcome::Rejected { reason })
                | Ok(runtime::CommandOutcome::NotAdmitted { reason })
                | Ok(runtime::CommandOutcome::LocalOverload { reason })
                | Ok(runtime::CommandOutcome::Unknown { reason })
                | Ok(runtime::CommandOutcome::Stale { reason }) => Err(reason),
                Ok(_) => Err("The permission cycle result is unknown".to_owned()),
                Err(error) => Err(error.to_string()),
            };
            let policy = match &dispatch {
                Ok(()) => match handle.permission_policy(location.clone()).await {
                    Ok(reported) => reported,
                    Err(error) => Err(error.to_string()),
                },
                Err(reason) => Err(reason.clone()),
            };
            Completion::PermissionCycle {
                session,
                location,
                dispatch,
                policy,
            }
        })
    }

    /// Dispatches one typed permission-policy change and reports the
    /// policy it requested, so the notice never claims more than the
    /// request the harness accepted.
    pub(in crate::app::shell) fn set_permission_policy(
        &mut self,
        prepared: client_core::PreparedSessionAction,
        session: SessionKey,
        policy: harness_api::PermissionPolicy,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let outcome = prepared.dispatch().await;
            let result = match outcome.result {
                Ok(Ok(())) => Ok(()),
                Ok(Err(reason)) => Err(reason),
                Err(error) => Err(error.to_string()),
            };
            Completion::PermissionSet {
                session,
                policy,
                result,
            }
        })
    }

    /// Dispatches one typed session change (file undo or redo, permission
    /// mode) and reports it under the label its notice names.
    pub(in crate::app::shell) fn session_action(
        &mut self,
        prepared: client_core::PreparedSessionAction,
        session: SessionKey,
        label: String,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            Completion::SessionAction {
                session,
                label,
                result: prepared.dispatch().await,
            }
        })
    }

    /// Dispatches one transient side question and reports its outcome for
    /// the session that asked.
    pub(in crate::app::shell) fn side_question(
        &mut self,
        prepared: client_core::PreparedSideQuestion,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            Completion::SideQuestion {
                session,
                result: prepared.dispatch().await,
            }
        })
    }

    /// Reads one session's stored plan and reports it to the plan view.
    pub(in crate::app::shell) fn plan_load(
        &mut self,
        storage: storage_redb::StorageHandle,
        session: SessionKey,
        notice: Notice,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let state = match storage
                .read_plan(session.server(), session.session().clone())
                .await
            {
                Ok(Some(record)) => match client_core::GoalPlan::decode(&session, &record.body) {
                    Ok(plan) => crate::plan::PlanState::Loaded(plan),
                    Err(error) => crate::plan::PlanState::Unreadable(error.to_string()),
                },
                Ok(None) => crate::plan::PlanState::Missing,
                Err(error) => crate::plan::PlanState::Unreadable(error.to_string()),
            };
            Completion::Plan {
                session,
                state,
                notice,
            }
        })
    }

    /// Saves one plan edit and reports the resulting state.
    pub(in crate::app::shell) fn plan_save(
        &mut self,
        storage: storage_redb::StorageHandle,
        session: SessionKey,
        project: Option<String>,
        edit: client_core::PlanEdit,
        done: String,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let (state, notice) = match super::super::operations::save_plan_document(
                &storage,
                &session,
                project.as_deref(),
                &edit,
            )
            .await
            {
                Ok((plan, retried)) => (
                    crate::plan::PlanState::Loaded(plan),
                    if retried {
                        Notice::info(format!("{done} Saved on top of a newer change."))
                    } else {
                        Notice::info(done)
                    },
                ),
                Err(reason) => (
                    crate::plan::PlanState::Unreadable(reason.clone()),
                    Notice::error(format!("Not saved: {reason}")),
                ),
            };
            Completion::Plan {
                session,
                state,
                notice,
            }
        })
    }

    /// Interrupts one child session and reports it for the session whose
    /// notice shows the result.
    pub(in crate::app::shell) fn interrupt_child(
        &mut self,
        access: client_core::SessionAccess,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match access.interrupt_child().await {
                Ok(Ok(())) => Self::child_interrupt_notice(),
                Ok(Err(reason)) => Notice::error(reason),
                Err(error) => Notice::error(error.to_string()),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Kills one running background shell and reports it.
    pub(in crate::app::shell) fn kill_shell(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        shell_id: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match handle.remove_shell(target, shell_id).await {
                Ok(Ok(())) => Notice::info("Shell killed".to_owned()),
                Ok(Err(reason)) => Notice::error(reason),
                Err(error) => Notice::error(error.to_string()),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Exports one session transcript and reports where it landed.
    pub(in crate::app::shell) fn export(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        destination: std::path::PathBuf,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match crate::export::export(handle, target, destination).await {
                Ok(messages) => Notice::info(format!("Exported {messages} messages")),
                Err(error) => Notice::error(format!("Export failed · {error:#}")),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Dispatches one prepared session mutation and carries its navigation
    /// intent to the completion.
    pub(in crate::app::shell) fn mutation(
        &mut self,
        prepared: client_core::PreparedSessionMutation,
        intent: Option<client_core::NavigationIntent>,
        action: client_core::SessionMutation,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            Completion::Mutation {
                result: prepared.dispatch().await,
                intent,
                action,
            }
        })
    }

    /// Reads one location's permission rules and reports them for its session.
    pub(in crate::app::shell) fn permission_rules(
        &mut self,
        handle: runtime::ServerHandle,
        location: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.permission_rules(location).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::PermissionRules { session, result }
        })
    }

    /// Reads one location's permission policy and reports it for its session.
    pub(in crate::app::shell) fn permission_policy(
        &mut self,
        handle: runtime::ServerHandle,
        location: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.permission_policy(location.clone()).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::PermissionPolicy {
                session,
                location,
                result,
            }
        })
    }

    /// Reads one form by identity and reports it to the open question.
    pub(in crate::app::shell) fn form_get(
        &mut self,
        handle: runtime::ServerHandle,
        key: interactions::FormKey,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.form_get(key.clone()).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::FormGet {
                session,
                key,
                result,
            }
        })
    }

    /// Imports one session document from a local path and reports the outcome.
    pub(in crate::app::shell) fn import_session(
        &mut self,
        handle: runtime::ServerHandle,
        path: std::path::PathBuf,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let source = runtime::SessionImportSource::Path(path);
            let result = handle.import_session_document(source, None).await;
            Completion::Imported { session, result }
        })
    }

    /// Lists one directory and reports it as mention candidates.
    pub(in crate::app::shell) fn list_files(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        path: String,
        query: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.list_files(directory, path).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::MentionFiles {
                session,
                query,
                result,
            }
        })
    }

    /// Lists the location's shells and reports them to the jobs overlay.
    pub(in crate::app::shell) fn list_shells(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.list_shells(directory).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::ShellInventory { session, result }
        })
    }

    /// Reads one shell's record and reports it to the jobs overlay.
    pub(in crate::app::shell) fn read_shell(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        shell_id: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.read_shell(directory, shell_id.clone()).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::ShellRecord {
                session,
                shell_id,
                result,
            }
        })
    }

    /// Performs one repository read and reports it to the changes panel.
    pub(in crate::app::shell) fn vcs_read(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        request: runtime::VcsReadRequest,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.vcs_read(directory, request.clone()).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::VcsRead {
                session,
                request,
                result,
            }
        })
    }

    /// Reads aggregate activity and reports it for the /usage overlay.
    pub(in crate::app::shell) fn session_stats(
        &mut self,
        handle: runtime::ServerHandle,
        query: harness_api::StatsQuery,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.session_stats(query).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::SessionStats { session, result }
        })
    }

    /// Reads one location's account usage windows and reports them for its session.
    pub(in crate::app::shell) fn usage_limits(
        &mut self,
        handle: runtime::ServerHandle,
        location: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.usage_limits(location).await {
                Ok(Ok(Some(report))) => Ok(report),
                Ok(Ok(None)) => Err("the harness reported no usage windows".to_owned()),
                Ok(Err(message)) => Err(message),
                Err(error) => Err(error.to_string()),
            };
            Completion::UsageLimits { session, result }
        })
    }

    /// Reads the diff a rewind preview ticket names and reports it back.
    pub(in crate::app::shell) fn rewind_preview(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        ticket: client_core::DiffTicket,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let from = ticket.range().from.clone();
            let to = ticket.range().to.clone();
            let result = match handle.session_diff(target, from, to, Some(3)).await {
                Ok(runtime::DiffOutcome::Loaded { files }) => Ok(files),
                Ok(runtime::DiffOutcome::Unavailable { reason }) => Err(reason),
                Err(error) => Err(error.to_string()),
            };
            Completion::RewindPreview { ticket, result }
        })
    }

    /// Dispatches one prepared revert step and reports it for its session.
    pub(in crate::app::shell) fn revert<F>(
        &mut self,
        dispatch: F,
        session: SessionKey,
        step: super::super::RevertStep,
    ) -> tokio::task::AbortHandle
    where
        F: Future<Output = client_core::OperationOutcome<runtime::RevertOutcome>> + Send + 'static,
    {
        self.spawn(async move {
            Completion::Revert {
                session,
                step,
                result: dispatch.await,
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

    /// Dispatches one prepared read receipt. It paints nothing: the
    /// session family logs only an outcome that is not routine.
    pub(in crate::app::shell) fn mark_view(
        &mut self,
        prepared: client_core::PreparedMarkView,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            Completion::MarkViewed {
                session,
                result: prepared.dispatch().await,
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
        form: Option<interactions::FormKey>,
    ) -> tokio::task::AbortHandle
    where
        F: Future<Output = client_core::OperationOutcome<runtime::InteractionReplyOutcome>>
            + Send
            + 'static,
    {
        self.spawn(async move {
            Completion::Interaction {
                session,
                form,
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

    /// Runs one location catalog read in the background and reports only a
    /// failure. A successful read shows through the snapshot.
    pub(in crate::app::shell) fn location_catalogs(
        &mut self,
        read: impl Future<Output = anyhow::Result<()>> + Send + 'static,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let text = match read.await {
                Ok(()) => Notice::info(String::new()),
                Err(error) => Notice::error(format!("Catalog read failed · {error:#}")),
            };
            Completion::Notice {
                session: Some(session),
                text,
            }
        })
    }

    /// Sends one MCP mutation through the attached supervisor and reports it
    /// for the overlay that dispatched it.
    pub(in crate::app::shell) fn mcp_mutation(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        action: crate::app::shell::mcp::McpAction,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match &action {
                crate::app::shell::mcp::McpAction::Add(config) => {
                    handle.add_mcp_server(directory, config.clone()).await
                }
                crate::app::shell::mcp::McpAction::Remove(name) => {
                    handle.remove_mcp_server(directory, name.clone()).await
                }
                crate::app::shell::mcp::McpAction::Connect(name) => {
                    handle.connect_mcp_server(directory, name.clone()).await
                }
                crate::app::shell::mcp::McpAction::Disconnect(name) => {
                    handle.disconnect_mcp_server(directory, name.clone()).await
                }
            };
            Completion::McpMutation {
                session,
                action,
                result: settle_command(result),
            }
        })
    }

    /// Reads one location's MCP resources and reports them for the server
    /// whose view asked.
    pub(in crate::app::shell) fn mcp_resources(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        server: String,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle.mcp_resources(directory).await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            Completion::McpResources {
                session,
                server,
                result,
            }
        })
    }

    /// Reads one bounded skill file and reports it with the view identity
    /// that requested it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the read carries the handle, the location, the skill identity, the path, the budget and the owning session; a bag would hide which is which"
    )]
    pub(in crate::app::shell) fn skill_read(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        skill_id: String,
        name: String,
        path: String,
        max_bytes: usize,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = match handle
                .skill_file(directory, skill_id.clone(), path.clone(), max_bytes)
                .await
            {
                Ok(Ok(file)) => Ok(String::from_utf8_lossy(&file.bytes).into_owned()),
                Ok(Err(reason)) => Err(reason),
                Err(error) => Err(error.to_string()),
            };
            Completion::SkillFile {
                session,
                read: crate::app::shell::skills::SkillRead {
                    skill_id,
                    name,
                    path,
                },
                result,
            }
        })
    }

    /// Sends one skill configuration write through the attached supervisor
    /// and reports it for the overlay that dispatched it.
    pub(in crate::app::shell) fn skill_config(
        &mut self,
        handle: runtime::ServerHandle,
        directory: String,
        action: crate::app::shell::skills::SkillConfigAction,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let outcome = match &action {
                crate::app::shell::skills::SkillConfigAction::Enable {
                    selector, enabled, ..
                } => {
                    handle
                        .set_skill_enabled(directory, selector.clone(), *enabled)
                        .await
                }
                crate::app::shell::skills::SkillConfigAction::ExtraRoots { roots, .. } => {
                    handle.set_skill_extra_roots(directory, roots.clone()).await
                }
            };
            Completion::SkillConfigured {
                session,
                action,
                outcome,
            }
        })
    }

    /// Activates one skill in a session with the reader's resume choice and
    /// reports it.
    pub(in crate::app::shell) fn skill_activate(
        &mut self,
        handle: runtime::ServerHandle,
        target: identity::OperationTarget,
        skill_id: String,
        name: String,
        resume: Option<bool>,
        session: SessionKey,
    ) -> tokio::task::AbortHandle {
        self.spawn(async move {
            let result = settle_command(handle.activate_skill(target, skill_id, resume).await);
            Completion::SkillActivated {
                session,
                name,
                result,
            }
        })
    }
}

/// Settles one runtime command reply as an overlay's success or failure text.
fn settle_command(
    outcome: Result<runtime::CommandOutcome, runtime::RuntimeError>,
) -> Result<(), String> {
    match outcome {
        Ok(runtime::CommandOutcome::Succeeded) => Ok(()),
        Ok(
            runtime::CommandOutcome::Rejected { reason }
            | runtime::CommandOutcome::NotAdmitted { reason }
            | runtime::CommandOutcome::LocalOverload { reason }
            | runtime::CommandOutcome::Unknown { reason }
            | runtime::CommandOutcome::Stale { reason },
        ) => Err(reason),
        Ok(_) => Err("the server did not settle the command".to_owned()),
        Err(error) => Err(error.to_string()),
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

#[cfg(test)]
mod tests {
    use super::Effects;

    #[test]
    fn child_interrupt_acknowledgement_is_not_claimed_as_stopped() {
        let notice = Effects::child_interrupt_notice();
        assert_eq!(notice.text, "Child interrupt requested");
    }
}
