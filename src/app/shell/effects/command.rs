//! Command completions: the arms that settle command-owned work.
//!
//! Each arm carries the session, revision or ticket it was dispatched with,
//! so a reply settles exactly what it was about, never the current route.

use super::super::App;
use super::super::Completion;
use super::super::Notice;
use super::super::Route;
use crate::app::shell::operations::Acceptance;
use crate::service::ClientService;
use runtime::CommandOutcome;

impl App {
    #[expect(
        clippy::collapsible_match,
        reason = "arms are moved verbatim from the original match; the family match needs its wildcard arm"
    )] // arms moved verbatim; the family match needs its wildcard
    pub(super) async fn complete_command(
        &mut self,
        service: &mut ClientService,
        completion: Completion,
    ) {
        match completion {
            Completion::Plan {
                session,
                state,
                notice,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    if let Route::Plan(view) = &mut self.screen.route {
                        view.set_state(state);
                    } else if !notice.is_empty() {
                        self.notice = notice;
                    }
                }
            }
            Completion::UsageLimits { session, result } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.conversation.usage_limits =
                        Some(super::super::UsageLimitView { session, result });
                }
            }
            Completion::Compaction {
                result,
                revision,
                session,
            } => {
                self.finish_compaction(service, result, revision, &session)
                    .await;
            }
            Completion::Command { result, revision } => {
                let accepted = matches!(result.result, Ok(CommandOutcome::Succeeded));
                let mut notice = match result.result {
                    // Success shows in the transcript; only refusals need words.
                    Ok(CommandOutcome::Succeeded) => Notice::info(String::new()),
                    Ok(
                        CommandOutcome::Rejected { reason }
                        | CommandOutcome::NotAdmitted { reason }
                        | CommandOutcome::LocalOverload { reason }
                        | CommandOutcome::Unknown { reason }
                        | CommandOutcome::Stale { reason },
                    ) => Notice::error(reason),
                    Ok(_) => Notice::error("The command's result is unknown".to_owned()),
                    Err(error) => Notice::error(error.to_string()),
                };
                if let Some(session) = &result.session {
                    if let Err(error) = self
                        .finish_command_draft(
                            service,
                            session,
                            revision,
                            if accepted {
                                Acceptance::Accepted
                            } else {
                                Acceptance::Rejected
                            },
                        )
                        .await
                    {
                        notice = Notice::error(format!(
                            "Command · could not reconcile saved draft · {error}"
                        ));
                    }
                }
                if let Some(session) = &result.session {
                    self.deliver_session_notice(session, notice);
                } else if self.conversation.session.is_none() {
                    self.notice = notice;
                }
            }
            Completion::Diff { ticket, outcome } => {
                let _ = self.changes.panel.apply_result(&ticket, &outcome);
            }
            Completion::GoalChange {
                session,
                text,
                restore,
                echo,
            } => {
                if let Some(echo) = echo {
                    // The echo follows the newest row the session shows now.
                    let after = self
                        .conversation
                        .snapshot
                        .as_deref()
                        .and_then(|snapshot| snapshot.active.as_deref())
                        .filter(|active| active.key == session)
                        .and_then(|active| active.items.last())
                        .map(|item| item.id.as_str().to_owned());
                    self.conversation.goal_echoes.record(&session, &echo, after);
                }
                if let Some(restore) = restore {
                    self.composer.edit_session(
                        service,
                        &mut self.persistence,
                        &session,
                        |editor| {
                            // Text typed while the change ran is kept; the command
                            // follows it, as a recalled queue prompt does.
                            let joined = if editor.text().is_empty() {
                                restore
                            } else {
                                format!("{}\n{restore}", editor.text())
                            };
                            editor.set_text(joined);
                            true
                        },
                    );
                }
                self.deliver_session_notice(&session, text);
            }
            Completion::Notice { session, text } => match session {
                Some(session) => self.deliver_session_notice(&session, text),
                None => {
                    if self.conversation.session.is_none() {
                        self.notice = text;
                    }
                }
            },
            Completion::ShellInventory { session, result } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.conversation.jobs.apply_inventory(&session, result);
                }
            }
            Completion::ShellRecord {
                session,
                shell_id,
                result,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.conversation
                        .jobs
                        .apply_shell_record(&session, &shell_id, result);
                }
            }
            Completion::VcsRead {
                session,
                request,
                result,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.changes.panel.apply_vcs(&request, result);
                }
            }
            Completion::SessionStats { session, result } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.conversation.stats = Some(super::super::StatsView { session, result });
                }
            }
            Completion::SideQuestion { session, result } => {
                let notice = match result.result {
                    Ok(runtime::SideQuestionOutcome::Answered { text, .. }) => {
                        Notice::info(format!("Side question · {text}"))
                    }
                    Ok(
                        runtime::SideQuestionOutcome::Refused { reason }
                        | runtime::SideQuestionOutcome::Stale { reason },
                    ) => Notice::error(reason),
                    Ok(runtime::SideQuestionOutcome::Unknown { reason }) => {
                        Notice::error(format!("{reason} The answer was not received."))
                    }
                    Ok(_) => Notice::error("The side question did not answer".to_owned()),
                    Err(error) => Notice::error(error.to_string()),
                };
                self.deliver_session_notice(&session, notice);
            }
            Completion::SessionAction {
                session,
                label,
                result,
            } => {
                let notice = match result.result {
                    Ok(Ok(())) => Notice::info(format!("{label} · accepted")),
                    Ok(Err(reason)) => Notice::error(format!("{label} failed · {reason}")),
                    Err(error) => Notice::error(format!("{label} failed · {error}")),
                };
                self.deliver_session_notice(&session, notice);
            }
            _ => {}
        }
    }
}
