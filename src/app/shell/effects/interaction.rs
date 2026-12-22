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
                // A harness that names modes reports the new one on its own,
                // after this read; the footer shows it when it arrives.
                let names_modes = self.permission_mode_now().is_some();
                let notice = match (&dispatch, &policy) {
                    (Ok(()), _) if names_modes => Notice::info("Permissions cycled".to_owned()),
                    (Ok(()), Ok(reported)) => Notice::info(format!(
                        "Permissions · {}",
                        super::super::draw::policy_text(*reported)
                    )),
                    (Ok(()), Err(_)) => Notice::info("Permissions cycled".to_owned()),
                    (Err(reason), _) => Notice::error(reason.clone()),
                };
                if self.conversation.session.as_ref() == Some(&session) {
                    self.permissions.policy = Some(super::super::PolicyView {
                        session: session.clone(),
                        location,
                        result: policy,
                    });
                }
                self.deliver_session_notice(&session, notice);
            }
            Completion::PermissionSet {
                session,
                policy,
                result,
            } => {
                let notice = match &result {
                    Ok(()) => Notice::info(format!(
                        "Permissions · next turn: {}",
                        super::super::draw::policy_text(policy)
                    )),
                    Err(reason) => Notice::error(reason.clone()),
                };
                if result.is_ok() && self.conversation.session.as_ref() == Some(&session) {
                    self.permissions.pending = Some((session.clone(), policy));
                }
                self.deliver_session_notice(&session, notice);
            }
            Completion::Interaction {
                session,
                form,
                result,
            } => {
                self.permissions.interaction_pending.remove(&session);
                let kind = result.kind;
                let (succeeded, notice) = match result.result {
                    Ok(InteractionReplyOutcome::Settled) => {
                        let closes = match &form {
                            Some(key) => matches!(
                                &self.screen.route,
                                Route::Question(question)
                                    if question.form_key().as_ref() == Some(key)
                            ),
                            // A location form has no FormKey; a permission
                            // reply must never close a question overlay.
                            None => {
                                matches!(
                                    kind,
                                    client_core::OperationKind::LocationFormReply
                                        | client_core::OperationKind::LocationFormCancel
                                ) && matches!(self.screen.route, Route::Question(_))
                            }
                        };
                        if closes && self.conversation.session.as_ref() == Some(&session) {
                            self.screen.close_overlay();
                        }
                        (true, Notice::info("Reply recorded".to_owned()))
                    }
                    Ok(InteractionReplyOutcome::Stale { .. }) => (
                        false,
                        Notice::error("The request changed; the reply was not applied".to_owned()),
                    ),
                    Ok(
                        InteractionReplyOutcome::Unavailable { reason }
                        | InteractionReplyOutcome::Rejected { reason }
                        | InteractionReplyOutcome::Unknown { reason }
                        | InteractionReplyOutcome::LocalOverload { reason },
                    ) => (false, Notice::error(reason)),
                    Ok(_) => (
                        false,
                        Notice::error("The reply outcome is unknown".to_owned()),
                    ),
                    Err(error) => (false, Notice::error(error.to_string())),
                };
                if succeeded {
                    self.pending_notices.remove(&session);
                    if self.conversation.session.as_ref() == Some(&session) {
                        self.notice = notice;
                    }
                } else {
                    self.deliver_session_notice(&session, notice);
                }
            }
            _ => {}
        }
    }
}
