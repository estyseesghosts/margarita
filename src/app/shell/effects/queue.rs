//! Queue completions: the arms that settle queue-owned work.
//!
//! Each arm carries the session, revision or ticket it was dispatched with,
//! so a reply settles exactly what it was about, never the current route.

use super::super::App;
use super::super::Completion;
use super::super::Notice;
use crate::service::ClientService;

impl App {
    #[expect(
        clippy::collapsible_match,
        reason = "arms are moved verbatim from the original match; the family match needs its wildcard arm"
    )] // arms moved verbatim; the family match needs its wildcard
    pub(super) async fn complete_queue(
        &mut self,
        service: &mut ClientService,
        completion: Completion,
    ) {
        match completion {
            Completion::Mutation {
                result,
                intent,
                action,
            } => match result.result {
                Ok(runtime::SessionMutationOutcome::Forked { session }) => {
                    let current = intent.as_ref().is_none_or(|intent| {
                        service
                            .coordinator()
                            .navigation_eligible(intent, session.server())
                    });
                    if current {
                        self.park_forked(session);
                    }
                }
                Ok(runtime::SessionMutationOutcome::Imported { session }) => {
                    // An import returns a new server-owned session; land
                    // in it the way a fork does.
                    let current = intent.as_ref().is_none_or(|intent| {
                        service
                            .coordinator()
                            .navigation_eligible(intent, session.server())
                    });
                    if current {
                        self.park_forked(session);
                    }
                }
                Ok(runtime::SessionMutationOutcome::Succeeded) => {
                    if let Some(session) = &result.session {
                        self.pending_notices.remove(session);
                    }
                    match action {
                        client_core::SessionMutation::Archive { archived: true } => {
                            self.notice_info("Session archived".to_owned());
                        }
                        client_core::SessionMutation::Archive { archived: false } => {
                            self.notice_info("Session unarchived".to_owned());
                        }
                        client_core::SessionMutation::Delete => {
                            // Nothing is left to read under a deleted session.
                            if self.conversation.session == result.session {
                                self.conversation.session = None;
                                self.screen.route = super::super::Route::Overview;
                            }
                            self.notice_info("Session deleted".to_owned());
                        }
                        _ => {}
                    }
                }
                Ok(
                    runtime::SessionMutationOutcome::Failed { reason }
                    | runtime::SessionMutationOutcome::Unknown { reason },
                ) => {
                    if let Some(session) = &result.session {
                        self.deliver_session_notice(session, Notice::error(reason));
                    } else if self.conversation.session.is_none() {
                        self.notice_error(reason);
                    }
                }
                Ok(runtime::SessionMutationOutcome::LocalOverload { reason }) => {
                    if let Some(session) = &result.session {
                        self.deliver_session_notice(session, Notice::error(reason));
                    } else if self.conversation.session.is_none() {
                        self.notice_error(reason);
                    }
                }
                Err(error) => {
                    if let Some(session) = &result.session {
                        self.deliver_session_notice(session, Notice::error(error.to_string()));
                    } else if self.conversation.session.is_none() {
                        self.notice_error(error.to_string());
                    }
                }
            },
            Completion::Imported { session, result } => match result {
                Ok(runtime::SessionMutationOutcome::Imported { session: imported }) => {
                    self.pending_notices.remove(&session);
                    self.park_forked(imported);
                    self.notice_info("Session imported");
                }
                Ok(runtime::SessionMutationOutcome::Succeeded) => {
                    self.pending_notices.remove(&session);
                    self.notice_info("Session imported");
                }
                Ok(
                    runtime::SessionMutationOutcome::Failed { reason }
                    | runtime::SessionMutationOutcome::Unknown { reason }
                    | runtime::SessionMutationOutcome::LocalOverload { reason },
                ) => {
                    self.deliver_session_notice(&session, Notice::error(reason));
                }
                Ok(_) => {
                    self.deliver_session_notice(
                        &session,
                        Notice::error("The session was not imported.".to_owned()),
                    );
                }
                Err(error) => {
                    self.deliver_session_notice(&session, Notice::error(error.to_string()));
                }
            },
            Completion::Queue {
                session,
                text,
                recalled,
            } => {
                self.queue.set_pending(false);
                // The captured session owns the recalled text even when the
                // reader has since switched routes or conversations.
                if let Some(recalled) = recalled {
                    self.composer.edit_session(
                        service,
                        &mut self.persistence,
                        &session,
                        |editor| {
                            // A draft typed while the cancel ran is kept; the
                            // recalled prompt follows it rather than replacing
                            // it.
                            let joined = if editor.text().is_empty() {
                                recalled
                            } else {
                                format!("{}\n{recalled}", editor.text())
                            };
                            editor.set_text(joined);
                            true
                        },
                    );
                }
                self.deliver_session_notice(&session, text);
            }
            Completion::Interrupt {
                session,
                press,
                result,
            } => {
                if let Err(error) = result {
                    // Settle only this press. A snapshot may already
                    // have confirmed it (the entry is gone, and its
                    // notice must not be overwritten by this late
                    // failure), or a newer press may have replaced it
                    // (its entry and pending outcome stay untouched).
                    let own_press = self
                        .permissions
                        .pending_interrupts
                        .get(&session)
                        .is_some_and(|pending| pending.press == press);
                    if own_press {
                        self.permissions.pending_interrupts.remove(&session);
                        self.deliver_session_notice(&session, Notice::error(error));
                    }
                } else {
                    self.pending_notices.remove(&session);
                }
                // Ok: the daemon accepted the interrupt. Say
                // nothing yet; refresh confirms or refuses the
                // outcome from the next snapshot.
            }
            _ => {}
        }
    }
}
