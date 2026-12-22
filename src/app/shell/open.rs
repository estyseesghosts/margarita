//! Opening a session: leaving the old one, pointing the view at the new
//! one, and reconciling the background reads when they finish.
//!
//! These are functions over the domains they touch rather than methods on the
//! whole application, so the dependency set of an open is visible in one
//! signature.

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use anyhow::Result;
use client_core::draft_recovery;
use client_core::draft_recovery::ComposerCapture;
use client_core::draft_recovery::Recovery;
use client_core::ComposerContent;
use client_core::PreparedMarkView;
use client_core::SessionSelection;
use client_core::ViewCandidate;
use identity::SessionKey;
use runtime::ServerHandle;

use crate::app::activity::Activity;
use crate::app::catalog::Catalog;
use crate::app::changes::Changes;
use crate::app::composer::Composer;
use crate::app::conversation::Conversation;
use crate::app::dispatches::Dispatches;
use crate::app::notice::Notice;
use crate::app::permissions::Permissions;
use crate::app::persistence::Persistence;
use crate::app::screen::Route;
use crate::app::screen::Screen;
#[cfg(test)]
use crate::app::shell::effects::Effects;
#[cfg(test)]
use crate::app::shell::App;
use crate::draft_store;
use crate::service::ClientService;

use super::paste_placeholder;
use super::Completion;
use super::Draft;
use super::PASTE_COLLAPSE_CHARS;

/// One session open in flight, owned by the effect that will complete it.
pub(super) struct OpenTask {
    pub(super) handle: Option<ServerHandle>,
    pub(super) session: SessionKey,
    pub(super) captured: ComposerCapture,
    pub(super) awaiting: Vec<u64>,
    pub(super) storage: Option<storage_redb::StorageHandle>,
    /// The choice this open was begun for; a newer choice wins.
    pub(super) generation: u64,
    pub(super) latest_generation: Arc<AtomicU64>,
}

/// The synchronous outcome of beginning an open: local state already
/// switched, and the background work the caller spawns or queues.
pub(super) struct OpenPlan {
    /// The draft being left was queued for an immediate save.
    pub(super) flush_due: bool,
    /// A deferred model choice to read from storage.
    pub(super) load_model: bool,
    /// The read receipt this open presents.
    pub(super) mark_view: Option<(PreparedMarkView, SessionKey)>,
    /// The detail subscription and storage reads for the session.
    pub(super) task: OpenTask,
}

/// Synchronous part of opening a session: validate the selection, switch
/// local view state, and return the background work to spawn.
///
/// Twelve explicit domains plus the session is the honest dependency set
/// of a session switch; a new field dependency forces a signature change
/// here.
#[expect(
    clippy::too_many_arguments,
    reason = "prepare_open takes one explicit borrow per domain it reads, keeping the dependency set visible in the signature"
)]
pub(super) fn prepare_open(
    conversation: &mut Conversation,
    composer: &mut Composer,
    persistence: &mut Persistence,
    dispatches: &mut Dispatches,
    activity: &mut Activity,
    permissions: &mut Permissions,
    catalog: &mut Catalog,
    screen: &mut Screen,
    notice: &mut Notice,
    changes: &mut Changes,
    service: &mut ClientService,
    session: SessionKey,
    generation: u64,
    latest_generation: Arc<AtomicU64>,
) -> Result<OpenPlan> {
    let server = session.server();
    let snapshot = service
        .snapshot(server)
        .with_context(|| format!("server {server} is not registered"))?;
    let is_known = snapshot
        .sessions
        .iter()
        .any(|summary| summary.key == session)
        || snapshot
            .active
            .as_ref()
            .is_some_and(|active| active.key == session);
    anyhow::ensure!(is_known, "session {session} is not in the server snapshot");
    let selection = SessionSelection::new(server, session.clone())
        .context("session selection has inconsistent server identity")?;
    let handle = service
        .coordinator()
        .servers()
        .handle(server)
        .cloned()
        .with_context(|| format!("server {server} is not registered"))?;
    service
        .coordinator_mut()
        .select(selection)
        .context("select session in client navigation")?;

    let mut flush_due = false;
    if let Some(leaving) = &conversation.session {
        if leaving != &session {
            let leaving = leaving.clone();
            persistence.draft_saves.insert(leaving, Instant::now());
            flush_due = true;
        }
    }
    if conversation.session.as_ref() != Some(&session) {
        activity.started = None;
        activity.done_line = None;
        // A press left pending on the session being left expires
        // with the switch: switching away and back must not let
        // it announce an outcome for whatever turn runs then. A
        // server switch expires every press.
        if let Some(leaving) = &conversation.session {
            if leaving.server() != session.server() {
                permissions.pending_interrupts.clear();
            } else {
                permissions.pending_interrupts.remove(leaving);
            }
        }
    }
    catalog.agent_focus = None;
    // Mention results are resolved against the previous session's
    // server and directory; a switch drops the lookup and its cache.
    if let Some(lookup) = composer.mention_lookup.take() {
        lookup.abort();
    }
    composer.mention_files = (String::new(), String::new(), Vec::new());
    composer.mention_error = None;
    if !composer.drafts.contains_key(&session) {
        composer.drafts.insert(session.clone(), Draft::default());
    }
    let load_model = persistence.storage.is_some();
    conversation.detail = None;
    changes.close();
    conversation.snapshot = service.snapshot(server);
    conversation.session = Some(session.clone());
    screen.search.clear();
    // Opening a session leaves any overlay behind, Jobs panel
    // included: a stale base would keep the mouse gated forever.
    screen.overlay_base = None;
    screen.route = Route::Conversation;
    conversation.transcript.reset();
    conversation.project(screen.detailed);
    notice.clear();
    persistence.opening = Some(session.clone());
    let mark_view = note_view_receipt(conversation, service);

    let (captured, awaiting, storage) = match persistence.storage.clone() {
        Some(storage) => {
            let generation = service.coordinator().drafts().generation(&session);
            let before = composer
                .drafts
                .get(&session)
                .map_or(String::new(), |draft| draft.editor.text().to_owned());
            (
                ComposerCapture::new(session.clone(), generation, &before),
                dispatches.awaiting(&session),
                Some(storage),
            )
        }
        None => (
            ComposerCapture::new(session.clone(), 0, &String::new()),
            Vec::new(),
            None,
        ),
    };
    Ok(OpenPlan {
        flush_due,
        load_model,
        mark_view,
        task: OpenTask {
            handle: Some(handle),
            session,
            captured,
            awaiting,
            storage,
            generation,
            latest_generation,
        },
    })
}

/// Sends at most one read receipt for the idle transition this open
/// presents. A receipt names exactly one transition and is dispatched
/// once; refusals (already viewed, no idle transition, a session that
/// cannot be captured) are ordinary and stay silent.
fn note_view_receipt(
    conversation: &mut Conversation,
    service: &mut ClientService,
) -> Option<(PreparedMarkView, SessionKey)> {
    let session = conversation.session.clone()?;
    let summary = conversation.summary()?;
    let candidate = ViewCandidate {
        session: session.clone(),
        idle_ms: summary.idle_ms,
        viewed: summary.viewed,
    };
    let Ok(idle) = client_core::view_eligibility(&candidate) else {
        return None;
    };
    let already_sent = matches!(
        &conversation.view_receipt,
        Some((sent_session, sent_idle)) if sent_session == &session && *sent_idle == idle
    );
    if already_sent {
        return None;
    }
    let Ok(prepared) = service.coordinator_mut().prepare_mark_view(candidate) else {
        return None;
    };
    conversation.view_receipt = Some((session.clone(), idle));
    Some((prepared, session))
}

/// Applies a finished open: recovery rules unchanged, with the
/// comparison capture rebuilt at completion time.
pub(super) async fn complete_opened(
    conversation: &mut Conversation,
    composer: &mut Composer,
    persistence: &mut Persistence,
    screen: &Screen,
    notice: &mut Notice,
    service: &mut ClientService,
    completion: Completion,
) {
    let Completion::Opened {
        session,
        detail,
        detail_error,
        stored,
        captured,
        awaiting,
    } = completion
    else {
        return;
    };
    // Only the open this completion belongs to clears the flag; a
    // stale open for another session must not hide the current one.
    if persistence.opening.as_ref() == Some(&session) {
        persistence.opening = None;
    }
    if conversation.session.as_ref() != Some(&session) {
        return;
    }
    let has_detail = detail.is_some();
    if let Some(detail) = detail {
        conversation.detail = Some((session.clone(), detail));
    } else if let Some(error) = &detail_error {
        crate::log::append(&format!(
            "detail stream subscription failed for {session:?}: {error}"
        ));
    }
    // The subscription just completed may have loaded the active
    // conversation; re-read the snapshot so recovery and painting see it.
    conversation.snapshot = service.snapshot(session.server());
    conversation.project(screen.detailed);
    let stored = match stored {
        Ok(stored) => stored,
        Err(error) => {
            notice.set_error(format!("Draft could not be read · {error}"));
            return;
        }
    };
    let generation = service.coordinator().drafts().generation(&session);
    let current = composer
        .drafts
        .get(&session)
        .map_or(String::new(), |draft| draft.editor.text().to_owned());
    let now = ComposerCapture::new(session.clone(), generation, &current);
    let items = conversation
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.active.as_ref())
        .filter(|active| active.key == session)
        .map(|active| active.items.to_vec());
    let recovery = draft_recovery::decide_recovery(
        stored,
        &captured,
        &now,
        if current.is_empty() {
            ComposerContent::Empty
        } else {
            ComposerContent::HasText
        },
        &awaiting,
        |sent| {
            items
                .as_deref()
                .is_some_and(|items| draft_recovery::shown_in_transcript(&session, sent, items))
        },
    );
    match recovery {
        Recovery::KeepCurrent | Recovery::Nothing => {}
        Recovery::Restore(draft) => {
            load_recovered(composer, service, &session, &draft.text, draft.revision);
            restore_attachments(persistence, composer, notice, &session);
        }
        Recovery::AlreadyConfirmed(sent) => {
            if let Some(storage) = persistence.storage.clone() {
                let scope = draft_store::scope(&session);
                if let Err(error) = storage
                    .settle_submission(session.server(), scope.key(), sent.revision, sent.operation)
                    .await
                {
                    notice.set_error(format!("Sent prompt could not be cleared · {error}"));
                }
            }
        }
        Recovery::RequiresReview(sent) => {
            load_recovered(composer, service, &session, &sent.text, 0);
            notice.set_info("A message was not confirmed as sent. Check the conversation before sending it again.");
            if let Some(storage) = persistence.storage.clone() {
                let scope = draft_store::scope(&session);
                let record = draft_store::draft_record(
                    &sent.text,
                    storage.next_draft_revision(),
                    Vec::new(),
                );
                if let Err(error) = storage
                    .recover_submission(
                        session.server(),
                        scope.key(),
                        sent.revision,
                        sent.operation,
                        record,
                    )
                    .await
                {
                    notice.set_error(format!("Unsent prompt could not be restored · {error}"));
                }
            }
        }
    }
    if !has_detail {
        if let Some(error) = detail_error {
            notice.set_error(format!("Session details unavailable · {error}"));
        }
    }
}

/// Puts back the persisted attachment payloads for a restored draft.
///
/// The cache hands a set over once. A missing entry is ordinary: nothing was
/// attached, or the bounded cache evicted it. A read failure is reported,
/// never swallowed, and the entry stays for the next open.
fn restore_attachments(
    persistence: &Persistence,
    composer: &mut Composer,
    notice: &mut Notice,
    session: &SessionKey,
) {
    let Some(store) = &persistence.attachments else {
        return;
    };
    match store.restore(&draft_store::scope(session)) {
        Ok(Some(attachments)) => {
            if let Some(draft) = composer.drafts.get_mut(session) {
                draft.attachments = attachments;
            }
        }
        Ok(None) => {}
        Err(error) => {
            notice.set_error(format!("Draft attachments could not be restored · {error}"));
        }
    }
}

/// Loads stored text without counting as an edit, so a recovered draft has
/// the generation it had when it was written.
fn load_recovered(
    composer: &mut Composer,
    service: &mut ClientService,
    session: &SessionKey,
    text: &str,
    storage_revision: u64,
) {
    // The stored baseline keeps the full text so later comparisons and
    // generation checks see what was written; the editor shows a
    // collapsed placeholder for an over-limit draft.
    let shown = if text.chars().count() > PASTE_COLLAPSE_CHARS {
        collapse_recovered(composer, session, text.to_owned())
    } else {
        text.to_owned()
    };
    if let Some(draft) = composer.drafts.get_mut(session) {
        draft.editor.set_text(shown);
        draft.history = None;
        draft.storage_revision = storage_revision;
    }
    service
        .coordinator_mut()
        .drafts_mut()
        .baseline(session, &text);
}

/// Stores a restored over-limit text so it shows as one placeholder.
fn collapse_recovered(composer: &mut Composer, session: &SessionKey, text: String) -> String {
    let chars = text.chars().count();
    let draft = composer.drafts.entry(session.clone()).or_default();
    let number = draft.next_paste.max(1);
    draft.next_paste = number.saturating_add(1);
    draft.pastes.insert(number, text);
    paste_placeholder(number, chars)
}

#[cfg(test)]
impl App {
    /// Test shim for beginning an open, used by the app test modules.
    pub(super) fn begin_open(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        session: SessionKey,
    ) -> Result<()> {
        self.open_with_effects(service, effects, session)
    }

    /// Test shim for completing an open, used by the app test modules.
    pub(super) async fn complete_opened(
        &mut self,
        service: &mut ClientService,
        completion: Completion,
    ) {
        complete_opened(
            &mut self.conversation,
            &mut self.composer,
            &mut self.persistence,
            &self.screen,
            &mut self.notice,
            service,
            completion,
        )
        .await
    }
}
