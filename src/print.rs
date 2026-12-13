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

const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

pub async fn run(
    service: &mut ClientService,
    server: ServerId,
    location: LocationKey,
    launch: crate::startup::Conversation,
    json: bool,
) -> Result<()> {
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
    let session = tokio::time::timeout(SETUP_TIMEOUT, async {
        wait_for(&mut updates, |snapshot| {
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
        wait_for(&mut updates, |snapshot| {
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
    .context("timed out opening the session")??;

    if let (true, Some(model)) = (existing, model) {
        service
            .coordinator_mut()
            .prepare_switch_model(&session, model)?
            .dispatch()
            .await
            .result?
            .map_err(anyhow::Error::msg)
            .context("switch to the requested model")?;
    }

    let outcome = service
        .coordinator_mut()
        .prepare_prompt(
            &session,
            ComposerAction::Send,
            prompt.clone(),
            PromptDraft {
                text: prompt,
                ..PromptDraft::default()
            },
        )?
        .dispatch()
        .await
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
                if snapshot
                    .permissions
                    .iter()
                    .any(|request| !request.stale && request.target.session() == &session)
                    || snapshot
                        .forms
                        .iter()
                        .any(|request| !request.stale && request.target.session() == &session)
                {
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
            check_connection(snapshot.status)?;
            updates
                .changed()
                .await
                .context("the connection supervisor stopped")?;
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
    ready: impl Fn(&ServerSnapshot) -> bool,
) -> Result<()> {
    loop {
        let snapshot = updates.borrow_and_update().clone();
        if ready(&snapshot) {
            return Ok(());
        }
        check_connection(snapshot.status)?;
        updates
            .changed()
            .await
            .context("the connection supervisor stopped")?;
    }
}

fn check_connection(status: ConnectionStatus) -> Result<()> {
    match status {
        ConnectionStatus::Unauthorized => {
            anyhow::bail!("the selected server rejected the credentials")
        }
        ConnectionStatus::Incompatible => anyhow::bail!("the selected server is incompatible"),
        ConnectionStatus::Stopped => anyhow::bail!("the selected server connection stopped"),
        _ => Ok(()),
    }
}
