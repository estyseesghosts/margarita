//! The open conversation: which session is shown, the snapshot that
//! describes it, the transcript reading state and the parent stack.
//!
//! Everything here is keyed by the open session. A snapshot, a detail
//! subscription or a transcript without that key is meaningless, so they
//! live together and move together when the reader switches sessions.

use presentation::CallDetail;
use std::sync::Arc;

use identity::SessionKey;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use runtime::ServerSnapshot;
use runtime::SessionActivity;
use runtime::SessionViewSnapshot;

use margarita_transcript::TranscriptView;

use crate::jobs::JobsView;
use crate::selection::Selection;

use super::StatsView;
use super::UsageLimitView;

/// Whether a row is a server error notice (the typed severity, not its text).
fn is_error_notice(row: &projection::TranscriptItem) -> bool {
    row.kind == projection::ItemKind::System
        && row.level == Some(harness_api::NoticeSeverity::Error)
}

/// The rows without server error notices, or `None` when there are none.
/// Their text reaches the throbber or the notice row instead of the transcript.
fn strip_error_notices(items: &projection::TranscriptRows) -> Option<projection::TranscriptRows> {
    if !items.iter().any(|row| is_error_notice(row)) {
        return None;
    }
    let kept: Vec<_> = items
        .iter()
        .filter(|row| !is_error_notice(row))
        .cloned()
        .collect();
    Some(projection::TranscriptRows::from_items(&kept))
}

/// The newest server error notice of the current turn: the rows after the
/// latest user message. `None` when the turn has no error.
fn turn_error_in(items: &projection::TranscriptRows) -> Option<String> {
    for index in (0..items.len()).rev() {
        let Some(row) = items.get(index) else {
            continue;
        };
        if row.kind == projection::ItemKind::UserText {
            return None;
        }
        if is_error_notice(row) {
            return Some(row.body.clone());
        }
    }
    None
}

/// A conversation the reader came from, kept while a child is displayed.
pub(super) struct ParentConversation {
    pub(super) session: SessionKey,
    pub(super) transcript: TranscriptView,
    /// The parent session's jobs retained when the child was opened and
    /// reconciled against each new snapshot while the child is
    /// displayed. The agent list is rooted at the parent, so it reads
    /// these while a child is displayed instead of the child's own
    /// (usually empty) jobs.
    pub(super) jobs: JobsView,
}

/// The open session and everything read from it.
pub(crate) struct Conversation {
    pub(super) session: Option<SessionKey>,
    pub(super) initial: Option<SessionKey>,
    pub(super) snapshot: Option<Arc<ServerSnapshot>>,
    /// The open session's independently subscribed detail stream, used for
    /// authoritative usage even while a popup or another route is shown.
    pub(super) detail: Option<(
        SessionKey,
        tokio::sync::watch::Receiver<Arc<SessionViewSnapshot>>,
    )>,
    pub(super) transcript: TranscriptView,
    pub(super) parent: Option<ParentConversation>,
    pub(super) restoring_parent: Option<ParentConversation>,
    /// Confirmed `/goal` echoes, merged back into the rows after every apply.
    pub(super) goal_echoes: crate::goal_echo::GoalEchoes,
    pub(super) loading_older: bool,
    /// The current drag selection and the last painted frame it reads from.
    pub(super) selection: Option<Selection>,
    pub(super) last_frame: Option<Buffer>,
    /// The open session's last authoritative account usage-window read.
    pub(super) usage_limits: Option<UsageLimitView>,
    /// The last aggregate activity read for the /usage overlay.
    pub(super) stats: Option<StatsView>,
    pub(super) transcript_area: Rect,
    /// The displayed session's job list.
    pub(super) jobs: JobsView,
    /// The last read receipt sent, as `(session, idle transition)`. A
    /// receipt is never retried for the same transition.
    pub(super) view_receipt: Option<(SessionKey, f64)>,
    /// How many times the snapshot was applied to the transcript view; the
    /// performance tests assert a path did not over-project.
    #[cfg(test)]
    pub(super) projections: u64,
}

impl Conversation {
    pub(super) fn new() -> Self {
        Self {
            session: None,
            initial: None,
            snapshot: None,
            detail: None,
            transcript: TranscriptView::new(),
            goal_echoes: crate::goal_echo::GoalEchoes::default(),
            parent: None,
            restoring_parent: None,
            loading_older: false,
            selection: None,
            last_frame: None,
            usage_limits: None,
            stats: None,
            transcript_area: Rect::default(),
            jobs: JobsView::new(),
            view_receipt: None,
            #[cfg(test)]
            projections: 0,
        }
    }

    /// Why a harness feature is unavailable, when the snapshot says so.
    pub(super) fn feature_reason(&self, feature: harness_api::Feature) -> Option<&'static str> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.capabilities.state(feature).reason())
    }

    /// The prompt policy reported by the harness the visible snapshot
    /// belongs to. The fail-closed default when no snapshot is visible.
    pub(super) fn prompt_policy(&self) -> harness_api::PromptPolicy {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.prompt_policy())
            .unwrap_or_default()
    }

    /// How the visible harness rewinds, as it reported.
    pub(super) fn rewind_model(&self) -> harness_api::RewindModel {
        self.prompt_policy().rewind_model
    }

    /// Whether the visible harness supports searching files for mentions.
    pub(super) fn file_search_supported(&self) -> bool {
        self.feature_reason(harness_api::Feature::FileSearch)
            .is_none()
    }

    /// Whether the visible harness supports listing a directory for mentions.
    pub(super) fn file_list_supported(&self) -> bool {
        self.feature_reason(harness_api::Feature::FileList)
            .is_none()
    }

    /// The open session's history error, when its server reported one.
    pub(super) fn session_history_error(&self) -> Option<String> {
        let session = self.session.as_ref()?;
        self.snapshot
            .as_ref()?
            .resources
            .iter()
            .find(|resource| &resource.key == session)
            .and_then(|resource| resource.history_error.clone())
    }

    /// Root session for the agent list: the opened session, or the parent
    /// when viewing a child.
    pub(super) fn root_session_key(&self) -> Option<SessionKey> {
        if let Some(parent) = &self.parent {
            Some(parent.session.clone())
        } else {
            self.session.clone()
        }
    }

    /// Jobs rooted at the parent while a child is displayed: the retained
    /// parent jobs, not the child's own snapshot jobs.
    pub(super) fn root_jobs(&self) -> &JobsView {
        if let Some(parent) = &self.parent {
            &parent.jobs
        } else {
            &self.jobs
        }
    }

    /// Mutable counterpart of [`Self::root_jobs`], for selection.
    pub(super) fn root_jobs_mut(&mut self) -> &mut JobsView {
        if let Some(parent) = &mut self.parent {
            &mut parent.jobs
        } else {
            &mut self.jobs
        }
    }

    /// Applies the loaded snapshot to the transcript view.
    pub(super) fn project(&mut self, detailed: bool) {
        #[cfg(test)]
        {
            self.projections = self.projections.saturating_add(1);
        }
        let active = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_deref())
            .filter(|active| Some(&active.key) == self.session.as_ref());
        if let Some(active) = active {
            if self
                .restoring_parent
                .as_ref()
                .is_some_and(|parent| parent.session == active.key)
            {
                if let Some(parent) = self.restoring_parent.take() {
                    self.transcript = parent.transcript;
                }
            }
        }
        let outputs = self
            .snapshot
            .as_ref()
            .map_or(&[][..], |snapshot| &snapshot.shell_outputs);
        // A server error notice stays out of the rows: the throbber (while the
        // turn runs) or the notice row (after it) carries its text. A snapshot
        // apply rebuilds the rows, so confirmed `/goal` echoes are merged back
        // into the open conversation here.
        let history_complete = active.is_some_and(|active| !active.older_available)
            && !self.loading_older
            && self.session_history_error().is_none();
        let echoed = active.and_then(|conversation| {
            let stripped = strip_error_notices(&conversation.items);
            let base = stripped.as_ref().unwrap_or(&conversation.items);
            let items = self
                .goal_echoes
                .merge(&conversation.key, base, history_complete)
                .or(stripped)?;
            Some(runtime::ActiveConversation {
                items,
                ..conversation.clone()
            })
        });
        drop(self.transcript.apply(
            echoed.as_ref().or(active),
            if detailed {
                CallDetail::Itemized
            } else {
                CallDetail::Grouped
            },
            outputs,
        ))
    }

    /// The newest server error of the open turn, for the throbber or the
    /// notice row. `None` when the open session has no error this turn.
    pub(super) fn turn_error(&self) -> Option<String> {
        let session = self.session.as_ref()?;
        let active = self.snapshot.as_deref()?.active.as_deref()?;
        if &active.key != session {
            return None;
        }
        turn_error_in(&active.items)
    }

    /// The open session's summary from the latest snapshot, if both exist.
    pub(super) fn summary(&self) -> Option<&runtime::SessionSummary> {
        let session = self.session.as_ref()?;
        self.snapshot
            .as_ref()?
            .sessions
            .iter()
            .find(|summary| &summary.key == session)
    }

    /// The open session's activity, when the server is connected.
    pub(super) fn activity(&self) -> Option<&SessionActivity> {
        let snapshot = self.snapshot.as_ref()?;
        if snapshot.status != runtime::ConnectionStatus::Ready {
            return None;
        }
        self.summary().map(|summary| &summary.activity)
    }
}

#[cfg(test)]
mod turn_error_tests {
    use std::sync::Arc;

    use identity::SessionId;
    use identity::SessionKey;
    use projection::ItemKind;
    use projection::TranscriptItem;
    use projection::TranscriptRows;

    use super::strip_error_notices;
    use super::turn_error_in;

    fn session() -> SessionKey {
        SessionKey::new(
            identity::ServerId::new(),
            SessionId::try_new("ses_strip").expect("session"),
        )
    }

    fn row(session: &SessionKey, key: &str, kind: ItemKind, error: bool) -> Arc<TranscriptItem> {
        let mut item = TranscriptItem::local_user_text(session, key, key).expect("row");
        item.kind = kind;
        if error {
            item.level = Some(harness_api::NoticeSeverity::Error);
        }
        Arc::new(item)
    }

    #[test]
    fn error_notices_leave_the_rows_and_the_turn_error_is_the_newest_after_the_prompt() {
        let session = session();
        let items = TranscriptRows::from_items(&[
            row(&session, "prompt", ItemKind::UserText, false),
            row(&session, "first", ItemKind::System, true),
            row(&session, "answer", ItemKind::AssistantText, false),
            row(&session, "second", ItemKind::System, true),
        ]);
        assert_eq!(turn_error_in(&items).as_deref(), Some("second"));
        let stripped = strip_error_notices(&items).expect("error rows are removed");
        let bodies: Vec<_> = stripped.iter().map(|row| row.body.clone()).collect();
        assert_eq!(bodies, ["prompt", "answer"]);
    }

    #[test]
    fn an_error_before_the_latest_prompt_is_not_this_turn() {
        let session = session();
        let items = TranscriptRows::from_items(&[
            row(&session, "old", ItemKind::System, true),
            row(&session, "prompt", ItemKind::UserText, false),
        ]);
        assert_eq!(turn_error_in(&items), None);
        assert!(
            strip_error_notices(&items).is_some(),
            "still kept out of the rows"
        );
    }

    #[test]
    fn rows_without_an_error_are_untouched() {
        let session = session();
        let items = TranscriptRows::from_items(&[row(&session, "plain", ItemKind::System, false)]);
        assert!(strip_error_notices(&items).is_none());
    }
}
