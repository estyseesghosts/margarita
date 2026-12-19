//! Session completions: the arms that settle session-owned work.
//!
//! Each arm carries the session, revision or ticket it was dispatched with,
//! so a reply settles exactly what it was about, never the current route.

use super::super::operations::rewind_conflict_files;
use super::super::App;
use super::super::Completion;
use super::super::RevertStep;
use super::super::Route;
use crate::app::shell::operations::Acceptance;
use crate::service::ClientService;
use anyhow::Result;

impl App {
    pub(super) async fn complete_session(
        &mut self,
        service: &mut ClientService,
        completion: Completion,
    ) {
        match completion {
            Completion::RewindPreview { ticket, result } => {
                if let Route::Rewind(view) = &mut self.screen.route {
                    view.review_mut().finish_preview(&ticket, result);
                }
            }
            Completion::Revert {
                session,
                step,
                result,
            } => {
                let forked = result
                    .result
                    .as_ref()
                    .ok()
                    .and_then(|outcome| outcome.forked.clone());
                let typed_conflicts = result.result.as_ref().ok().and_then(|outcome| {
                    (!outcome.conflicts.is_empty()).then(|| outcome.conflicts.clone())
                });
                let result: Result<runtime::CommandOutcome, runtime::RuntimeError> =
                    result.result.map(|outcome| outcome.command);
                let succeeded = matches!(result, Ok(runtime::CommandOutcome::Succeeded));
                let reason = match &result {
                    Ok(runtime::CommandOutcome::Succeeded) => String::new(),
                    Ok(
                        runtime::CommandOutcome::Rejected { reason }
                        | runtime::CommandOutcome::NotAdmitted { reason }
                        | runtime::CommandOutcome::LocalOverload { reason }
                        | runtime::CommandOutcome::Unknown { reason }
                        | runtime::CommandOutcome::Stale { reason },
                    ) => reason.clone(),
                    Ok(_) => "The revert result is unknown".to_owned(),
                    Err(error) => error.to_string(),
                };
                let commit_failed = matches!(step, super::super::RevertStep::Commit(_));
                // A completion answers the session it was dispatched for.
                // Mutating another session's open picker would stage a
                // foreign boundary there, or clear its in-flight commit.
                let view_matches = matches!(&self.screen.route, Route::Rewind(view) if view.review().session() == &session);
                if view_matches {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        if commit_failed {
                            view.finish_commit();
                        }
                        if matches!(step, RevertStep::Stage(_)) && !succeeded {
                            view.finish_stage();
                        }
                        if matches!(step, RevertStep::Clear) {
                            view.finish_clear();
                        }
                        match step {
                            RevertStep::Stage(boundary) if succeeded => {
                                view.confirm_staged(boundary.clone());
                                view.set_status(
                                    "Files staged reversibly. C commit · X clear.".to_owned(),
                                    Some(boundary),
                                );
                            }
                            RevertStep::Commit(_) if succeeded => {
                                view.set_status("Revert committed.".to_owned(), None);
                            }
                            RevertStep::Clear if succeeded => {
                                view.set_status("Staged revert cancelled.".to_owned(), None);
                            }
                            _ => {
                                if commit_failed {
                                    // Typed conflicts from the runtime outcome win;
                                    // the message parse is only a display fallback
                                    // for outcomes that carry no typed files.
                                    if let Some(files) = typed_conflicts
                                        .clone()
                                        .or_else(|| rewind_conflict_files(&reason))
                                    {
                                        view.record_conflict(files);
                                    } else {
                                        let staged = view.staged().cloned();
                                        view.set_status(reason.clone(), staged);
                                    }
                                } else {
                                    let staged = view.staged().cloned();
                                    view.set_status(reason.clone(), staged);
                                }
                            }
                        }
                    }
                }
                if !reason.is_empty() && self.conversation.session.as_ref() == Some(&session) {
                    self.notice_error(reason);
                }
                // A committed fork-checkpoint rewind left the source live;
                // land in the fork the way a fork mutation does.
                if let Some(fork) = forked {
                    if self.conversation.session.as_ref() == Some(&session) {
                        self.park_forked(fork);
                    }
                }
            }
            Completion::HistoryRevert { session, result } => {
                if matches!(&self.screen.route, Route::Rewind(view) if view.review().session() == &session)
                {
                    if let Route::Rewind(view) = &mut self.screen.route {
                        view.finish_remove();
                    }
                }
                if self.conversation.session.as_ref() == Some(&session) {
                    match result {
                        Ok(runtime::SessionMutationOutcome::Succeeded) => {
                            self.screen.close_overlay();
                            self.notice_info("Turns removed. Files were not changed.");
                        }
                        Ok(
                            runtime::SessionMutationOutcome::Failed { reason }
                            | runtime::SessionMutationOutcome::Unknown { reason }
                            | runtime::SessionMutationOutcome::LocalOverload { reason },
                        ) => self.notice_error(reason),
                        Ok(_) => self.notice_error("The turns were not removed."),
                        Err(error) => self.notice_error(error),
                    }
                }
            }
            Completion::AgentSwitch {
                session,
                revision,
                text,
                succeeded,
            } => {
                drop(
                    self.finish_command_draft(
                        service,
                        &session,
                        revision,
                        if succeeded {
                            Acceptance::Accepted
                        } else {
                            Acceptance::Rejected
                        },
                    )
                    .await,
                );
                if self.conversation.session.as_ref() == Some(&session) {
                    self.notice = text;
                }
            }
            Completion::MarkViewed { session, result } => {
                // A receipt is bookkeeping: Recorded and Stale are both
                // ordinary, and nothing here reaches the screen.
                let described = match &result.result {
                    Ok(
                        runtime::MarkViewedOutcome::Recorded | runtime::MarkViewedOutcome::Stale,
                    ) => None,
                    Ok(outcome) => Some(format!("{outcome:?}")),
                    Err(error) => Some(error.to_string()),
                };
                if let Some(described) = described {
                    crate::log::append(&format!(
                        "read receipt for {session:?} not recorded: {described}"
                    ));
                }
            }
            _ => {}
        }
    }
}
