//! Noninteractive prompt execution through the shared session and turn APIs.

use std::io;

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;

use anyhow::Result;
use client_core::ComposerAction;
use client_core::TurnObserver;
use client_core::TurnState;
use harness_api::PromptDraft;
use identity::LocationKey;
use identity::ServerId;
use runtime::ConnectionStatus;
use runtime::CreateSessionOutcome;
use runtime::ServerSnapshot;
use runtime::SubmissionOutcome;
use tokio::sync::watch;

use crate::service::ClientService;
use crate::service::OfflineGrace;

const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// Whether the print command emits JSON or text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Output {
    Json,
    Text,
}

pub(crate) async fn run(
    service: &mut ClientService,
    server: ServerId,
    location: LocationKey,
    launch: crate::startup::Conversation,
    json: Output,
) -> Result<()> {
    let json = json == Output::Json;
    let session = launch.session;
    let model = launch.model;
    let prompt = launch.prompt.context("--print requires a prompt")?;
    let existing = session.is_some();
    let handle = service
        .coordinator()
        .servers()
        .handle(server)
        .context("the selected server is not registered")?
        .clone();
    let mut updates = handle.subscribe();
    let mut grace = OfflineGrace::default();
    let session = tokio::time::timeout(SETUP_TIMEOUT, async {
        wait_for(&mut updates, &mut grace, |snapshot| {
            snapshot.status == ConnectionStatus::Ready
                && session.as_ref().is_none_or(|key| {
                    snapshot.sessions.iter().any(|summary| &summary.key == key)
                        || snapshot
                            .active
                            .as_ref()
                            .is_some_and(|active| &active.key == key)
                })
        })
        .await?;
        let session = match session {
            Some(session) => session,
            None => {
                let prepared = service.coordinator_mut().prepare_create_session(
                    server,
                    location,
                    model.clone(),
                    None,
                )?;
                match prepared.dispatch().await.result? {
                    CreateSessionOutcome::Created { session } => session,
                    outcome => anyhow::bail!("session creation did not confirm: {outcome:?}"),
                }
            }
        };
        service.select_session(&session).await?;
        wait_for(&mut updates, &mut grace, |snapshot| {
            snapshot.status == ConnectionStatus::Ready
                && snapshot
                    .active
                    .as_ref()
                    .is_some_and(|active| active.key == session && !active.requires_reconciliation)
        })
        .await?;
        Ok::<_, anyhow::Error>(session)
    })
    .await
    .context(opening_timeout_message())??;

    if let (true, Some(model)) = (existing, model) {
        let prepared = service
            .coordinator_mut()
            .prepare_switch_model(&session, model)?;
        tokio::time::timeout(SETUP_TIMEOUT, prepared.dispatch())
            .await
            .context(
                "switching to the requested model timed out; whether it was applied is uncertain; check the session before retrying",
            )?
            .result?
            .map_err(anyhow::Error::msg)
            .context("switch to the requested model")?;
    }

    let prepared = service.coordinator_mut().prepare_prompt(
        &session,
        ComposerAction::Send,
        prompt.clone(),
        PromptDraft {
            text: prompt,
            ..PromptDraft::default()
        },
    )?;
    let outcome = tokio::time::timeout(SETUP_TIMEOUT, prepared.dispatch())
        .await
        .context(
            "sending the prompt timed out; whether it was admitted is uncertain; check the session before sending again",
        )?
        .result?;
    let message = match outcome {
        SubmissionOutcome::Accepted { inbox, .. } => inbox.id,
        SubmissionOutcome::NotAdmitted { reason, .. } => {
            anyhow::bail!("prompt was not sent: {reason}")
        }
        outcome => anyhow::bail!("prompt admission is uncertain in {session}: {outcome:?}"),
    };
    let observer = TurnObserver::new(message);
    let answer = tokio::time::timeout(ANSWER_TIMEOUT, async {
        loop {
            let snapshot = updates.borrow_and_update().clone();
            if snapshot.status == ConnectionStatus::Ready {
                let parents = snapshot_parent_links(&snapshot);
                let known: Vec<identity::SessionKey> = snapshot
                    .sessions
                    .iter()
                    .map(|summary| summary.key.clone())
                    .collect();
                if snapshot.permissions.iter().any(|request| {
                    !request.stale
                        && is_self_or_descendant(
                            request.target.session(),
                            &session,
                            &parents,
                            &known,
                        )
                }) || snapshot.forms.iter().any(|request| {
                    !request.stale
                        && is_self_or_descendant(
                            request.target.session(),
                            &session,
                            &parents,
                            &known,
                        )
                }) {
                    anyhow::bail!("session {session} is waiting for input; reopen it in Margarita");
                }
                if let Some(active) = snapshot
                    .active
                    .as_ref()
                    .filter(|active| active.key == session && !active.requires_reconciliation)
                {
                    match observer.observe(&active.responses) {
                        TurnState::Done(answer) => return Ok(answer),
                        TurnState::Failed(reason) => anyhow::bail!("{reason}"),
                        TurnState::Waiting => {}
                    }
                }
            }
            let bound =
                check_connection(snapshot.status, snapshot.last_error.as_deref(), &mut grace)?;
            match bound {
                Some(remaining) => match tokio::time::timeout(remaining, updates.changed()).await {
                    Ok(changed) => changed.context("the connection supervisor stopped")?,
                    // The grace elapsed; the next pass reports the failure.
                    Err(_) => continue,
                },
                None => updates
                    .changed()
                    .await
                    .context("the connection supervisor stopped")?,
            }
        }
    })
    .await
    .with_context(|| {
        format!("timed out waiting for session {session}; check it before sending again")
    })??;

    let mut stdout = io::stdout().lock();
    if json {
        writeln!(
            stdout,
            "{}",
            serde_json::json!({ "sessionID": session.session().as_str(), "text": answer })
        )?;
    } else {
        stdout.write_all(answer.as_bytes())?;
    }
    stdout.flush().context("flush the printed response")
}

async fn wait_for(
    updates: &mut watch::Receiver<Arc<ServerSnapshot>>,
    grace: &mut OfflineGrace,
    ready: impl Fn(&ServerSnapshot) -> bool,
) -> Result<()> {
    loop {
        let snapshot = updates.borrow_and_update().clone();
        if ready(&snapshot) {
            return Ok(());
        }
        let bound = check_connection(snapshot.status, snapshot.last_error.as_deref(), grace)?;
        match bound {
            Some(remaining) => match tokio::time::timeout(remaining, updates.changed()).await {
                Ok(changed) => changed.context("the connection supervisor stopped")?,
                // The grace elapsed; the next pass reports the failure.
                Err(_) => continue,
            },
            None => updates
                .changed()
                .await
                .context("the connection supervisor stopped")?,
        }
    }
}

/// Whether the session-opening wait timed out with an uncertain outcome.
///
/// Dropping the dispatch future does not cancel work the server may
/// already have accepted, so a retry could open or create a second
/// session. The wording says so instead of naming only the timeout.
fn opening_timeout_message() -> &'static str {
    "timed out opening the session; whether it was opened or created is uncertain; check the server before retrying"
}

/// Whether a request owned by `candidate` blocks the printed session:
/// `candidate` is `ancestor` or one of its descendants in the published
/// parent links, or its ancestry cannot be established because the walk
/// reaches a session on the same server whose summary is not published
/// yet. The fallback fails closed: print mode would otherwise wait out
/// the full answer timeout behind a descendant's permission. A parent
/// cycle stops the walk.
fn is_self_or_descendant(
    candidate: &identity::SessionKey,
    ancestor: &identity::SessionKey,
    parents: &[(identity::SessionKey, identity::SessionKey)],
    known: &[identity::SessionKey],
) -> bool {
    ancestry_blocks(candidate, ancestor, parents, known)
}

fn snapshot_parent_links(
    snapshot: &ServerSnapshot,
) -> Vec<(identity::SessionKey, identity::SessionKey)> {
    snapshot
        .sessions
        .iter()
        .filter_map(|summary| {
            summary.parent.as_ref().map(|parent| {
                (
                    summary.key.clone(),
                    identity::SessionKey::new(summary.key.server(), parent.clone()),
                )
            })
        })
        .collect()
}

fn ancestry_blocks(
    candidate: &identity::SessionKey,
    ancestor: &identity::SessionKey,
    parents: &[(identity::SessionKey, identity::SessionKey)],
    known: &[identity::SessionKey],
) -> bool {
    let mut current = candidate.clone();
    // At most one step per known link, plus the candidate itself, so a
    // cycle cannot loop.
    for _ in 0..=parents.len() {
        if &current == ancestor {
            return true;
        }
        let Some(parent) = parents
            .iter()
            .find(|(child, _)| child == &current)
            .map(|(_, parent)| parent.clone())
        else {
            // No known parent: either `current` is a published root, so
            // `candidate` is not a descendant, or its summary is not
            // published yet and ancestry is unknowable. Only the second
            // blocks, and only on the ancestor's own server.
            return current.server() == ancestor.server() && !known.contains(&current);
        };
        current = parent;
    }
    &current == ancestor
}

/// Fails on terminal connection states, and on Offline once the grace for a
/// recorded failure has elapsed. Returns how long the next update wait may
/// last while that grace is still running.
fn check_connection(
    status: ConnectionStatus,
    last_error: Option<&str>,
    grace: &mut OfflineGrace,
) -> Result<Option<Duration>> {
    match status {
        ConnectionStatus::Unauthorized => {
            anyhow::bail!("the selected server rejected the credentials")
        }
        ConnectionStatus::Incompatible => {
            anyhow::bail!(
                "the selected server is incompatible{}",
                error_suffix(last_error)
            )
        }
        ConnectionStatus::Stopped => {
            anyhow::bail!(
                "the selected server connection stopped{}",
                error_suffix(last_error)
            )
        }
        _ => {}
    }
    let bound = grace.observe(status, last_error);
    if bound == Some(Duration::ZERO) {
        anyhow::bail!(
            "{}",
            crate::service::cannot_connect_message(status, last_error)
        );
    }
    Ok(bound)
}

fn error_suffix(last_error: Option<&str>) -> String {
    match last_error
        .map(str::trim)
        .filter(|detail| !detail.is_empty())
    {
        Some(detail) => format!(": {detail}"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{ancestry_blocks, error_suffix, opening_timeout_message};
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    fn session(server: ServerId, id: &str) -> SessionKey {
        SessionKey::new(server, SessionId::try_new(id).expect("session id"))
    }

    #[test]
    fn opening_timeout_reports_an_uncertain_outcome() {
        let message = opening_timeout_message();
        assert!(message.contains("uncertain"), "{message}");
        assert!(message.contains("before retrying"), "{message}");
    }

    #[test]
    fn a_child_or_grandchild_permission_counts_for_the_printed_session() {
        let server = ServerId::new();
        let root = session(server, "ses_root");
        let child = session(server, "ses_child");
        let grandchild = session(server, "ses_grandchild");
        let foreign = session(server, "ses_foreign");
        let parents = vec![
            (child.clone(), root.clone()),
            (grandchild.clone(), child.clone()),
        ];
        let known = vec![
            root.clone(),
            child.clone(),
            grandchild.clone(),
            foreign.clone(),
        ];
        assert!(ancestry_blocks(&root, &root, &parents, &known));
        assert!(ancestry_blocks(&child, &root, &parents, &known));
        assert!(ancestry_blocks(&grandchild, &root, &parents, &known));
        assert!(!ancestry_blocks(&foreign, &root, &parents, &known));
        assert!(!ancestry_blocks(&root, &child, &parents, &known));
        let cyclic = vec![(root.clone(), child.clone()), (child.clone(), root.clone())];
        assert!(!ancestry_blocks(&root, &foreign, &cyclic, &known));
    }

    #[test]
    fn a_request_from_a_session_with_no_published_summary_blocks_print_mode() {
        let server = ServerId::new();
        let root = session(server, "ses_root");
        let child = session(server, "ses_child");
        let grandchild = session(server, "ses_grandchild");
        let foreign = session(server, "ses_foreign");
        // The child's summary is not published yet, so no parent link
        // names it. The request must block instead of waiting out the
        // answer timeout.
        assert!(ancestry_blocks(
            &child,
            &root,
            &[],
            std::slice::from_ref(&root)
        ));
        // The grandchild is published under the missing child: the walk
        // reaches the unpublished child and still blocks.
        let broken = vec![(grandchild.clone(), child.clone())];
        assert!(ancestry_blocks(
            &grandchild,
            &root,
            &broken,
            &[root.clone(), grandchild.clone()]
        ));
        // A published unrelated root does not block.
        assert!(!ancestry_blocks(
            &foreign,
            &root,
            &[],
            &[root.clone(), foreign.clone()]
        ));
        // An unknown session on another server never blocks.
        let elsewhere = session(ServerId::new(), "ses_child");
        assert!(!ancestry_blocks(
            &elsewhere,
            &root,
            &[],
            std::slice::from_ref(&root)
        ));
    }

    #[test]
    fn incompatible_errors_carry_the_backend_diagnostic() {
        assert_eq!(error_suffix(Some("protocol v1")), ": protocol v1");
        assert_eq!(error_suffix(None), "");
        assert_eq!(error_suffix(Some("  ")), "");
    }
}
