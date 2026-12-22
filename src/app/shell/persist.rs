//! Storage work for drafts and deferred model choices.
//!
//! These take the persistence state and the composer it reads explicitly:
//! a storage write never needs the whole application, only the handle, the
//! draft it saves and the effect set that runs it.

use std::time::Duration;
use std::time::Instant;

use identity::SessionKey;

use super::super::catalog::Catalog;
use super::super::composer::Composer;
use super::super::conversation::Conversation;
use super::super::persistence::Persistence;
use super::exit_flush_grace;
use super::expand_pastes;
use super::Effects;

/// Whether every pending write flushes or only the ones that are due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flush {
    All,
    Due,
}

/// Spawns due (or, with `all`, every) pending draft saves. One pending save
/// per session; the revision is taken here, at flush time, so a late write
/// cannot beat a newer one.
pub(super) fn flush_due(
    persistence: &mut Persistence,
    composer: &mut Composer,
    effects: &mut Effects,
    all: Flush,
) {
    let all = all == Flush::All;
    let Some(storage) = persistence.storage.clone() else {
        persistence.draft_saves.clear();
        return;
    };
    let now = Instant::now();
    let attachments = persistence.attachments.clone();
    let due: Vec<SessionKey> = persistence
        .draft_saves
        .iter()
        .filter(|(_, due)| all || **due <= now)
        .map(|(session, _)| session.clone())
        .collect();
    for session in due {
        persistence.draft_saves.remove(&session);
        let Some(draft) = composer.drafts.get_mut(&session) else {
            continue;
        };
        // The stored draft is the expanded text: a restart never
        // loses a collapsed paste.
        let text = expand_pastes(draft.editor.text(), &draft.pastes);
        let revision = storage.next_draft_revision();
        draft.storage_revision = revision;
        let pending = draft.attachments.clone();
        effects.save_draft(
            storage.clone(),
            attachments.clone(),
            session,
            text,
            revision,
            pending,
        );
    }
}

/// Writes every dirty deferred model choice, one write per session.
pub(super) fn flush_pending_models(
    persistence: &Persistence,
    composer: &mut Composer,
    effects: &mut Effects,
) {
    let Some(storage) = persistence.storage.clone() else {
        return;
    };
    let dirty: Vec<SessionKey> = std::mem::take(&mut composer.pending_model_saves)
        .into_iter()
        .collect();
    // One write per session at a time: a flush while a write is in
    // flight stays dirty, so the newer choice is written only after
    // the older one lands and cannot be overwritten by it.
    let mut ready: Vec<SessionKey> = Vec::new();
    for session in dirty {
        if composer.pending_model_save_inflight.contains(&session) {
            composer.pending_model_saves.insert(session);
        } else {
            ready.push(session);
        }
    }
    for session in ready {
        composer.pending_model_save_inflight.insert(session.clone());
        let model = composer.pending_models.get(&session).cloned();
        effects.save_pending_model(storage.clone(), session, model);
    }
}

/// Schedules the one persisted pending-model load for a session being
/// opened, so a choice deferred before a restart is pending again when the
/// session returns.
pub(super) fn schedule_pending_model_load(
    persistence: &Persistence,
    composer: &mut Composer,
    effects: &mut Effects,
    session: &SessionKey,
) {
    let Some(storage) = persistence.storage.clone() else {
        return;
    };
    if !composer.pending_model_loads.insert(session.clone()) {
        return;
    }
    effects.load_pending_model(storage, session.clone());
}

/// Drops a background session's in-memory draft (and its greeting) once
/// storage owns the disk copy, so visited sessions with large paste bodies
/// do not accumulate for the process lifetime. The current session, a
/// session with a save still due, and a session with a draft held pending
/// are all kept; re-opening re-reads the stored draft.
pub(super) fn evict_saved_draft(
    persistence: &Persistence,
    composer: &mut Composer,
    catalog: &mut Catalog,
    conversation: &Conversation,
    session: &SessionKey,
) {
    if conversation.session.as_ref() == Some(session)
        || persistence.draft_saves.contains_key(session)
    {
        return;
    }
    let evictable = composer
        .drafts
        .get(session)
        .is_some_and(|draft| !draft.pending);
    if evictable {
        composer.drafts.remove(session);
        catalog.greetings.remove(session);
    }
}

/// Flushes everything outstanding before exit, bounded by the exit grace
/// (or `grace_override`, used by a signal exit), then aborts whatever did
/// not finish.
pub(super) async fn flush_on_exit(
    persistence: &mut Persistence,
    composer: &mut Composer,
    effects: &mut Effects,
    grace_override: Option<Duration>,
) {
    let flushed_writes = persistence.draft_saves.len() + composer.pending_model_saves.len();
    flush_due(persistence, composer, effects, Flush::All);
    flush_pending_models(persistence, composer, effects);
    let grace = grace_override.unwrap_or_else(|| exit_flush_grace(flushed_writes));
    let timed_out = tokio::time::timeout(grace, async {
        while effects.join_next().await.is_some() {}
    })
    .await
    .is_err();
    if timed_out && flushed_writes > 0 {
        crate::log::append(&format!(
            "exit flush timed out after {grace:?} with {flushed_writes} draft/model writes outstanding; aborting remaining effects"
        ));
    }
    effects.abort_all();
    while effects.join_next().await.is_some() {}
}
