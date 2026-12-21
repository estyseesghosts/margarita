//! Compaction admission and notices for the qualified conversation.

use crate::app::shell::effects::Effects;
use crate::app::shell::operations::Compaction;
use anyhow::{ensure, Result};
use client_core::OperationOutcome;
use identity::SessionKey;
use runtime::{CommandOutcome, CompactionPhase, ConnectionStatus, ServerSnapshot};

use super::{App, Route};
use crate::service::ClientService;

impl App {
    pub(super) fn request_compaction(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        revision: u64,
    ) -> Result<()> {
        let snapshot = service.snapshot(session.server());
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::Compaction)
        {
            anyhow::bail!("compaction is unavailable on this harness: {reason}");
        }
        ensure!(
            !self.dispatches.compaction_in_flight(session)
                && !matches!(
                    phase(snapshot.as_deref(), session),
                    Some(CompactionPhase::Requested | CompactionPhase::Running)
                ),
            "A compaction is already pending or running."
        );
        let prepared = service.coordinator_mut().prepare_compaction(session)?;
        self.dispatches.begin_compaction(session.clone());
        let tracked_session = session.clone();
        let task = effects.compaction(prepared, revision, tracked_session);
        // `track_settling` clears the notice, so the progress text follows it.
        self.track_settling(task.id(), session, Compaction::Active);
        self.notice_info("Requesting compaction…");
        Ok(())
    }

    /// `/compact <arguments>`: the daemon's compact command with its
    /// focus and `--from`/`--to` bounds, dispatched as a named server
    /// command because the typed compaction path carries no arguments.
    /// Admission mirrors [`Self::request_compaction`]; the snapshot's
    /// compaction phase reports the outcome from here.
    pub(super) fn request_compaction_with_args(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: &SessionKey,
        revision: u64,
        arguments: String,
    ) -> Result<()> {
        let snapshot = service.snapshot(session.server());
        if let Some(reason) = self
            .conversation
            .feature_reason(harness_api::Feature::Compaction)
        {
            anyhow::bail!("compaction is unavailable on this harness: {reason}");
        }
        ensure!(
            !self.dispatches.compaction_in_flight(session)
                && !matches!(
                    phase(snapshot.as_deref(), session),
                    Some(CompactionPhase::Requested | CompactionPhase::Running)
                ),
            "A compaction is already pending or running."
        );
        let draft = harness_api::PromptDraft {
            text: arguments,
            delivery: Some(self.action(false).delivery()),
            ..harness_api::PromptDraft::default()
        };
        let prepared = service.coordinator_mut().prepare_named_command(
            session,
            "compact".to_owned(),
            draft,
        )?;
        self.dispatches.begin_compaction(session.clone());
        let tracked_session = session.clone();
        let task = effects.compaction_command(prepared, revision, tracked_session);
        self.track_settling(task.id(), session, Compaction::Active);
        self.notice_info("Requesting compaction…");
        Ok(())
    }
    pub(super) async fn finish_compaction(
        &mut self,
        service: &mut ClientService,
        outcome: OperationOutcome<CommandOutcome>,
        revision: u64,
        tracked_session: &SessionKey,
    ) {
        // The outcome should carry its session, but the tracked session
        // is authoritative for releasing the guard: a sessionless or
        // mislabelled result must not wedge later compactions behind it.
        let session = outcome
            .session
            .clone()
            .unwrap_or_else(|| tracked_session.clone());
        let mut outcome = outcome;
        outcome.session = Some(session.clone());
        self.dispatches.end_compaction(tracked_session);
        let accepted = matches!(outcome.result, Ok(CommandOutcome::Succeeded));
        let clear = self.composer.drafts.get_mut(&session).is_some_and(|draft| {
            draft.pending = false;
            accepted && draft.revision == revision
        });
        if self.conversation.session.as_ref() == Some(&session)
            && matches!(self.screen.route, Route::Conversation)
        {
            match outcome.result {
                Ok(CommandOutcome::Succeeded) => {
                    let snapshot = service.snapshot(session.server());
                    let current = phase(snapshot.as_deref(), &session);
                    let text = current
                        .and_then(notice)
                        .unwrap_or_else(|| "Compaction request accepted · pending".to_owned());
                    if matches!(
                        current,
                        Some(CompactionPhase::Failed { .. } | CompactionPhase::Unknown)
                    ) {
                        self.notice_error(text);
                    } else {
                        self.notice_info(text);
                    }
                }
                Ok(CommandOutcome::Unknown { reason }) => {
                    self.notice_error(format!("Compaction result unknown · {reason}"));
                }
                Ok(
                    CommandOutcome::Rejected { reason }
                    | CommandOutcome::NotAdmitted { reason }
                    | CommandOutcome::LocalOverload { reason }
                    | CommandOutcome::Stale { reason },
                ) => self.notice_error(format!("Compaction not accepted · {reason}")),
                Ok(_) => self.notice_error("Compaction result unknown"),
                Err(error) => {
                    self.notice_error(format!("Compaction request could not settle · {error}"))
                }
            };
        }
        if clear {
            self.composer
                .edit_session(service, &mut self.persistence, &session, |editor| {
                    editor.set_text(String::new());
                    true
                });
        }
    }
}

pub(super) fn phase<'a>(
    snapshot: Option<&'a ServerSnapshot>,
    session: &SessionKey,
) -> Option<&'a CompactionPhase> {
    let snapshot = snapshot?;
    let active = snapshot.active.as_ref()?;
    if &active.key == session && snapshot.status == ConnectionStatus::Ready {
        snapshot.compaction.as_ref()
    } else {
        None
    }
}

pub(super) fn notice(phase: &CompactionPhase) -> Option<String> {
    Some(match phase {
        CompactionPhase::Requested => "Compaction pending".to_owned(),
        CompactionPhase::Running => "Compacting the context…".to_owned(),
        CompactionPhase::Completed => "Context compacted".to_owned(),
        CompactionPhase::Failed { reason } => format!("Compaction failed · {reason}"),
        CompactionPhase::Unknown => {
            "Compaction result unknown · check the conversation before requesting again".to_owned()
        }
        _ => return None,
    })
}
