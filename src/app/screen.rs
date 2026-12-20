//! The foreground screen: which route is shown, what popup was opened over
//! it, and the per-frame chrome the route painted.
//!
//! `overlay_base` is the invariant this module exists for: a bounded popup
//! records exactly the route it covered, so closing it restores that route
//! rather than guessing from the popup's own kind.

use ratatui::layout::Rect;

use crate::catalog::CatalogPicker;
use crate::editor::Editor;
use crate::footer::FooterAction;
use crate::history::HistoryView;
use crate::plan::PlanView;
use crate::question::QuestionView;
use crate::queues::QueueProjection;
use crate::review::ReviewPicker;
use crate::rewind::RewindView;

use super::PermissionScreen;

pub(crate) enum Route {
    Overview,
    Conversation,
    Help,
    Queue,
    Status,
    Mcp,
    Skills,
    Usage,
    Search(Editor),
    Export(PathEditor),
    Jobs,
    Requests,
    Question(Box<QuestionView>),
    Catalog(Box<CatalogPicker>),
    History(Box<HistoryView>),
    Plan(Box<PlanView>),
    Rewind(Box<RewindView>),
    Review(Box<ReviewPicker>),
    Permission(Box<PermissionScreen>),
}

/// What the shared local-path editor does with the text on Enter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EditorPurpose {
    /// Write the transcript to a local file.
    Export,
    /// Import a session document from a local file.
    Import,
}

/// The local-path editor and its purpose. One route serves both, so the
/// title and the Enter action read the purpose rather than the route.
pub(crate) struct PathEditor {
    pub(crate) editor: Editor,
    pub(crate) purpose: EditorPurpose,
}

/// The route a temporary bounded popup was opened over. Closing the popup
/// restores exactly this route, including a blank new session's focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OverlayBase {
    Conversation,
    Overview,
    Blank,
}

impl OverlayBase {
    /// The background route this base paints.
    const fn route(self) -> Route {
        match self {
            Self::Conversation => Route::Conversation,
            Self::Overview | Self::Blank => Route::Overview,
        }
    }
}

/// The route and the chrome it painted this frame.
pub(crate) struct Screen {
    pub(super) route: Route,
    /// Set while a bounded popup owns the foreground; it names the route the
    /// popup was opened over so Esc restores it exactly.
    pub(super) overlay_base: Option<OverlayBase>,
    /// Launched without a session: show a blank new session in the launch
    /// directory (welcome header and prompt) instead of the session list.
    /// The session is only created on the server when the first prompt is sent.
    pub(super) fresh: bool,
    /// Scroll offset of the help list.
    pub(super) help_scroll: usize,
    /// Scroll offset of the status overlay body.
    pub(super) status_scroll: usize,
    pub(super) search: String,
    pub(super) detailed: bool,
    /// The bottom overlay rect painted this frame (C1-05), or zero-sized
    /// when no overlay is open. Mouse routing tests against it.
    pub(super) overlay_area: Rect,
    /// Painted footer segments and the actions bound to them, rebuilt each
    /// frame after width degradation so a click only hits what is visible.
    pub(super) footer_hits: Vec<(Rect, FooterAction)>,
    /// Per-frame queued projection computed by the conversation paint,
    /// reused by the footer segment in the same frame.
    pub(super) frame_queued: Option<QueueProjection>,
    /// Per-frame goal badge computed by the conversation paint, reused
    /// by the notice row in the same frame.
    pub(super) frame_goal_badge: Option<Option<(String, bool)>>,
    /// What the last conversation frame showed; the layout's thresholds
    /// with hysteresis read it.
    pub(super) layout_state: super::shell::layout::LayoutState,
}

impl Screen {
    /// Whether the blank new-session flow owns the screen: the fresh
    /// conversation, the overview, or a picker opened for it.
    pub(super) fn choosing_new(&self) -> bool {
        self.fresh
            || matches!(self.route, Route::Overview)
            || matches!(
                &self.route,
                Route::Catalog(picker) if matches!(picker.scope(), crate::catalog::PickerScope::New(_))
            )
    }

    pub(super) fn new(fresh: bool) -> Self {
        Self {
            route: Route::Overview,
            overlay_base: None,
            fresh,
            help_scroll: 0,
            status_scroll: 0,
            search: String::new(),
            detailed: false,
            overlay_area: Rect::default(),
            footer_hits: Vec::new(),
            frame_queued: None,
            frame_goal_badge: None,
            layout_state: super::shell::layout::LayoutState::default(),
        }
    }

    /// Opens Help on the bottom overlay slot over the current route.
    /// Sets `overlay_base` from the current route if unset (C1-06).
    pub(super) fn base_for_overlay(&mut self) {
        if self.overlay_base.is_none() {
            self.overlay_base = Some(match self.route {
                Route::Conversation => OverlayBase::Conversation,
                Route::Overview => {
                    if self.fresh {
                        OverlayBase::Blank
                    } else {
                        OverlayBase::Overview
                    }
                }
                _ => OverlayBase::Conversation,
            });
        }
    }

    pub(super) fn open_help(&mut self) {
        self.base_for_overlay();
        self.help_scroll = 0;
        self.route = Route::Help;
    }

    /// Restores the route a bounded popup was opened over.
    pub(super) fn close_overlay(&mut self) {
        let base = self.overlay_base.take();
        if let Some(base) = base {
            self.route = base.route();
        } else if matches!(
            self.route,
            Route::Help
                | Route::Usage
                | Route::Status
                | Route::Catalog(_)
                | Route::History(_)
                | Route::Plan(_)
                | Route::Rewind(_)
                | Route::Review(_)
                | Route::Queue
                | Route::Mcp
                | Route::Skills
                | Route::Requests
                | Route::Question(_)
                | Route::Permission(_)
                | Route::Jobs
                | Route::Search(_)
                | Route::Export(_)
        ) {
            // Directly-set overlay route (tests, foreground request):
            // closing returns to the conversation.
            self.route = Route::Conversation;
        }
    }
}
