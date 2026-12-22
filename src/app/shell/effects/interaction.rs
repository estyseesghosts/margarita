//! Interaction completions: the arms that settle interaction-owned work.
//!
//! Each arm carries the session, revision or ticket it was dispatched with,
//! so a reply settles exactly what it was about, never the current route.

use super::super::App;
use super::super::Completion;
use super::super::Notice;
use super::super::Route;
use crate::service::ClientService;
use runtime::InteractionReplyOutcome;

impl App {
    pub(super) async fn complete_interaction(
        &mut self,
        _service: &mut ClientService,
        completion: Completion,
    ) {
        match completion {
            Completion::FormGet {
                session,
                key,
                result,
            } => {
                if self.conversation.session.as_ref() != Some(&session) {
                    return;
                }
                if let Route::Question(question) = &mut self.screen.route {
                    if question.form_key().as_ref() == Some(&key) {
                        // Live form events stay authoritative; a failed read
                        // leaves the open question exactly as it was.
                        if let Ok(info) = result {
                            question.reconcile(info);
                        }
                    }
                }
            }
            Completion::PermissionRules { session, result } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    self.permissions.rules = Some(super::super::RulesView { session, result });
                }
            }
            Completion::PermissionPolicy {
                session,
                location,
                result,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    // An authoritative read supersedes a requested policy.
                    self.permissions.pending = None;
                    self.permissions.policy = Some(super::super::PolicyView {
                        session,
                        location,
                        result,
                    });
                }
            }
            Completion::PermissionCycle {
                session,
                location,
                dispatch,
                policy,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    let notice = match (&dispatch, &policy) {
                        (Ok(()), Ok(reported)) => Notice::info(format!(
                            "Permissions · {}",
                            super::super::draw::policy_text(*reported)
                        )),
                        (Ok(()), Err(_)) => Notice::info("Permissions cycled".to_owned()),
                        (Err(reason), _) => Notice::error(reason.clone()),
                    };
                    self.permissions.policy = Some(super::super::PolicyView {
                        session,
                        location,
                        result: policy,
                    });
                    self.notice = notice;
                }
            }
            Completion::PermissionSet {
                session,
                policy,
                result,
            } => {
                if self.conversation.session.as_ref() == Some(&session) {
                    if result.is_ok() {
                        self.permissions.pending = Some((session, policy));
                    }
                    self.notice = match result {
                        Ok(()) => Notice::info(format!(
                            "Permissions · next turn: {}",
                            super::super::draw::policy_text(policy)
                        )),
                        Err(reason) => Notice::error(reason),
                    };
                }
            }
            Completion::Interaction {
                session,
                form,
                result,
            } => {
                self.permissions.interaction_pending.remove(&session);
                let kind = result.kind;
                if self.conversation.session.as_ref() == Some(&session) {
                    match result.result {
                        Ok(InteractionReplyOutcome::Settled) => {
                            let closes = match &form {
                                Some(key) => matches!(
                                    &self.screen.route,
                                    Route::Question(question)
                                        if question.form_key().as_ref() == Some(key)
                                ),
                                // A location form has no FormKey; a permission
                                // reply must never close a question overlay.
                                None => matches!(
                                    kind,
                                    client_core::OperationKind::LocationFormReply
                                        | client_core::OperationKind::LocationFormCancel
                                ) && matches!(self.screen.route, Route::Question(_)),
                            };
                            if closes {
                                self.screen.close_overlay();
                            }
                            self.notice_info("Reply recorded");
                        }
                        Ok(InteractionReplyOutcome::Stale { .. }) => {
                            self.notice_error("The request changed; the reply was not applied");
                        }
                        Ok(
                            InteractionReplyOutcome::Unavailable { reason }
                            | InteractionReplyOutcome::Rejected { reason }
                            | InteractionReplyOutcome::Unknown { reason }
                            | InteractionReplyOutcome::LocalOverload { reason },
                        ) => self.notice_error(reason),
                        Ok(_) => self.notice_error("The reply outcome is unknown"),
                        Err(error) => self.notice_error(error.to_string()),
                    }
                }
            }
            _ => {}
        }
    }
}
