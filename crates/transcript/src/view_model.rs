//! View state: the applied conversation, live and activity inputs, background hints, and the snapshot-to-row index.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::Arc;

use crate::cache::LayoutCache;
use std::time::Instant;

use super::BackgroundNotice;
use super::NoticeOutcome;
use super::TranscriptView;
use super::BACKGROUND_HINT_AFTER;
use presentation::CallDetail;
use presentation::ListPlan;
use presentation::PresentationKind;
use presentation::PresentationRow;
use presentation::TranscriptState;
use projection::ItemKind;
use projection::ItemStatus;
use projection::ToolCategory;
use projection::TranscriptItem;
use projection::TranscriptItemId;
use projection::TranscriptRows;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use runtime::ActiveConversation;
use runtime::LiveState;
use runtime::ShellOutputView;

impl TranscriptView {
    /// Creates an empty transcript view that initially follows the tail.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: TranscriptState::new(),
            items: TranscriptRows::new(),
            source_index: HashMap::new(),
            session: None,
            anchor: None,
            follow_tail: true,
            header: Arc::from(Vec::new()),
            message_total: 0,
            snapshot_rev: 0,
            sticky_cache: None,
            header_shown: 0,
            messages_when_left: None,
            pill: None,
            detailed: false,
            older_available: false,
            line_hits: Vec::new(),
            focused: None,
            expanded_groups: BTreeSet::new(),
            expanded_tools: BTreeSet::new(),
            running_since: None,
            running_seen: HashMap::new(),
            shell_sizes: HashMap::new(),
            child_pages: BTreeMap::new(),
            activity: None,
            live: None,
            queued: Vec::new(),
            live_cache: None,
            reduced_motion: std::env::var_os("MARGARITA_REDUCED_MOTION").is_some(),
            layout_cache: LayoutCache::default(),
            stream_prefix: None,
        }
    }

    /// Applies a canonical conversation snapshot and returns its row update plan.
    pub fn apply(
        &mut self,
        active: Option<&ActiveConversation>,
        detailed: CallDetail,
        shell_outputs: &[ShellOutputView],
    ) -> ListPlan {
        let detailed = detailed == presentation::CallDetail::Itemized;
        // A transient snapshot without the selected conversation must not
        // discard the reader's position. Navigation resets explicitly.
        if let Some(current) = &self.session {
            if active.is_none_or(|conversation| &conversation.key != current) {
                return ListPlan::None;
            }
        }
        let old_session = self.session.clone();
        let old_anchor = self.anchor.clone();
        let old_items = self.items.clone();
        if self.detailed != detailed {
            self.layout_cache.clear();
        }
        self.detailed = detailed;
        self.older_available = active.is_some_and(|conversation| conversation.older_available);
        for view in shell_outputs {
            self.shell_sizes.insert(view.shell_id.clone(), view.size);
        }
        let plan = self
            .state
            .apply(active, call_detail(detailed), shell_outputs);
        self.prune_running_seen();
        self.items = active.map_or_else(TranscriptRows::new, |conversation| {
            conversation.items.clone()
        });
        self.reindex();
        self.snapshot_rev = self.snapshot_rev.wrapping_add(1);
        self.message_total = self.compute_message_total();
        self.track_live_shell();
        self.session = active.map(|conversation| conversation.key.clone());

        if old_session != self.session {
            self.stream_prefix = None;
            self.child_pages.clear();
            self.layout_cache.clear();
            self.anchor = None;
            self.set_follow_tail(true);
        } else if let Some(anchor) = old_anchor {
            self.restore_anchor(anchor, &old_items);
        }

        plan
    }

    /// Sets the session header for the current width. It only appears once
    /// the oldest history is loaded, scrolling away with the conversation.
    pub fn set_header(&mut self, header: Arc<[Line<'static>]>) {
        self.header_shown = self.header_shown.min(header.len());
        self.header = header;
    }

    /// Clears reading state when the application navigates to another session.
    pub fn reset(&mut self) {
        let detailed = self.detailed;
        drop(self.state.apply(None, call_detail(detailed), &[]));
        self.items = TranscriptRows::new();
        self.message_total = 0;
        self.snapshot_rev = self.snapshot_rev.wrapping_add(1);
        self.sticky_cache = None;
        self.source_index.clear();
        self.session = None;
        self.anchor = None;
        self.set_follow_tail(true);
        self.older_available = false;
        self.line_hits.clear();
        self.live = None;
        self.queued.clear();
        self.live_cache = None;
        self.child_pages.clear();
        self.stream_prefix = None;
        self.layout_cache.clear();
    }

    /// Whether a live shell has run long enough to earn a background hint.
    #[must_use]
    pub fn background_hint(&self) -> bool {
        self.running_since
            .as_ref()
            .is_some_and(|(_, started)| started.elapsed() >= BACKGROUND_HINT_AFTER)
    }

    /// Records first-seen Running times for tool children and drops entries
    /// that are no longer running or no longer present.
    pub(super) fn prune_running_seen(&mut self) {
        let mut live: std::collections::HashSet<TranscriptItemId> =
            std::collections::HashSet::new();
        for item in self.items.iter() {
            for child in &item.children {
                if child.status == ItemStatus::Running {
                    live.insert(child.id.clone());
                }
            }
            if item.status == ItemStatus::Running {
                live.insert(item.id.clone());
            }
        }
        self.running_seen.retain(|id, _| live.contains(id));
        for id in live {
            self.running_seen.entry(id).or_insert_with(Instant::now);
        }
    }

    /// Tracks the currently live shell by presentation identity so the hint
    /// follows that exact call rather than whichever row looks tool-shaped.
    pub(super) fn track_live_shell(&mut self) {
        let live = (0..self.state.ids().len()).find_map(|index| {
            let row = self.state.row(index)?;
            let shell = row.kind == PresentationKind::Shell
                || row.burst.as_ref().is_some_and(|burst| {
                    burst
                        .running
                        .iter()
                        .any(|run| run.category == ToolCategory::Shell)
                });
            (shell && row.status == ItemStatus::Running).then(|| (row.id.clone(), index))
        });
        match live {
            Some((id, _))
                if self
                    .running_since
                    .as_ref()
                    .is_none_or(|(old, _)| old != &id) =>
            {
                self.running_since = Some((id, Instant::now()));
            }
            Some(_) => {}
            None => self.running_since = None,
        }
    }

    /// Sets the running-turn marker painted after the live tail. Passing
    /// `None` removes it without touching the canonical transcript or anchor.
    pub fn set_activity(&mut self, facts: Option<margarita_ui::throbber::Facts>) {
        self.activity = facts;
    }

    /// Replaces the prompts waiting for the turn, one painted line each.
    pub fn set_queued(&mut self, queued: Vec<Line<'static>>) {
        self.queued = queued;
    }

    /// Sets the in-flight turn's ephemeral live surface, painted after
    /// the canonical tail and before the activity row. Passing None
    /// (the turn ended) removes it without touching transcript rows.
    pub fn set_live(&mut self, live: Option<Arc<LiveState>>) {
        let unchanged = match (&self.live, &live) {
            (Some(current), Some(next)) => Arc::ptr_eq(current, next),
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            self.live_cache = None;
        }
        self.live = live;
    }

    /// While reading history, rows that arrived since leaving the tail are
    /// counted in a small pill centered on the bottom row. Clicking it (or
    /// Ctrl+End) returns to the tail.
    /// Count of Content rows whose source is user/assistant text.
    pub(super) fn message_count(&self) -> usize {
        self.message_total
    }

    /// The one full-history count, run on snapshot apply; the pill reads
    /// the maintained total thereafter.
    pub(super) fn compute_message_total(&self) -> usize {
        (0..self.state.ids().len())
            .filter(|&index| {
                self.state
                    .row(index)
                    .is_some_and(|row| row.kind == PresentationKind::Content)
                    && self
                        .state
                        .row(index)
                        .and_then(|row| self.source_item(row))
                        .is_some_and(|item| {
                            matches!(item.kind, ItemKind::AssistantText | ItemKind::UserText)
                        })
            })
            .count()
    }

    /// Rebuilds the identity index from the new canonical snapshot. This is
    /// the only full pass over history; per-row work afterwards is a lookup.
    pub(super) fn reindex(&mut self) {
        self.source_index.clear();
        for item in self.items.iter() {
            self.source_index.insert(item.id.clone(), Arc::clone(item));
        }
    }

    pub(super) fn source_item(&self, row: &PresentationRow) -> Option<&TranscriptItem> {
        self.source_index.get(row.item.as_ref()?).map(Arc::as_ref)
    }

    pub(super) fn row_style(&self, row: &PresentationRow) -> Style {
        if row.kind == PresentationKind::Content {
            if let Some(item) = self.source_item(row) {
                if item.kind == ItemKind::UserText {
                    return Style::default()
                        .fg(margarita_ui::theme::USER_FG)
                        .bg(margarita_ui::theme::USER_BG);
                }
            }
            return Style::default().fg(margarita_ui::theme::TEXT);
        }

        match row.kind {
            PresentationKind::Content => Style::default().fg(margarita_ui::theme::TEXT),
            PresentationKind::Routine => Style::default().fg(margarita_ui::theme::DIM),
            PresentationKind::Activity => match row.status {
                projection::ItemStatus::Failed => Style::default().fg(margarita_ui::theme::ERROR),
                projection::ItemStatus::Running => Style::default()
                    .fg(margarita_ui::theme::BACKGROUND_WORK)
                    .add_modifier(Modifier::BOLD),
                _ => Style::default().fg(margarita_ui::theme::WARNING),
            },
            PresentationKind::Shell => match row.status {
                ItemStatus::Running => Style::default()
                    .fg(margarita_ui::theme::BACKGROUND_WORK)
                    .add_modifier(Modifier::BOLD),
                ItemStatus::Failed => Style::default().fg(margarita_ui::theme::ERROR),
                _ => Style::default().fg(margarita_ui::theme::SELECTION),
            },
        }
    }
}

pub(super) fn background_notice(item: &TranscriptItem) -> Option<BackgroundNotice<'_>> {
    if item.marker != Some(projection::MarkerKind::BackgroundResult) {
        return None;
    }
    let Some(result) = item.background.as_ref() else {
        return Some(BackgroundNotice {
            name: None,
            outcome: NoticeOutcome::Unclassified,
        });
    };
    let outcome = match result.outcome {
        harness_api::BackgroundOutcome::Succeeded => NoticeOutcome::Succeeded,
        harness_api::BackgroundOutcome::Failed | harness_api::BackgroundOutcome::Cancelled => {
            NoticeOutcome::Failed
        }
        harness_api::BackgroundOutcome::Running => NoticeOutcome::Running,
        harness_api::BackgroundOutcome::Unknown(_) => NoticeOutcome::Unclassified,
    };
    Some(BackgroundNotice {
        name: Some(result.agent.as_str()).filter(|agent| !agent.is_empty()),
        outcome,
    })
}

/// Maps Margarita's detailed-view flag onto the presentation layer's call
/// detail: the detailed view paints every call on its own row.
const fn call_detail(detailed: bool) -> CallDetail {
    if detailed {
        presentation::CallDetail::Itemized
    } else {
        presentation::CallDetail::Grouped
    }
}

/// Protocol scaffolding that the detailed view would otherwise dump verbatim.
/// Failures, prose, tools, shells and timeline markers are never filtered: an
/// interruption or compaction notice is part of the conversation's evidence.
pub(super) fn is_noisy_detailed_row(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::System | ItemKind::Skill)
}
