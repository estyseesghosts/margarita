//! Prompt completions: the arms that settle prompt-owned work.
//!
//! Each arm carries the session, revision or ticket it was dispatched with,
//! so a reply settles exactly what it was about, never the current route.

use super::super::operations::pin_applies;
use super::super::App;
use super::super::Completion;
use super::super::NewModelSource;
use super::super::Notice;
use crate::service::ClientService;
use identity::SessionKey;
use client_core::ComposerContent;
use runtime::CreateSessionOutcome;
use runtime::SubmissionOutcome;

impl App {
    /// Shows a notice for `session` when it is on screen, or keeps the newest
    /// failure for a background session until that session is opened again.
    /// A success drops a kept failure there.
    pub(super) fn deliver_session_notice(&mut self, session: &SessionKey, notice: Notice) {
        let current = self.conversation.session.as_ref() == Some(session);
        if notice.tone == crate::app::notice::Tone::Error {
            if current {
                self.notice = notice;
                self.pending_notices.remove(session);
            } else {
                self.pending_notices.insert(session.clone(), notice);
            }
        } else {
            self.pending_notices.remove(session);
            if current {
                self.notice = notice;
            }
        }
    }

    pub(super) async fn complete_prompt(
        &mut self,
        service: &mut ClientService,
        completion: Completion,
    ) {
        match completion {
            Completion::Prompt { result, revision } => {
                let session = result.session.clone();
                let mut notice = match &result.result {
                    Ok(SubmissionOutcome::Accepted { .. }) => {
                        Notice::info("Prompt accepted".to_owned())
                    }
                    Ok(SubmissionOutcome::NotAdmitted { reason, .. }) => {
                        Notice::error(format!("Prompt kept · {reason}"))
                    }
                    Ok(SubmissionOutcome::Unknown { reason, .. }) => {
                        Notice::error(format!("Admission unknown · {reason}"))
                    }
                    Err(error) => Notice::error(format!("Prompt kept · {error}")),
                };
                if let Some(session) = &session {
                    if let Err(error) = self.finish_prompt_draft(session, revision, &result).await {
                        notice = Notice::error(format!(
                            "Prompt · could not reconcile saved draft · {error}"
                        ));
                    }
                }
                drop(service.coordinator_mut().settle_prompt(
                    *result,
                    self.conversation.session.as_ref(),
                    ComposerContent::HasText,
                ));
                if let Some(session) = &session {
                    self.deliver_session_notice(session, notice);
                }
            }
            Completion::Created {
                result,
                intent,
                draft,
                follow,
            } => {
                self.dispatches.set_creating(false);
                match result.result {
                    Ok(CreateSessionOutcome::Created { session }) => {
                        self.catalog.create_baseline = None;
                        match follow.purpose {
                            // Landing waits for the refreshed listing, so a
                            // create that outran its catalog entry cannot
                            // fail the open.
                            super::super::CreatePurpose::Clear => {
                                self.park_created(session, follow.purpose, follow.permission)
                            }
                            super::super::CreatePurpose::New => {
                                self.land_created(service, session, &intent, draft).await;
                            }
                        }
                    }
                    Ok(CreateSessionOutcome::Unknown { reason }) => {
                        // The daemon may have created the session even
                        // though the outcome is unknown (for example an
                        // agent-set failure after creation). The listing
                        // that proves it reconciles asynchronously, so
                        // act on this snapshot only when it already
                        // shows the candidate; otherwise park the
                        // outcome and let each refresh re-check. The
                        // initial prompt is never staged into a merely
                        // candidate session: identity is not proven.
                        let baseline = self.catalog.create_baseline.take();
                        let location =
                            draft
                                .as_ref()
                                .map(|draft| draft.target.0.clone())
                                .or_else(|| {
                                    self.catalog
                                        .new_choice_target
                                        .as_ref()
                                        .map(|(location, _)| location.clone())
                                });
                        match (baseline, location) {
                            (Some(baseline), Some(location)) => {
                                let candidates = Self::unknown_candidates(
                                    &baseline, service, &intent, &location,
                                );
                                match candidates.len() {
                                    1 => {
                                        let session =
                                            candidates.into_iter().next().expect("one candidate");
                                        if service
                                            .coordinator()
                                            .navigation_eligible(&intent, session.server())
                                        {
                                            self.land_created(service, session, &intent, None)
                                                .await;
                                            self.notice_error(format!(
                                                "{reason} · opened the new session; initial prompt kept, not sent, because creation was unconfirmed"
                                            ));
                                        } else {
                                            self.notice_error(reason);
                                        }
                                    }
                                    0 => {
                                        let sessions_revision = service
                                            .snapshot(intent.server)
                                            .map(|snapshot| snapshot.sessions_revision)
                                            .unwrap_or(0);
                                        self.catalog.pending_unknown_create =
                                            Some(super::super::PendingUnknownCreate {
                                                baseline,
                                                intent,
                                                location,
                                                reason: reason.clone(),
                                                sessions_revision,
                                                listings_without_candidate: 0,
                                            });
                                        self.notice_error(reason);
                                    }
                                    count => {
                                        self.notice_error(format!(
                                            "{reason} · {count} new sessions appeared at this location, so none was opened and the draft was kept"
                                        ));
                                    }
                                }
                            }
                            _ => self.notice_error(reason),
                        }
                    }
                    Ok(
                        CreateSessionOutcome::Rejected { reason }
                        | CreateSessionOutcome::Stale { reason }
                        | CreateSessionOutcome::LocalOverload { reason },
                    ) => {
                        self.catalog.create_baseline = None;
                        self.notice_error(reason);
                    }
                    Ok(_) => self.notice_error("Session creation could not be confirmed"),
                    Err(error) => self.notice_error(error.to_string()),
                }
            }
            Completion::NewLocationRead { scope, result } => {
                if result.is_err() {
                    // Off the active reads, onto the retry set: the
                    // scope must not wedge this epoch, nor hot-retry.
                    self.catalog.new_location_reads.remove(&scope);
                    self.catalog.new_location_failed_reads.insert(scope.clone());
                } else {
                    self.catalog.new_location_failed_reads.remove(&scope);
                }
                let current_epoch = service
                    .snapshot(scope.server)
                    .map(|snapshot| snapshot.epoch);
                let target = (scope.location.clone(), scope.server);
                if current_epoch == Some(scope.epoch) {
                    let models = self
                        .catalog
                        .new_snapshot
                        .as_ref()
                        .filter(|snapshot| snapshot.server == target.1)
                        .and_then(|snapshot| snapshot.catalog_for_location(&target.0))
                        .and_then(|catalog| catalog.models.loaded());
                    let choice = if self.catalog.new_choice_target.as_ref() == Some(&target) {
                        Some(&mut self.catalog.new_choice)
                    } else {
                        self.catalog.new_choices.get_mut(&target)
                    };
                    match result {
                        Ok(defaults) => {
                            // A pin is a chosen default, so it outranks both
                            // inheritance from the newest session and the
                            // server's value. An explicit CLI or picker choice
                            // is never replaced.
                            let pinned = [defaults.project_pin, defaults.application_pin]
                                .into_iter()
                                .flatten()
                                .filter_map(|preference| preference.model)
                                .find(|model| pin_applies(model, models));
                            if let Some(choice) = choice.filter(|choice| {
                                matches!(
                                    choice.model_source,
                                    NewModelSource::ServerDefault
                                        | NewModelSource::Inherited
                                        | NewModelSource::Pin
                                )
                            }) {
                                if let Some(model) = pinned {
                                    choice.model = Some(model);
                                    choice.model_source = NewModelSource::Pin;
                                } else if matches!(
                                    choice.model_source,
                                    NewModelSource::ServerDefault | NewModelSource::Pin
                                ) {
                                    choice.model = defaults.server_default;
                                    choice.model_source = NewModelSource::ServerDefault;
                                }
                            }
                        }
                        Err(error)
                            if self.screen.choosing_new()
                                && self.catalog.new_choice_target.as_ref() == Some(&target) =>
                        {
                            self.notice_error(format!(
                                "Could not read new-session defaults · {error}"
                            ));
                        }
                        Err(_) => {} // A detached target cannot replace the visible notice.
                    }
                }
            }
            Completion::MentionFiles {
                session,
                query,
                result,
            } => {
                if self.conversation.session.as_ref() == Some(&session)
                    && query == self.composer.mention_files.1
                {
                    self.composer.mention_lookup = None;
                    match result {
                        Ok(entries) => {
                            self.composer.mention_error = None;
                            let entries =
                                crate::completion::filter_mention_entries(&query, entries);
                            self.composer.mention_files = (query.clone(), query, entries);
                        }
                        Err(message) => {
                            self.composer.mention_error = Some((query, message));
                        }
                    }
                }
            }
            Completion::OlderLoaded { session, text } => {
                self.conversation.loading_older = false;
                self.deliver_session_notice(&session, text);
            }
            Completion::Opened { .. } => {
                super::super::open::complete_opened(
                    &mut self.conversation,
                    &mut self.composer,
                    &mut self.persistence,
                    &self.screen,
                    &mut self.notice,
                    service,
                    completion,
                )
                .await;
            }
            Completion::PendingModelSaved { session, result } => {
                self.composer.pending_model_save_inflight.remove(&session);
                if let Err(error) = result {
                    self.composer.pending_model_saves.insert(session.clone());
                    self.deliver_session_notice(
                        &session,
                        Notice::error(format!(
                            "Pending model could not be saved \u{b7} {error}"
                        )),
                    );
                }
            }
            Completion::PendingModelLoaded { session, result } => {
                // The load is finished either way: leaving the session in
                // the set would drop its deferred model for the process
                // lifetime after one transient failure.
                self.composer.pending_model_loads.remove(&session);
                match result {
                    Ok(Some(model)) => {
                        // A choice deferred after the load was scheduled
                        // wins: never overwrite a live pending entry with
                        // the loaded one.
                        self.composer.pending_models.entry(session).or_insert(model);
                    }
                    Ok(None) => {}
                    Err(error) => self.deliver_session_notice(
                        &session,
                        Notice::error(format!(
                            "Stored pending model could not be loaded \u{b7} {error}"
                        )),
                    ),
                }
            }
            Completion::DraftSaved { result, session } => {
                if result.is_ok() {
                    super::super::persist::evict_saved_draft(
                        &self.persistence,
                        &mut self.composer,
                        &mut self.catalog,
                        &self.conversation,
                        &session,
                    );
                }
                if let Err(error) = result {
                    self.deliver_session_notice(
                        &session,
                        Notice::error(format!("Draft could not be saved · {error}")),
                    );
                }
            }
            _ => {}
        }
    }
}
