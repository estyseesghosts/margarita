//! The open conversation: which session is shown, the snapshot that
//! describes it, the transcript reading state and the parent stack.
//!
//! Everything here is keyed by the open session. A snapshot, a detail
//! subscription or a transcript without that key is meaningless, so they
//! live together and move together when the reader switches sessions.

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

use super::UsageLimitView;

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
    pub(super) transcript_area: Rect,
    /// The displayed session's job list.
    pub(super) jobs: JobsView,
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
            transcript_area: Rect::default(),
            jobs: JobsView::new(),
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
        // A snapshot apply rebuilds the rows from the server, so confirmed
        // `/goal` echoes are merged back into the open conversation here.
        let echoed = active.and_then(|conversation| {
            self.goal_echoes
                .merge(&conversation.key, &conversation.items)
                .map(|items| runtime::ActiveConversation {
                    items,
                    ..conversation.clone()
                })
        });
        let _ = self
            .transcript
            .apply(echoed.as_ref().or(active), detailed, outputs);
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
