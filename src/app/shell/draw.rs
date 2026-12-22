//! Terminal drawing and cell measurement for application routes.

use crate::app::shell::layout::Latch;
use crate::goal::Advertised;
use crate::goal::Connection;
use crate::session_overview::Focus;
use ratatui::layout::Constraint;
use ratatui::layout::Layout;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use std::sync::Arc;

use runtime::ConnectionStatus;
use runtime::SessionActivity;
use unicode_width::UnicodeWidthStr;

use super::conversation::Conversation;
use super::layout::agent_rows_wanted;
use super::App;
use super::PermissionScreen;
use super::Route;
use crate::editor::composer_lines;
use crate::editor::ComposerLayout;
use crate::editor::Editor;
use crate::footer::ExecutionState;
use crate::footer::FooterFacts;
use crate::queues::QueueEntry;
use crate::queues::QueueProjection;

/// One agent-list display row (C3-04).
#[derive(Clone, Debug)]
pub(super) enum AgentRowData {
    Main,
    Child {
        child_key: identity::SessionKey,
        job_id: String,
        title: String,
        activity_label: Option<String>,
        elapsed: Option<String>,
        tokens_output: f64,
    },
}

/// What the conversation paint and its layout measure from app state,
/// read once per frame at the width the conversation paints in.
struct ConversationMeasure {
    composer: ComposerLayout,
    draft_text: String,
    queued: Option<QueueProjection>,
    queued_lines: Vec<Line<'static>>,
    queued_count: usize,
    goal_badge: Option<(String, bool)>,
    has_notice: bool,
}

/// Which route the base paint in `render` belongs to. Named
/// explicitly instead of swapping `App::route`, which has no
/// `Clone` and must keep naming the foreground route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BaseKind {
    Overview,
    Conversation,
    Other,
}

impl App {
    pub(super) fn render(&mut self, frame: &mut Frame<'_>) {
        #[cfg(test)]
        {
            self.activity.counters.renders = self.activity.counters.renders.saturating_add(1);
        }
        self.screen.frame_queued = None;
        self.screen.frame_goal_badge = None;
        // The agent list is drawn from the retained parent jobs while
        // a child is displayed; reconcile them first so this frame
        // never paints a finished child as running (or misses a new
        // sibling). No-op without a retained parent.
        self.refresh_parent_jobs();
        let area = frame.area();
        self.screen.overlay_area = Rect::default();
        // Build the overlay body once, before any base paint, and
        // compute its height from that body. The base route then
        // paints its transcript into the rect the pure layout leaves
        // above the pane, and the pane paints last over the bottom.
        // The permission height hint is always the height the layout
        // will clamp to (height - 2): sizing the body from the
        // previous frame's painted height would freeze the pane at
        // its first size across resizes.
        let overlay_content = if self.route_is_overlay() {
            let hint = area.height.saturating_sub(2);
            self.overlay_content(area.width, hint)
        } else {
            None
        };
        let overlay_rows = overlay_content
            .as_ref()
            .map(|content| super::overlay::total_height(content.body_rows()).max(6));
        if let Some(rows) = overlay_rows {
            let areas = super::layout::conversation_layout(
                area,
                &super::layout::ScreenFacts {
                    composer_rows: 1,
                    notice_row: false,
                    agent_rows: 0,
                    overlay_rows: Some(rows),
                },
            );
            self.screen.overlay_area = areas.overlay;
        }
        // The base route is named explicitly instead of swapping
        // `self.screen.route` for the duration of the base paint: the
        // foreground route stays put, so nothing downstream has to
        // guess which route is really on screen.
        let base_kind = match self.screen.overlay_base {
            Some(super::OverlayBase::Conversation) => BaseKind::Conversation,
            Some(super::OverlayBase::Overview | super::OverlayBase::Blank) => BaseKind::Overview,
            None => match self.screen.route {
                Route::Overview => BaseKind::Overview,
                Route::Conversation => BaseKind::Conversation,
                _ => BaseKind::Other,
            },
        };
        // Agent rows are computed once per frame and threaded to
        // sizing, paint, notice and activity below.
        let agent_rows = if matches!(base_kind, BaseKind::Conversation) {
            agent_rows(&self.conversation)
        } else {
            Vec::new()
        };
        self.render_base(frame, area, base_kind, &agent_rows, overlay_rows);
        if let Some(content) = &overlay_content {
            super::overlay::paint_overlay(frame, self.screen.overlay_area, content);
        }
        if overlay_rows.is_some() {
            // Footer clicks must not fire through a foreground popup.
            self.screen.footer_hits.clear();
        }
    }

    fn render_base(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        base_kind: BaseKind,
        agent_rows: &[AgentRowData],
        overlay_rows: Option<u16>,
    ) {
        // Measured once per frame; the footer, the layout, and the paint
        // all read this value.
        let measure_width = if overlay_rows.is_some() {
            area.width
        } else {
            self.conversation_body_width(area)
        };
        let measure = self.measure_conversation(measure_width, overlay_rows.is_some());
        if overlay_rows.is_some() && matches!(base_kind, BaseKind::Conversation) {
            // Overlay open: transcript takes the top via the pure layout,
            // the overlay pane takes the bottom; no composer/footer. The
            // overlay layout keeps the allotment it has always used.
            let agents = agent_rows_wanted(agent_rows.len(), area.height.saturating_add(1));
            self.render_conversation(frame, area, agents, measure, agent_rows, overlay_rows);
            return;
        }
        if matches!(base_kind, BaseKind::Overview | BaseKind::Conversation) {
            // Agent list (C3-04) sits below the footer; overview has none.
            // The footer takes exactly the rows the conversation layout gives.
            let agent_wanted = if matches!(base_kind, BaseKind::Conversation) {
                self.agent_allotment(area, agent_rows.len(), &measure)
            } else {
                0
            };
            let footer_height = agent_wanted.saturating_add(1);
            let [body, footer] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(footer_height)])
                    .areas(area);
            match base_kind {
                BaseKind::Overview => self.render_overview(frame, body),
                _ => self.render_session(
                    frame,
                    body,
                    agent_wanted,
                    measure,
                    agent_rows,
                    overlay_rows,
                ),
            }
            if overlay_rows.is_some() {
                // Overlay over this base: no footer row paints.
                self.screen.footer_hits.clear();
            } else {
                let footer_row = Rect::new(footer.x, footer.y, footer.width, 1);
                self.render_footer(frame, footer_row);
                if footer.height > 1 {
                    let agents_area =
                        Rect::new(footer.x, footer.y + 1, footer.width, footer.height - 1);
                    self.render_agent_list(frame, agents_area, agent_rows);
                } else {
                    self.catalog.agent_hits.clear();
                }
            }
        }
        // Every other base route is a foreground overlay route with
        // no base of its own: it paints only through the overlay
        // slot in `render`, so there is nothing to do here.
    }

    fn render_overview(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let has_notice = self.has_notice();
        let width = area.width.saturating_sub(2).max(1);
        let searching = self.overview.searching;
        let (input_text, input_cursor) = if searching {
            (self.overview.search.text(), self.overview.search.cursor())
        } else {
            (self.overview.editor.text(), self.overview.editor.cursor())
        };
        let input_empty = input_text.is_empty();
        let ComposerLayout {
            lines,
            row_starts: _,
            cursor_row: row,
            cursor_column: column,
        } = composer_lines(input_text, input_cursor, usize::from(width));
        let rows = lines.len().min(usize::from((area.height / 4).max(1))) as u16;
        let [list, notice, composer] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(u16::from(has_notice)),
            Constraint::Length(rows.saturating_add(2)),
        ])
        .areas(area);
        if self.screen.fresh {
            let header = self.welcome_lines(usize::from(list.width.saturating_sub(2)));
            let inset = Rect::new(
                list.x.saturating_add(1),
                list.y,
                list.width.saturating_sub(2),
                list.height,
            );
            super::overlay::paint_lines(frame, inset, &header, 0);
        } else {
            self.overview.view.render(
                frame,
                list,
                if !self.overview.focused {
                    Focus::Focused
                } else {
                    Focus::Unfocused
                },
            );
        }
        self.render_notice(frame, notice, self.agent_list_visible());
        let inner = prompt_box(frame, composer, None, None);
        let location = self
            .overview
            .project
            .as_ref()
            .map_or(self.overview.working_directory.as_str(), |(location, _)| {
                location.as_str()
            });
        let directory = directory_name(location);
        let overview_marker = if searching {
            Span::styled(
                "/",
                Style::default()
                    .fg(margarita_ui::theme::PERMISSION)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            )
        } else if self.overview.editor.text().starts_with('!') {
            Span::styled("!", Style::default().fg(margarita_ui::theme::SHELL))
        } else if self.overview.focused {
            Span::styled(
                "❯",
                Style::default()
                    .fg(margarita_ui::theme::TEXT)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            )
        } else {
            Span::styled(
                "❯",
                Style::default()
                    .fg(margarita_ui::theme::DIM)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            )
        };
        frame.render_widget(Line::from(overview_marker), inner);
        let input = Rect::new(
            inner.x.saturating_add(2),
            inner.y,
            inner.width.saturating_sub(2),
            inner.height,
        );
        if input.is_empty() {
            return;
        }
        let offset = row.saturating_sub(usize::from(input.height.saturating_sub(1)));
        if input_empty {
            let placeholder = if searching {
                "Search sessions".to_owned()
            } else if self.screen.fresh {
                format!("working in {directory} · ← overview")
            } else {
                format!("New session in {directory}")
            };
            frame.render_widget(Line::from(placeholder).fg(margarita_ui::theme::DIM), input);
        } else {
            let visible = lines
                .into_iter()
                .skip(offset)
                .take(usize::from(input.height))
                .map(Line::from)
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(visible), input);
        }
        if (self.overview.focused || searching) && !self.dispatches.creating() {
            self.composer.soft_cursor = cursor_pos(input, column, row.saturating_sub(offset));
        }
    }

    /// The reference completion rows: `  label  detail`, the highlighted one
    /// in the accent colour, the detail always dim.
    fn render_completion(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        items: &[crate::completion::Item],
    ) {
        if items.is_empty() || area.is_empty() {
            return;
        }
        let selected = self
            .composer
            .completion_index
            .min(items.len().saturating_sub(1));
        let rows = usize::from(area.height);
        let width = usize::from(area.width);
        // Window over exactly `rows` (VISIBLE=5 from caller, clamped here):
        // centred, with ↑/↓ more rows taking slots when clipped (C3-05).
        let clipped = items.len() > rows;
        let content_rows = if clipped {
            rows.saturating_sub(2).max(1)
        } else {
            rows
        };
        let start = margarita_ui::ui::centred_window(selected, items.len(), content_rows);
        let label_width = items
            .iter()
            .map(|i| unicode_width::UnicodeWidthStr::width(i.label.as_str()))
            .max()
            .unwrap_or(0)
            .saturating_add(3)
            .min((width * 2 / 5).max(1));
        let mut row_index = 0usize;
        let paint = |frame: &mut Frame<'_>, y: u16, line: Line<'static>| {
            frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
        };
        if clipped && start > 0 {
            paint(
                frame,
                area.y + row_index as u16,
                Line::from(format!("  ↑ {} more", start)).fg(margarita_ui::theme::DIM),
            );
            row_index += 1;
        }
        for (offset, item) in items.iter().skip(start).take(content_rows).enumerate() {
            let is_selected = start + offset == selected;
            let line = completion_row(item, label_width, width, is_selected);
            paint(frame, area.y + row_index as u16, line);
            row_index += 1;
        }
        if clipped {
            let end = (start + content_rows).min(items.len());
            if end < items.len() {
                paint(
                    frame,
                    area.y + row_index as u16,
                    Line::from(format!("  ↓ {} more", items.len() - end))
                        .fg(margarita_ui::theme::DIM),
                );
            }
        }
    }

    /// The open conversation's live state, when the snapshot's active
    /// conversation is the open session.
    pub(super) fn live_state(&self) -> Option<std::sync::Arc<runtime::LiveState>> {
        let session = self.conversation.session.as_ref()?;
        let snapshot = self.conversation.snapshot.as_ref()?;
        let active = snapshot.active.as_ref()?;
        (active.key == *session)
            .then(|| snapshot.live.clone())
            .flatten()
    }

    /// Cache key for the slash-command names: snapshot epoch and
    /// revisions plus the open session identity. `0` is the
    /// empty-cache sentinel, so a computed `0` maps to `1`.
    fn slash_cache_key_for(&self) -> u64 {
        use std::hash::Hash;
        use std::hash::Hasher;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        match self.conversation.snapshot.as_deref() {
            Some(snapshot) => {
                snapshot.epoch.get().hash(&mut hasher);
                snapshot.catalog_revision.hash(&mut hasher);
                format!("{:?}", snapshot.status).hash(&mut hasher);
                // The loaded server command list itself: its slice
                // identity and length change when commands finish
                // loading, which is exactly when the cached names
                // must be rebuilt. Transcript revisions deliberately
                // do not participate (they move on every message).
                match self
                    .conversation
                    .session
                    .as_ref()
                    .and_then(|session| snapshot.catalog_for(session))
                    .and_then(|catalog| catalog.commands.loaded())
                {
                    Some(commands) => {
                        1u8.hash(&mut hasher);
                        // Content, not slice identity: a replacement catalog
                        // at a reused address must not serve stale names.
                        commands.len().hash(&mut hasher);
                        for command in commands {
                            command.name.hash(&mut hasher);
                        }
                    }
                    None => 0u8.hash(&mut hasher),
                }
            }
            None => 0u64.hash(&mut hasher),
        }
        match self.conversation.session.as_ref() {
            Some(key) => {
                format!("{:?}", key.server()).hash(&mut hasher);
                format!("{:?}", key.session()).hash(&mut hasher);
            }
            None => 0u64.hash(&mut hasher),
        }
        let key = hasher.finish();
        if key == 0 {
            1
        } else {
            key
        }
    }

    /// Local command names plus the open session server command
    /// names, cached in `slash_cache` and rebuilt only when the
    /// key above changes (epoch/revisions/session identity).
    pub(super) fn known_slash_commands(&mut self) -> &[String] {
        let key = self.slash_cache_key_for();
        if self.catalog.slash_cache_key != key {
            let mut names: Vec<String> = client_core::LocalCommand::ALL
                .iter()
                .map(|c| c.name().to_owned())
                .collect();
            if let Some(server) = self
                .conversation
                .snapshot
                .as_ref()
                .filter(|s| s.status == runtime::ConnectionStatus::Ready)
                .zip(self.conversation.session.as_ref())
                .and_then(|(s, session)| s.catalog_for(session))
                .and_then(|c| c.commands.loaded())
            {
                for command in server {
                    if !names.contains(&command.name) {
                        names.push(command.name.clone());
                    }
                }
            }
            self.catalog.slash_cache = names;
            self.catalog.slash_cache_key = key;
        }
        &self.catalog.slash_cache
    }

    /// Paints agent rows into `area` (below footer) and records hits.
    fn render_agent_list(&mut self, frame: &mut Frame<'_>, area: Rect, rows: &[AgentRowData]) {
        self.catalog.agent_hits.clear();
        if area.is_empty() {
            return;
        }
        let viewing_root = self.conversation.parent.is_none();
        let width = usize::from(area.width);
        // A window over the rows the area can show, the same mechanism as the
        // completion list: centred on the focused row, with ↑/↓ more rows
        // taking slots when clipped.
        let total = rows.len();
        let height = usize::from(area.height);
        let clipped = total > height;
        let content_rows = if clipped {
            height.saturating_sub(2).max(1)
        } else {
            height
        };
        let selected = self
            .catalog
            .agent_focus
            .unwrap_or(0)
            .min(total.saturating_sub(1));
        let start = margarita_ui::ui::centred_window(selected, total, content_rows);
        let end = (start + content_rows).min(total);
        let top = usize::from(clipped && start > 0);
        if top == 1 {
            frame.render_widget(
                Line::from(format!("  ↑ {start} more")).fg(margarita_ui::theme::DIM),
                Rect::new(area.x, area.y, area.width, 1),
            );
        }
        if clipped && end < total {
            frame.render_widget(
                Line::from(format!("  ↓ {} more", total - end)).fg(margarita_ui::theme::DIM),
                Rect::new(area.x, area.y + (top + end - start) as u16, area.width, 1),
            );
        }
        for (slot, (index, row)) in rows
            .iter()
            .enumerate()
            .skip(start)
            .take(content_rows)
            .enumerate()
        {
            let y = area.y + (top + slot) as u16;
            let rect = Rect::new(area.x, y, area.width, 1);
            let focused = self.catalog.agent_focus == Some(index);
            let prefix = if focused { "❯" } else { " " };
            let prefix_style = if focused {
                Style::default().fg(margarita_ui::theme::SELECTION)
            } else {
                Style::default().fg(margarita_ui::theme::TEXT)
            };
            match row {
                AgentRowData::Main => {
                    let (glyph, style) = if viewing_root {
                        (
                            "●",
                            Style::default()
                                .fg(margarita_ui::theme::TEXT_STRONG)
                                .add_modifier(ratatui::style::Modifier::BOLD),
                        )
                    } else {
                        ("○", Style::default().fg(margarita_ui::theme::DIM))
                    };
                    let line = Line::from(vec![
                        Span::styled(prefix.to_owned(), prefix_style),
                        Span::styled(glyph.to_owned(), style),
                        Span::styled(
                            " main".to_owned(),
                            if viewing_root {
                                Style::default()
                                    .fg(margarita_ui::theme::TEXT_STRONG)
                                    .add_modifier(ratatui::style::Modifier::BOLD)
                            } else {
                                Style::default().fg(margarita_ui::theme::DIM)
                            },
                        ),
                    ]);
                    frame.render_widget(line, rect);
                    self.catalog
                        .agent_hits
                        .push((rect, crate::app::AgentTarget::Main));
                }
                AgentRowData::Child {
                    child_key,
                    title,
                    activity_label,
                    elapsed,
                    tokens_output,
                    ..
                } => {
                    let is_viewed = self.conversation.session.as_ref() == Some(child_key);
                    let glyph = if is_viewed { "●" } else { "○" };
                    let glyph_style = if is_viewed {
                        Style::default()
                            .fg(margarita_ui::theme::TEXT)
                            .add_modifier(ratatui::style::Modifier::BOLD)
                    } else {
                        Style::default().fg(margarita_ui::theme::DIM)
                    };
                    let mut right_parts: Vec<String> = Vec::new();
                    if let Some(elapsed) = elapsed {
                        right_parts.push(elapsed.clone());
                    }
                    if *tokens_output > 0.0 && width >= 45 {
                        right_parts.push(format!(
                            "↓ {} tokens",
                            margarita_ui::throbber::compact_tokens(*tokens_output as u64)
                        ));
                    }
                    let right = right_parts.join(" · ");
                    let show_activity = width >= 60;
                    let title_text = margarita_ui::ui::truncate_end(&safe_text(title), 24);
                    let title_pad = 24usize.saturating_sub(title_text.width());
                    let title_padded = format!("{title_text}{}", " ".repeat(title_pad));
                    let activity = if show_activity {
                        activity_label.clone().unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let activity = margarita_ui::ui::truncate_end(
                        &safe_text(&activity),
                        width.saturating_sub(1 + 1 + 1 + 24 + 2),
                    );
                    // Build: prefix glyph space title(24) two spaces activity ... right-aligned right
                    let mut spans = vec![
                        Span::styled(prefix.to_owned(), prefix_style),
                        Span::styled(glyph.to_owned(), glyph_style),
                        Span::raw(" "),
                        Span::styled(
                            title_padded.clone(),
                            Style::default().fg(margarita_ui::theme::TEXT),
                        ),
                        Span::raw("  "),
                    ];
                    if !activity.is_empty() {
                        spans.push(Span::styled(
                            activity,
                            Style::default().fg(margarita_ui::theme::DIM),
                        ));
                    }
                    let used: usize = spans
                        .iter()
                        .map(|sp| unicode_width::UnicodeWidthStr::width(sp.content.as_ref()))
                        .sum();
                    let right_width = right.width();
                    if !right.is_empty() && used + right_width < width {
                        let pad = width - used - right_width;
                        spans.push(Span::raw(" ".repeat(pad)));
                        spans.push(Span::styled(
                            right,
                            Style::default().fg(margarita_ui::theme::DIM),
                        ));
                    }
                    frame.render_widget(Line::from(spans), rect);
                    self.catalog.agent_hits.push((
                        rect,
                        crate::app::AgentTarget::Child(child_key.session().clone()),
                    ));
                }
            }
        }
    }

    fn render_footer(&mut self, frame: &mut Frame<'_>, area: Rect) {
        // A blank new session is a conversation-to-be, not the session list.
        let fresh = matches!(self.screen.route, Route::Overview) && self.screen.fresh;
        let overview = matches!(self.screen.route, Route::Overview) && !fresh;
        // On the overview the footer shows what a new session would start
        // with, not the last opened session.
        let summary = self
            .conversation
            .summary()
            .filter(|_| !matches!(self.screen.route, Route::Overview));
        let choosing = matches!(self.screen.route, Route::Overview);
        let status = if choosing {
            &self.catalog.new_snapshot
        } else {
            &self.conversation.snapshot
        }
        .as_ref()
        .map(|snapshot| snapshot.status);
        let state = if !overview
            && self
                .permissions
                .requests
                .needs_input(self.conversation.session.as_ref())
        {
            ExecutionState::NeedsInput
        } else {
            match status {
                None | Some(ConnectionStatus::Connecting) => ExecutionState::Connecting,
                Some(ConnectionStatus::Offline) => ExecutionState::Offline,
                Some(ConnectionStatus::Unauthorized) => ExecutionState::Unauthorized,
                Some(ConnectionStatus::Stopped) => ExecutionState::Disconnected,
                Some(ConnectionStatus::Incompatible) => ExecutionState::Incompatible,
                Some(ConnectionStatus::Ready) if overview => ExecutionState::Overview,
                Some(ConnectionStatus::Ready) => match summary.map(|item| &item.activity) {
                    Some(SessionActivity::Busy) => ExecutionState::Working,
                    Some(SessionActivity::Retry { .. }) => ExecutionState::Retrying,
                    Some(SessionActivity::Idle) => ExecutionState::Idle,
                    _ => ExecutionState::Connected,
                },
            }
        };
        let running_shells = self
            .conversation
            .jobs
            .running()
            .iter()
            .filter(|j| j.kind == "shell")
            .count();
        let running_agents = self
            .conversation
            .jobs
            .running()
            .iter()
            .filter(|j| j.kind == "subagent")
            .count();
        let permissions_text = self
            .permission_mode_now()
            .map(|mode| mode.wire().to_owned())
            .or_else(|| self.permission_policy_now().map(policy_text));
        let facts = FooterFacts {
            permissions: permissions_text.as_deref().filter(|_| !choosing),
            // A deferred agent switch is what the next message will use,
            // mirroring the pending model below.
            agent: summary
                .and_then(|item| item.pending_agent.as_deref())
                .or_else(|| summary.and_then(|item| item.agent.as_deref()))
                .or_else(|| {
                    choosing
                        .then_some(self.catalog.new_choice.agent.as_deref())
                        .flatten()
                }),
            // A deferred choice is what the next message will use.
            model: self
                .conversation
                .session
                .as_ref()
                .filter(|_| !choosing)
                .and_then(|session| self.composer.pending_models.get(session))
                .or_else(|| summary.and_then(|item| item.pending_model.as_ref()))
                .or_else(|| summary.and_then(|item| item.model.as_ref()))
                .or_else(|| {
                    choosing
                        .then_some(self.catalog.new_choice.model.as_ref())
                        .flatten()
                }),
            state,
            queued: match &self.screen.frame_queued {
                Some(queue) => queue.pending_count(),
                None => self
                    .queued_projection()
                    .map_or(0, |queue| queue.pending_count()),
            },
            interruptible: matches!(state, ExecutionState::Working | ExecutionState::Retrying),
            shells: running_shells,
            agents: running_agents,
            jobs_supported: self.jobs_supported(),
            // Lifetime tokens ride with the server snapshot; None until the
            // server reports them, never fabricated.
            tokens: summary.map(|item| &item.tokens),
            // Only once a report is cached from opening /usage; the footer
            // never fetches one proactively.
            usage_percent: crate::footer::cached_usage_percent(self.usage_limits_now()),
            cost: summary.and_then(|item| item.cost),
            stale: status != Some(ConnectionStatus::Ready),
        };
        let segments = crate::footer::footer_segments(&facts, area.width);
        let left_cells_est = 1
            + segments.iter().map(|seg| seg.text.width()).sum::<usize>()
            + segments.len().saturating_sub(1) * 3;
        let right_segments = crate::footer::footer_right(&facts, area.width, left_cells_est);
        let mut parts = vec![Span::raw(" ")];
        let mut column = area.x + 1;
        self.screen.footer_hits.clear();
        for (index, segment) in segments.iter().enumerate() {
            if index > 0 {
                parts.push(Span::raw(" · ").fg(margarita_ui::theme::DIM));
                column += 3;
            }
            let width = u16::try_from(segment.text.width()).unwrap_or(u16::MAX);
            let style = match segment.role {
                crate::footer::SegmentRole::Agent => {
                    Style::default().fg(margarita_ui::theme::AGENT)
                }
                crate::footer::SegmentRole::Queue | crate::footer::SegmentRole::State
                    if state == ExecutionState::NeedsInput =>
                {
                    Style::default().fg(margarita_ui::theme::WARNING)
                }
                _ => Style::default().fg(margarita_ui::theme::DIM),
            };
            if let Some(action) = segment.action {
                self.screen
                    .footer_hits
                    .push((Rect::new(column, area.y, width, 1), action));
            }
            parts.push(Span::styled(safe_text(&segment.text), style));
            column += width;
        }
        // Right side (C3-02): right-aligned ending one cell before
        // the edge. `footer_right` already dropped segments that do
        // not fit after the left side plus its gap (measured by
        // `left_cells_est` above); the guard here re-checks against
        // the painted left end (`column`) so the two sides can
        // never overlap, whatever the estimates assumed.
        let right = &right_segments;
        if !right.is_empty() {
            let total: usize =
                right.iter().map(|p| p.text.width()).sum::<usize>() + (right.len() - 1) * 3;
            let mut rx = area.x
                + area
                    .width
                    .saturating_sub(1)
                    .saturating_sub(u16::try_from(total).unwrap_or(u16::MAX));
            if rx >= column.saturating_add(2) {
                let mut rparts: Vec<Span<'static>> = vec![Span::raw(
                    " ".repeat(usize::from(rx.saturating_sub(area.x))),
                )];
                for (i, seg) in right.iter().enumerate() {
                    if i > 0 {
                        rparts.push(Span::raw(" · ").fg(margarita_ui::theme::DIM));
                        rx += 3;
                    }
                    let w = u16::try_from(seg.text.width()).unwrap_or(u16::MAX);
                    let style = match seg.role {
                        crate::footer::SegmentRole::Background => {
                            Style::default().fg(margarita_ui::theme::BACKGROUND_WORK)
                        }
                        _ => Style::default().fg(margarita_ui::theme::DIM),
                    };
                    if let Some(action) = seg.action {
                        self.screen
                            .footer_hits
                            .push((Rect::new(rx, area.y, w, 1), action));
                    }
                    rparts.push(Span::styled(safe_text(&seg.text), style));
                    rx += w;
                }
                frame.render_widget(Line::from(rparts), area);
            }
        }
        frame.render_widget(Line::from(parts), area);
    }

    /// The reference session header for the open session, or for a new
    /// session in the launch directory when none is open yet.
    pub(super) fn welcome_lines(&mut self, width: usize) -> Arc<[Line<'static>]> {
        let greeting = match self.conversation.session.clone() {
            Some(key) => {
                if !self.catalog.greetings.contains_key(&key) {
                    let pick = margarita_ui::welcome::greeting(&self.catalog.recent_greetings);
                    self.catalog.recent_greetings.push(pick.clone());
                    if self.catalog.recent_greetings.len() > 8 {
                        self.catalog.recent_greetings.remove(0);
                    }
                    self.catalog.greetings.insert(key.clone(), pick);
                }
                self.catalog
                    .greetings
                    .get(&key)
                    .cloned()
                    .unwrap_or_default()
            }
            None => self.catalog.fresh_greeting.clone(),
        };
        let summary = if self.conversation.session.is_some() {
            self.conversation.summary()
        } else {
            None
        };
        let directory = summary.map_or_else(
            || {
                self.overview
                    .project
                    .as_ref()
                    .map_or(self.overview.working_directory.clone(), |(location, _)| {
                        location.as_str().to_owned()
                    })
            },
            |item| item.location.as_str().to_owned(),
        );
        let key = (greeting.clone(), directory.clone(), width);
        if let Some(cache) = &self.catalog.welcome_cache {
            if cache.key == key {
                return cache.lines.clone();
            }
        }
        #[cfg(test)]
        {
            self.activity.counters.welcome_rebuilds =
                self.activity.counters.welcome_rebuilds.saturating_add(1);
        }
        let built: Arc<[Line<'static>]> = Arc::from(
            margarita_ui::welcome::lines(
                &margarita_ui::welcome::Facts {
                    greeting: &greeting,
                    directory: &directory,
                },
                width,
            )
            .as_slice(),
        );
        self.catalog.welcome_cache = Some(super::WelcomeCache {
            key,
            lines: built.clone(),
        });
        built
    }

    /// Whether the bottom overlay slot is open over the base route.
    pub(super) fn overlay_active(&self) -> bool {
        self.screen.overlay_base.is_some() || self.route_is_overlay()
    }

    /// Server commands for Help rows (same filter as completion).
    fn help_server_commands(&self) -> Vec<harness_api::CommandInfo> {
        self.conversation
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
            .zip(self.conversation.session.as_ref())
            .and_then(|(snapshot, session)| snapshot.catalog_for(session))
            .and_then(|catalog| catalog.commands.loaded())
            .unwrap_or_default()
            .to_vec()
    }

    /// Routes painted on the bottom overlay slot (C1-05/C1-06).
    /// `Route::Overview` (session list) stays full-screen, out of scope.
    fn route_is_overlay(&self) -> bool {
        matches!(
            self.screen.route,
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
        )
    }

    /// Builds the overlay content for the current route (C1-06),
    /// once per frame in `render`. `overlay_height_hint` is the
    /// pane height the permission body should plan for (see
    /// `render`); it is not read back from `self.screen.overlay_area`.
    fn overlay_content(
        &self,
        width: u16,
        overlay_height_hint: u16,
    ) -> Option<super::overlay::LinesContent> {
        use super::overlay::LinesContent;
        let make = |title: &str,
                    subtitle: Option<String>,
                    hints: Vec<String>,
                    lines: Vec<Line<'static>>,
                    scroll: usize| LinesContent {
            title: title.to_owned(),
            subtitle,
            hints,
            lines,
            scroll,
        };
        match &self.screen.route {
            Route::Help => {
                let (commands, keys) = super::overlay::help_unavailable(&self.conversation);
                let rows = crate::help::rows(
                    &self.help_server_commands(),
                    &crate::help::Unavailable {
                        commands: &commands,
                        keys: &keys,
                    },
                );
                let lines = help_lines(&rows, width);
                Some(make(
                    "Help",
                    None,
                    vec!["↑/↓ to scroll".to_owned(), "esc to close".to_owned()],
                    lines,
                    self.screen.help_scroll,
                ))
            }
            Route::Usage => {
                let mut lines = match self.usage_now() {
                    Some(usage) => {
                        let mut lines = margarita_ui::usage::lines(&usage);
                        lines.extend(margarita_ui::usage::limit_lines(self.usage_limits_now()));
                        lines
                    }
                    None => vec![
                        Line::from("Usage is not available yet."),
                        Line::from("Waiting for this session's loaded history and connection."),
                    ],
                };
                lines.extend(session_stats_lines(self.stats_now()));
                let subtitle = self.conversation.summary().map(|s| safe_text(&s.title));
                Some(make(
                    "Usage",
                    subtitle,
                    vec!["esc to close".to_owned()],
                    lines,
                    0,
                ))
            }
            Route::Status => Some(make(
                "Status",
                None,
                vec!["↑/↓ to scroll".to_owned(), "esc to close".to_owned()],
                self.status_lines(),
                self.screen.status_scroll,
            )),
            Route::Catalog(picker) => Some(picker.overlay_lines(width)),
            Route::History(view) => Some(view.overlay_lines()),
            Route::Plan(view) => Some(view.overlay_lines()),
            Route::Rewind(view) => Some(view.overlay_lines(width)),
            Route::Review(picker) => Some(picker.overlay_lines()),
            Route::Queue => Some(self.queue_overlay_lines()),
            Route::Mcp => Some(self.mcp_overlay_lines(width)),
            Route::Skills => Some(self.skills_overlay_lines(width)),
            Route::Requests => Some(self.requests_overlay_lines()),
            Route::Question(question) => Some(question.overlay_lines(width, overlay_height_hint)),
            Route::Permission(screen) => {
                Some(self.permission_overlay_lines(screen, width, overlay_height_hint))
            }
            Route::Jobs => Some(self.jobs_overlay_lines()),
            Route::Search(editor) => Some(self.editor_overlay_lines(
                width,
                "Find in transcript",
                editor,
                vec![
                    "enter to find".to_owned(),
                    "ctrl+g to find next".to_owned(),
                    "ctrl+shift+g to find previous".to_owned(),
                    "esc to close".to_owned(),
                ],
            )),
            Route::Export(path) => Some(self.editor_overlay_lines(
                width,
                match path.purpose {
                    crate::app::screen::EditorPurpose::Export => "Export transcript",
                    crate::app::screen::EditorPurpose::Import => "Import session",
                },
                &path.editor,
                match path.purpose {
                    crate::app::screen::EditorPurpose::Export => {
                        vec!["enter to export".to_owned(), "esc to close".to_owned()]
                    }
                    crate::app::screen::EditorPurpose::Import => {
                        vec!["enter to import".to_owned(), "esc to close".to_owned()]
                    }
                },
            )),
            Route::Overview | Route::Conversation => None,
        }
    }

    /// Queue body: entries as list rows plus its status line (C1-06).
    fn queue_overlay_lines(&self) -> super::overlay::LinesContent {
        use super::overlay::LinesContent;
        let projection = self.queue_projection().map(|(_, p)| p);
        let mut lines: Vec<Line<'static>> = Vec::new();
        match &projection {
            None => lines.push(Line::from("Queue unavailable for this view")),
            Some(p) if p.entries.is_empty() => {
                let text = if p.paused.is_some() {
                    "No queued prompts; the queue is still paused"
                } else {
                    "No published pending prompts"
                };
                lines.push(Line::from(text));
            }
            Some(p) => {
                let selected = self
                    .queue
                    .selection()
                    .and_then(|identity| p.index_of(identity));
                let label_width = p
                    .entries
                    .iter()
                    .map(|e| unicode_width::UnicodeWidthStr::width(e.state.as_str()))
                    .max()
                    .unwrap_or(0)
                    .max(1);
                for (index, entry) in p.entries.iter().enumerate() {
                    lines.push(margarita_ui::ui::list_row(
                        &margarita_ui::ui::Row {
                            label: &entry.state,
                            detail: &entry.text,
                            selected: selected == Some(index),
                            enabled: true,
                        },
                        label_width,
                        200,
                    ));
                }
            }
        }
        let message = if self.queue.confirmation().is_some() {
            "Cancel the selected queued prompt?"
        } else if self.queue.pending() {
            "Waiting for the harness…"
        } else if let Some(label) = projection.as_ref().and_then(QueueProjection::paused_label) {
            label
        } else {
            self.notice.text.as_str()
        };
        lines.push(Line::from(safe_text(message)).fg(margarita_ui::theme::DIM));
        let hints = if self.queue.confirmation().is_some() {
            vec![
                "y to confirm removal".to_owned(),
                "esc to keep prompt".to_owned(),
            ]
        } else {
            vec![
                "↑/↓ to select".to_owned(),
                "s to steer".to_owned(),
                "x to remove".to_owned(),
                "esc to close".to_owned(),
            ]
        };
        let scroll = self
            .queue
            .selection()
            .and_then(|identity| projection.as_ref().and_then(|p| p.index_of(identity)))
            .unwrap_or(0);
        LinesContent {
            title: "Queued prompts".to_owned(),
            subtitle: None,
            hints,
            lines,
            scroll,
        }
    }

    /// Requests body: the displayed tree's pending rows as list rows (C1-06).
    fn requests_overlay_lines(&self) -> super::overlay::LinesContent {
        use super::overlay::LinesContent;
        let pending = self
            .permissions
            .requests
            .pending_for_tree(self.conversation.session.as_ref());
        let selected = self
            .permissions
            .requests
            .selected_index_for(self.conversation.session.as_ref())
            .min(pending.len().saturating_sub(1));
        let mut lines = Vec::new();
        if pending.is_empty() {
            lines.push(Line::from("No request is waiting."));
        } else {
            for (index, request) in pending.iter().enumerate() {
                let owner = if request.child {
                    format!("{} · child", request.session)
                } else if let Some(directory) = &request.directory {
                    format!("{} · {directory}", request.session)
                } else {
                    request.session.to_string()
                };
                let label = format!("{} · {}", request.kind.label(), request.title);
                lines.push(margarita_ui::ui::list_row(
                    &margarita_ui::ui::Row {
                        label: &label,
                        detail: &owner,
                        selected: index == selected,
                        enabled: true,
                    },
                    unicode_width::UnicodeWidthStr::width(label.as_str()).max(1),
                    200,
                ));
            }
        }
        LinesContent {
            title: "Input requests".to_owned(),
            subtitle: None,
            hints: vec![
                "↑/↓ to select".to_owned(),
                "enter to review".to_owned(),
                "esc to close".to_owned(),
            ],
            lines,
            scroll: selected,
        }
    }

    /// Permission body: today's text plus choices (slot only; C3-08 restyles).
    /// Permission dialog on the overlay (C3-08). Choices come from B15
    /// `request.decisions` via PermissionScreen (unchanged data).
    fn permission_overlay_lines(
        &self,
        screen: &PermissionScreen,
        width: u16,
        height: u16,
    ) -> super::overlay::LinesContent {
        use super::overlay::LinesContent;
        // Subtitle: action keeping its end, plus child title suffix.
        let request = &screen.view.request;
        // The suffix names the session that asked, which is not always the viewed one.
        let requester = self.conversation.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|summary| summary.key.session() == &request.session_id)
        });
        let child_suffix = if let Some(summary) = requester.filter(|s| s.parent.is_some()) {
            format!(" · {}", safe_text(&summary.title))
        } else {
            String::new()
        };
        let subtitle_raw = format!("{}{child_suffix}", safe_text(&request.action));
        let subtitle = margarita_ui::ui::truncate_start(
            &subtitle_raw,
            usize::from(width).saturating_sub(24).max(8),
        );
        // Body text: the request message and resources always paint;
        // a matching transcript diff preview follows below them, never
        // replaces them (the user approves the request, not the diff).
        let mut body_lines: Vec<Line<'static>> = Vec::new();
        {
            // Amaretto sends the prompt detail as both the message and the
            // sole resource; print identical texts once, but never drop
            // two texts that really differ.
            let mut parts: Vec<String> = Vec::new();
            let mut push_unique = |part: &str| {
                if !parts.iter().any(|existing| existing == part) {
                    parts.push(part.to_owned());
                }
            };
            if let Some(message) = &request.message {
                push_unique(message);
            }
            for resource in &request.resources {
                push_unique(resource);
            }
            let text = if parts.is_empty() {
                permission_body_text(&request.action)
            } else {
                parts
                    .iter()
                    .map(|part| permission_body_text(part))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let layout =
                composer_lines(&text, 0, usize::from(width.max(1)).saturating_sub(4).max(1));
            body_lines.extend(
                layout
                    .lines
                    .into_iter()
                    .map(|l| Line::from(l).fg(margarita_ui::theme::TEXT)),
            );
        }
        let diff_lines =
            self.permission_diff_lines(screen, usize::from(width.max(1)).saturating_sub(4));
        if let Some(diff) = diff_lines.filter(|l| !l.is_empty()) {
            body_lines.push(Line::from(""));
            body_lines.extend(diff);
        }
        // Options always visible: reserve their rows + blank separator first.
        let option_count = screen.choices.len();
        let visible_total = usize::from(
            height
                .saturating_sub(super::overlay::OVERLAY_FIXED_ROWS)
                .max(1),
        );
        let option_rows = option_count + 1; // blank + options
        let text_visible = visible_total.saturating_sub(option_rows).max(1);
        let max_scroll = body_lines.len().saturating_sub(text_visible);
        let scroll = screen.scroll.min(max_scroll);
        let mut lines: Vec<Line<'static>> = body_lines
            .into_iter()
            .skip(scroll)
            .take(text_visible)
            .collect();
        while lines.len() < text_visible {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(""));
        for (index, choice) in screen.choices.iter().enumerate() {
            let selected = index == screen.selected;
            let marker = if selected { "❯" } else { " " };
            let label = format!("{marker} {}. {}", index + 1, safe_text(&choice.label));
            let style = if selected {
                Style::default()
                    .fg(margarita_ui::theme::SELECTION)
                    .add_modifier(ratatui::style::Modifier::BOLD)
            } else {
                Style::default().fg(margarita_ui::theme::TEXT)
            };
            lines.push(Line::from(Span::styled(label, style)));
        }
        LinesContent {
            title: "Permission request".to_owned(),
            subtitle: Some(subtitle),
            hints: vec![
                "↑/↓ to select".to_owned(),
                "enter to confirm".to_owned(),
                "pgup/pgdn to scroll".to_owned(),
                "esc to dismiss".to_owned(),
            ],
            lines,
            scroll: 0,
        }
    }

    /// Diff preview lines for a permission whose request maps to a transcript
    /// tool call with a diff (C3-08): match by resource path against active items.
    fn permission_diff_lines(
        &self,
        screen: &PermissionScreen,
        width: usize,
    ) -> Option<Vec<Line<'static>>> {
        let active = self.conversation.snapshot.as_deref()?.active.as_ref()?;
        if Some(&active.key) != self.conversation.session.as_ref() {
            return None;
        }
        let resources: Vec<String> = screen
            .view
            .request
            .resources
            .iter()
            .map(|r| safe_text(r))
            .collect();
        for diff in active
            .items
            .iter()
            .rev()
            .flat_map(|item| item.diffs.iter().rev())
        {
            // Exact path equality, or a whole-path suffix in either
            // direction (an absolute resource vs a relative diff path).
            // A pathless diff never matches: guessing would preview
            // another action's diff as this request's.
            let path_matches = diff.path.as_ref().is_some_and(|p| {
                let p = p.as_str();
                resources.iter().any(|r| {
                    r == p
                        || r.strip_suffix(p)
                            .is_some_and(|prefix| prefix.ends_with('/'))
                        || p.strip_suffix(r.as_str())
                            .is_some_and(|prefix| prefix.ends_with('/'))
                })
            });
            if !path_matches {
                continue;
            }
            let gutter = if diff.numbered {
                diff.lines
                    .iter()
                    .filter_map(|l| l.new_line.or(l.old_line))
                    .max()
                    .map_or(0, |n| n.to_string().len())
            } else {
                0
            };
            let mut out = Vec::new();
            for line in &diff.lines {
                // DiffLine.text includes its diff prefix; strip it the way
                // the transcript painter does, so ---/+++ headers keep
                // their path instead of losing a character to "-- a/f".
                let text = permission_diff_text(line.kind, &line.text);
                let row = margarita_ui::diff_view::DiffRow {
                    kind: line.kind,
                    text,
                    old_line: line.old_line,
                    new_line: line.new_line,
                    word_ranges: &[],
                };
                out.extend(margarita_ui::diff_view::paint(&row, gutter, width.max(1)));
            }
            if !out.is_empty() {
                return Some(out);
            }
        }
        None
    }

    /// Background-work overlay body (C3-07): list or detail pane.
    fn jobs_overlay_lines(&self) -> super::overlay::LinesContent {
        use super::overlay::LinesContent;
        let running = self.conversation.jobs.running().len();
        let subtitle = format!("{running} running");
        let hints = vec![
            "↑/↓ to select".to_owned(),
            "enter to open".to_owned(),
            "x to stop".to_owned(),
            "esc to close".to_owned(),
        ];
        if self.conversation.jobs.detail_open() {
            if let Some(job) = self.conversation.jobs.selected_job() {
                let mut lines: Vec<Line<'static>> = Vec::new();
                let (glyph, style) = crate::jobs::status_glyph_and_style(&job.status);
                let title = safe_text(&self.conversation.jobs.title_of(job));
                lines.push(Line::from(vec![
                    Span::styled(format!("{glyph} "), style),
                    Span::styled(title, Style::default().fg(margarita_ui::theme::TEXT_STRONG)),
                ]));
                let detail_text = if job.kind == "shell" {
                    match &job.command {
                        Some(command) => format!("Command: {}", safe_text(command)),
                        None => safe_text(&crate::jobs::job_title(job)),
                    }
                } else {
                    safe_text(
                        job.description
                            .as_deref()
                            .unwrap_or(&crate::jobs::job_title(job)),
                    )
                };
                lines.push(Line::from(detail_text).fg(margarita_ui::theme::DIM));
                if job.kind == "shell" {
                    if let Some(record) = job
                        .shell_id
                        .as_deref()
                        .and_then(|id| self.conversation.jobs.shell_record(id))
                    {
                        let text = match record {
                            Ok(record) => format!(
                                "Server · {}{}",
                                crate::jobs::shell_status_word(record.status),
                                record
                                    .exit
                                    .map_or(String::new(), |exit| { format!(" · exit {exit}") })
                            ),
                            Err(reason) => format!("Server record unavailable · {reason}"),
                        };
                        lines.push(Line::from(text).fg(margarita_ui::theme::DIM));
                    }
                }
                lines.push(Line::from(""));
                if job.kind == "shell" {
                    // Exactly 12 rows: last 10 lines padded with blanks, offset by output_offset.
                    let tail = job
                        .shell_id
                        .as_deref()
                        .and_then(|id| self.conversation.jobs.shell_tail(id))
                        .map_or("", |o| o.tail.as_str());
                    let all = crate::jobs::shell_tail_lines(tail, usize::MAX);
                    let offset = self.conversation.jobs.output_offset();
                    let end = all.len().saturating_sub(offset);
                    let start = end.saturating_sub(10);
                    let mut shown: Vec<String> = all
                        .get(start..end)
                        .map_or_else(Vec::new, <[String]>::to_vec);
                    while shown.len() < 10 {
                        shown.push(String::new());
                    }
                    // pad top with blanks to exactly 12 rows incl. separators? spec: block of exactly 12 rows (pad blanks)
                    let mut block: Vec<Line<'static>> = shown.into_iter().map(Line::from).collect();
                    while block.len() < 12 {
                        block.push(Line::from(""));
                    }
                    lines.extend(block.into_iter().take(12));
                } else {
                    // Agent summary: elapsed/tokens from child summary when known.
                    let mut parts = vec![format!(
                        "Status: {}",
                        crate::jobs::status_label(&job.status)
                    )];
                    if let (Some(snap), Some(child_id)) =
                        (&self.conversation.snapshot, &job.child_session_id)
                    {
                        if let Ok(cid) = identity::SessionId::try_new(child_id.clone()) {
                            let key = identity::SessionKey::new(snap.server, cid);
                            if let Some(summary) = snap.sessions.iter().find(|s| s.key == key) {
                                if let Some(elapsed) =
                                    crate::jobs::elapsed_label(summary.busy_ms, snap.server_now_ms)
                                {
                                    parts.push(elapsed);
                                }
                                if summary.tokens.output > 0.0 {
                                    parts.push(format!(
                                        "↓ {} tokens",
                                        margarita_ui::throbber::compact_tokens(
                                            summary.tokens.output as u64
                                        )
                                    ));
                                }
                            }
                        }
                    }
                    lines.push(Line::from(parts.join(" · ")).fg(margarita_ui::theme::DIM));
                }
                return LinesContent {
                    title: "Background work".to_owned(),
                    subtitle: Some(subtitle),
                    hints: vec![
                        "↑/↓ to select".to_owned(),
                        "enter to open".to_owned(),
                        "x to stop".to_owned(),
                        "pgup/pgdn to scroll".to_owned(),
                        "esc to close".to_owned(),
                    ],
                    lines,
                    scroll: 0,
                };
            }
        }
        // List mode.
        let ordered = crate::jobs::ordered_jobs(self.conversation.jobs.jobs());
        let mut lines: Vec<Line<'static>> = Vec::new();
        if ordered.is_empty() {
            lines.push(Line::from(self.conversation.jobs.freshness_label()));
        }
        let label_width = ordered
            .iter()
            .map(|job| {
                2 + unicode_width::UnicodeWidthStr::width(crate::jobs::job_title(job).as_str())
            })
            .max()
            .unwrap_or(1);
        let selected_id = self.conversation.jobs.selected_job().map(|j| j.id.clone());
        for job in ordered.iter() {
            let (glyph, style) = crate::jobs::status_glyph_and_style(&job.status);
            let selected = selected_id.as_deref() == Some(job.id.as_str());
            let label = format!("{glyph} {}", safe_text(&crate::jobs::job_title(job)));
            let detail = format!(
                "{} · {}",
                crate::jobs::kind_word(&job.kind),
                crate::jobs::status_label(&job.status)
            );
            let mut line = margarita_ui::ui::list_row(
                &margarita_ui::ui::Row {
                    label: &label,
                    detail: &detail,
                    selected,
                    enabled: true,
                },
                label_width,
                200,
            );
            // Glyph colour: first glyph span after ❯/spaces prefix.
            if let Some(span) = line.spans.iter_mut().find(|sp| sp.content.contains(glyph)) {
                span.style = style;
            }
            lines.push(line);
        }
        LinesContent {
            title: "Background work".to_owned(),
            subtitle: Some(format!(
                "{subtitle} · {}{}",
                self.conversation.jobs.freshness_label(),
                self.conversation.jobs.inventory_label()
            )),
            hints,
            lines,
            scroll: self.conversation.jobs.selected_index(),
        }
    }

    /// Search/Export body: one composer line (C1-06).
    fn editor_overlay_lines(
        &self,
        width: u16,
        title: &str,
        editor: &Editor,
        hints: Vec<String>,
    ) -> super::overlay::LinesContent {
        use super::overlay::LinesContent;
        let text = editor.text().to_owned();
        // The painter insets the body by two columns each side, so wrap
        // at the width that will actually be painted, not a fixed 76.
        let body_width = usize::from(width.max(1)).saturating_sub(4).max(1);
        let layout = composer_lines(&text, editor.cursor(), body_width);
        let lines: Vec<Line<'static>> = layout.lines.into_iter().map(Line::from).collect();
        LinesContent {
            title: title.to_owned(),
            subtitle: None,
            hints,
            lines,
            scroll: 0,
        }
    }

    /// Status body lines (C1-06): key-value rows, MCP lines as today.
    fn status_lines(&self) -> Vec<Line<'static>> {
        let Some(snapshot) = &self.conversation.snapshot else {
            return Vec::new();
        };
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| Some(&summary.key) == self.conversation.session.as_ref())
        else {
            return Vec::new();
        };
        let model = summary.model.as_ref().map_or_else(
            || "Unknown".to_owned(),
            |model| {
                let variant = model
                    .variant
                    .as_ref()
                    .map_or(String::new(), |name| format!(" ({name})"));
                format!("{}/{}{variant}", model.provider_id, model.id)
            },
        );
        let mut rows: Vec<(String, String)> = vec![
            ("Session".to_owned(), safe_text(&summary.title)),
            ("Directory".to_owned(), safe_text(&summary.location)),
            ("Activity".to_owned(), format!("{:?}", summary.activity)),
            ("Model".to_owned(), safe_text(&model)),
            (
                "Agent".to_owned(),
                safe_text(summary.agent.as_deref().unwrap_or("Unknown")),
            ),
        ];
        if let Some(mode) = summary.permission_mode {
            rows.push(("Mode".to_owned(), mode.wire().to_owned()));
        }
        if summary.archived {
            rows.push(("Archived".to_owned(), "yes".to_owned()));
        }
        let children = snapshot.children_of(&summary.key);
        if !children.is_empty() {
            let running = children
                .iter()
                .filter(|child| child.activity.is_working())
                .count();
            let waiting = children
                .iter()
                .filter(|child| self.permissions.requests.needs_input_in_subtree(&child.key))
                .count();
            let mut parts = vec![format!("{} total", children.len())];
            if running > 0 {
                parts.push(format!("{running} running"));
            }
            if waiting > 0 {
                parts.push(format!("{waiting} need input"));
            }
            rows.push(("Children".to_owned(), parts.join(", ")));
        }
        if let Some(pending) = self
            .composer
            .pending_models
            .get(&summary.key)
            .or(summary.pending_model.as_ref())
        {
            rows.push((
                "Next turn".to_owned(),
                format!(
                    "{} (applies to your next message)",
                    safe_text(&crate::model_defaults::format_model(pending))
                ),
            ));
        }
        if let Some(pending) = summary
            .pending_agent
            .as_deref()
            .filter(|pending| summary.agent.as_deref() != Some(*pending))
        {
            rows.push((
                "Next agent".to_owned(),
                safe_text(&format!("{pending} (applies to your next message)")),
            ));
        }
        if let Some(mode) = summary.permission_mode {
            rows.push(("Permissions".to_owned(), mode.wire().to_owned()));
        } else if let Some(policy) = self
            .permissions
            .policy
            .as_ref()
            .filter(|policy| policy.session == summary.key)
        {
            let text = match &policy.result {
                Ok(policy) => policy_text(*policy),
                Err(reason) => format!("unavailable · {reason}"),
            };
            rows.push((
                "Approvals".to_owned(),
                safe_text(&format!("{text} · {}", policy.location)),
            ));
        }
        rows.extend(permission_rules_rows(
            &summary.key,
            self.permissions.rules.as_ref(),
        ));
        let key_width = rows
            .iter()
            .map(|(k, _)| unicode_width::UnicodeWidthStr::width(k.as_str()))
            .max()
            .unwrap_or(0)
            + 2;
        let mut lines: Vec<Line<'static>> = rows
            .iter()
            .map(|(k, v)| margarita_ui::ui::key_value(k, v, key_width))
            .collect();
        lines.push(Line::from(""));
        lines.push(
            Line::from("MCP servers")
                .fg(margarita_ui::theme::TEXT_STRONG)
                .add_modifier(ratatui::style::Modifier::BOLD),
        );
        lines.extend(self.status_mcp_lines(snapshot, &summary.key));
        if !snapshot.diagnostics.is_empty() {
            lines.push(Line::from(""));
            lines.push(
                Line::from("Diagnostics")
                    .fg(margarita_ui::theme::TEXT_STRONG)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            );
            for diag in snapshot.diagnostics.iter() {
                lines.push(margarita_ui::ui::key_value(
                    "Diagnostic",
                    &safe_text(&format!("{} · {}", diag.text, diag.at_ms)),
                    key_width,
                ));
            }
        }
        lines
    }

    /// The configured MCP inventory for one session's location, with each
    /// server's own connection state and the reported failure text.
    fn status_mcp_lines(
        &self,
        snapshot: &runtime::ServerSnapshot,
        session: &identity::SessionKey,
    ) -> Vec<Line<'static>> {
        let kv = |value: &str| margarita_ui::ui::key_value("MCP", value, 11);
        if let Some(reason) = snapshot
            .capabilities
            .state(harness_api::Feature::Mcp)
            .reason()
        {
            return vec![kv(&format!("unavailable · {reason}"))];
        }
        let Some(catalog) = snapshot.catalog_for(session) else {
            return vec![kv("not read for this location yet")];
        };
        match &catalog.mcp_servers.status {
            runtime::CatalogStatus::Unloaded => vec![kv("not read for this location yet")],
            runtime::CatalogStatus::Loading => vec![kv("reading…")],
            runtime::CatalogStatus::Failed { message } => {
                vec![kv(&format!("catalog failed · {message}"))]
            }
            runtime::CatalogStatus::Loaded => {
                let servers = &catalog.mcp_servers.items;
                if servers.is_empty() {
                    return vec![kv("none configured")];
                }
                let connected = servers
                    .iter()
                    .filter(|server| server.status.is_connected())
                    .count();
                let failed = servers
                    .iter()
                    .filter(|server| {
                        matches!(
                            server.status,
                            harness_api::McpStatus::Failed { .. }
                                | harness_api::McpStatus::NeedsAuth { .. }
                        )
                    })
                    .count();
                let mut lines = vec![kv(&format!(
                    "{} configured · {connected} connected{}",
                    servers.len(),
                    if failed > 0 {
                        format!(" · {failed} failed or needs auth")
                    } else {
                        String::new()
                    }
                ))];
                for server in servers.iter().filter(|server| {
                    matches!(
                        server.status,
                        harness_api::McpStatus::Failed { .. }
                            | harness_api::McpStatus::NeedsAuth { .. }
                    )
                }) {
                    let (state, reason) = match &server.status {
                        harness_api::McpStatus::Failed { error } => ("failed", error),
                        harness_api::McpStatus::NeedsAuth { error } => ("needs auth", error),
                        _ => continue,
                    };
                    lines.push(margarita_ui::ui::key_value(
                        "",
                        &safe_text(&format!("{} · {state} · {}", server.name, reason)),
                        11,
                    ));
                }
                lines
            }
        }
    }

    /// Agent-list rows the conversation layout gives for `frame`: the
    /// footer and the layout both take this value, so neither reserves
    /// rows the other does not. Found by asking the layout itself, from
    /// the largest wanted count down, so the layout's own shrink never
    /// disagrees with the footer.
    fn agent_allotment(
        &self,
        frame: Rect,
        agent_count: usize,
        measure: &ConversationMeasure,
    ) -> u16 {
        let wanted = agent_rows_wanted(agent_count, frame.height);
        let body_width = self.conversation_body_width(frame);
        for agents in (0..=wanted).rev() {
            let body_height = frame.height.saturating_sub(agents.saturating_add(1));
            let composer_rows = measure.composer.lines.len().min(usize::from(u16::MAX)) as u16;
            let notice_row = self.notice_height_on(body_height) || measure.has_notice;
            let areas = super::layout::conversation_layout(
                Rect::new(
                    frame.x,
                    frame.y,
                    body_width,
                    body_height.saturating_add(1).saturating_add(agents),
                ),
                &super::layout::ScreenFacts {
                    composer_rows,
                    notice_row,
                    agent_rows: agents,
                    overlay_rows: None,
                },
            );
            if areas.agents.height == agents {
                return agents;
            }
        }
        0
    }

    /// Width the conversation keeps beside the changes panel; the
    /// panel's split is the same one `render_session` paints.
    fn conversation_body_width(&self, frame: Rect) -> u16 {
        if self.changes.open && frame.width >= 112 {
            frame.width.saturating_sub((frame.width / 3).max(36))
        } else {
            frame.width
        }
    }

    /// Reads everything the conversation paint and its layout measure
    /// from app state, once per frame, at the width the conversation
    /// paints in. Overlay-open frames skip the queue and goal prep: the
    /// layout ignores those facts and the composer they feed is not
    /// painted.
    fn measure_conversation(&self, width: u16, overlay_open: bool) -> ConversationMeasure {
        let draft = self
            .conversation
            .session
            .as_ref()
            .and_then(|session| self.composer.drafts.get(session));
        let draft_text = draft.map_or("", |draft| draft.editor.text());
        let cursor = draft.map_or(0, |draft| draft.editor.cursor());
        let composer = composer_lines(
            draft_text,
            cursor,
            usize::from(width.saturating_sub(2).max(1)),
        );
        let goal_badge = if overlay_open {
            None
        } else {
            self.goal_badge()
        };
        let has_notice = !overlay_open && (self.has_notice() || goal_badge.is_some());
        let (queued, queued_lines, queued_count) = if overlay_open {
            (None, Vec::new(), 0)
        } else {
            let queued = self.queued_projection();
            let queued_lines = queued_lines(queued.as_ref());
            let queued_count = queued.as_ref().map_or(0, QueueProjection::pending_count);
            (queued, queued_lines, queued_count)
        };
        ConversationMeasure {
            composer,
            draft_text: draft_text.to_owned(),
            queued,
            queued_lines,
            queued_count,
            goal_badge,
            has_notice,
        }
    }

    /// The notice row's height rule: on from 8 body rows, off only at 6
    /// or fewer, so a height that oscillates across 8 keeps the row.
    fn notice_height_on(&self, body_height: u16) -> bool {
        super::layout::hysteresis(
            body_height,
            if self.screen.layout_state.notice_shown {
                Latch::On
            } else {
                Latch::Off
            },
            8,
            6,
        )
    }

    fn render_session(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        agents: u16,
        measure: ConversationMeasure,
        agent_rows: &[AgentRowData],
        overlay_rows: Option<u16>,
    ) {
        // Panel beside the conversation: on from 112 columns, off only
        // below 108 (4 columns past the threshold).
        let wide = self.changes.open
            && super::layout::hysteresis(
                area.width,
                if self.screen.layout_state.changes_shown {
                    Latch::On
                } else {
                    Latch::Off
                },
                112,
                107,
            );
        self.screen.layout_state.changes_shown = wide;
        if !self.changes.open {
            self.render_conversation(frame, area, agents, measure, agent_rows, overlay_rows);
        } else if wide {
            let [conversation, changes] = Layout::horizontal([
                Constraint::Min(72),
                Constraint::Length((area.width / 3).max(36)),
            ])
            .areas(area);
            self.render_conversation(
                frame,
                conversation,
                agents,
                measure,
                agent_rows,
                overlay_rows,
            );
            self.changes.panel.render(frame, changes);
        } else {
            self.conversation.transcript_area = Rect::default();
            self.changes.focused = true;
            self.changes.panel.render(frame, area);
        }
    }

    fn render_conversation(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        agents: u16,
        measure: ConversationMeasure,
        agent_rows: &[AgentRowData],
        overlay_rows: Option<u16>,
    ) {
        let activity = self.activity_facts_with(agent_rows);
        // Transcript content is inset one column on each side.
        let header = self.welcome_lines(usize::from(area.width.saturating_sub(2)));
        let overlay_open = overlay_rows.is_some();
        self.screen.frame_goal_badge = Some(measure.goal_badge.clone());
        if !overlay_open {
            self.screen.frame_queued = measure.queued.clone();
        }
        let ConversationMeasure {
            composer:
                ComposerLayout {
                    lines,
                    row_starts,
                    cursor_row,
                    cursor_column: cursor_col,
                },
            draft_text,
            queued_lines,
            queued_count,
            has_notice,
            ..
        } = measure;
        // Overlay-open frames skip the completion prep too: the layout's
        // overlay branch ignores those facts and the composer they feed
        // is not painted.
        let completions = if overlay_open {
            Vec::new()
        } else {
            self.composer.completion_items(&self.conversation)
        };
        let completion_rows = completions.len().min(crate::completion::VISIBLE) as u16;
        // C1-04: one pure layout. `render_base` owns the footer row below
        // `area`, so the layout sees the full conversation height (area
        // plus that footer row); its footer rect is painted by
        // `render_base`, everything else is painted here. The B18 notice
        // rule is evaluated on the body height, exactly as before.
        let layout_area = Rect::new(
            area.x,
            area.y,
            area.width,
            area.height.saturating_add(1).saturating_add(agents),
        );
        let areas = super::layout::conversation_layout(
            layout_area,
            &super::layout::ScreenFacts {
                composer_rows: lines.len().min(u16::MAX as usize) as u16,
                notice_row: self.notice_height_on(area.height) || has_notice,
                agent_rows: agents,
                // C1-05: when an overlay is open (height computed in
                // `render` before this paint) the base route only
                // paints the transcript into the shrunken rect.
                overlay_rows,
            },
        );
        // Record what this frame showed for the next frame's thresholds.
        self.screen.layout_state.notice_shown = self.notice_height_on(area.height);
        let document = areas.transcript;
        let notice = areas.notice;
        let composer = areas.composer;
        // The command list opens upward from the prompt, over the
        // transcript's last rows, so nothing below it moves.
        let completion_rows = completion_rows.min(composer.y.saturating_sub(area.y));
        let completion_area = Rect::new(
            composer.x,
            composer.y.saturating_sub(completion_rows),
            composer.width,
            completion_rows,
        );
        let content = Rect::new(
            document.x.saturating_add(1),
            document.y,
            document.width.saturating_sub(2),
            document.height,
        );
        let transcript = content;
        // A retained history failure owns the transcript's first row
        // for as long as the snapshot carries it. Ctrl+Page Up, the
        // existing older-history key, retries the tail load below.
        let transcript = match self.conversation.session_history_error() {
            Some(error) if transcript.height > 2 => {
                let text = margarita_ui::ui::truncate_end(
                    &format!(
                        "History failed to load · {} · Ctrl+Page Up to retry",
                        safe_text(&error)
                    ),
                    usize::from(transcript.width),
                );
                frame.render_widget(
                    Line::from(text).fg(margarita_ui::theme::WARNING),
                    Rect::new(transcript.x, transcript.y, transcript.width, 1),
                );
                Rect::new(
                    transcript.x,
                    transcript.y + 1,
                    transcript.width,
                    transcript.height - 1,
                )
            }
            _ => transcript,
        };
        self.conversation.transcript.set_header(header);
        self.conversation.transcript_area = transcript;
        self.conversation.transcript.set_activity(activity);
        // The in-flight turn's ephemeral surface (streamed text, tool
        // tails, task lines, command output), from the open
        // conversation's snapshot live state. It paints transiently
        // after the canonical tail and clears when the snapshot drops
        // it at turn end; it never becomes a transcript row.
        self.conversation.transcript.set_live(self.live_state());
        // Prompts waiting for this turn close the transcript, above the
        // throbber: that is where they will land once they are sent.
        self.conversation.transcript.set_queued(queued_lines);
        self.conversation.transcript.render(frame, transcript);
        if overlay_open {
            // The overlay owns the bottom rows: the transcript above
            // it is already painted (via the shrunken rect) and the
            // pane paints below in `render`. Composer/footer hidden,
            // and the notice rect is zero-height, so this returns
            // without goal-badge prep.
            self.render_notice(frame, notice, !agent_rows.is_empty());
            return;
        }
        self.render_notice(frame, notice, !agent_rows.is_empty());
        if !completion_area.is_empty() {
            frame.render_widget(ratatui::widgets::Clear, completion_area);
            self.render_completion(frame, completion_area, &completions);
        }

        let bash_mode = draft_text.starts_with('!');
        let title = self
            .conversation
            .summary()
            .map(|summary| summary.title.clone());
        let inner = prompt_box(frame, composer, title.as_deref(), Some(bash_mode));
        if inner.is_empty() {
            return;
        }
        let turn_running = matches!(
            self.session_activity(),
            Some(SessionActivity::Busy | SessionActivity::Retry { .. })
        );
        let indicator = if bash_mode {
            Span::styled("!", Style::default().fg(margarita_ui::theme::SHELL))
        } else if turn_running {
            Span::styled(
                "❯",
                Style::default()
                    .fg(margarita_ui::theme::DIM)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            )
        } else {
            Span::styled(
                "❯",
                Style::default()
                    .fg(margarita_ui::theme::TEXT)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            )
        };
        frame.render_widget(Line::from(indicator), inner);
        let input = Rect::new(
            inner.x.saturating_add(2),
            inner.y,
            inner.width.saturating_sub(2),
            inner.height,
        );
        if input.is_empty() {
            return;
        }
        self.composer.composer_width = usize::from(input.width);
        let offset = cursor_row.saturating_sub(usize::from(input.height.saturating_sub(1)));
        if draft_text.is_empty() {
            let attachments: Vec<&str> = self
                .conversation
                .session
                .as_ref()
                .and_then(|session| self.composer.drafts.get(session))
                .map(|draft| draft.attachments.iter().map(|file| file.name()).collect())
                .unwrap_or_default();
            if let Some(hint) = empty_draft_hint(&attachments, queued_count) {
                frame.render_widget(Line::from(hint).fg(margarita_ui::theme::DIM), input);
            }
        } else {
            // Own the draft text first: the cached command list
            // needs `&mut self`, which cannot overlap the borrow of
            // `self.composer.drafts` behind `draft_text`.
            let draft_owned = draft_text.to_owned();
            let highlight_ranges =
                composer_highlight_ranges(&draft_owned, self.known_slash_commands());
            let mut visible = Vec::new();
            for (row_index, line) in lines
                .into_iter()
                .enumerate()
                .skip(offset)
                .take(usize::from(input.height))
            {
                let start = row_starts.get(row_index).copied().unwrap_or(0);
                visible.push(highlighted_line(&line, start, &highlight_ranges));
            }
            frame.render_widget(Paragraph::new(visible), input);
            // C3-05 argument hint: draft exactly "/name " for a local command.
            if let Some(hint) = slash_argument_hint(&draft_owned) {
                if let Some(at) = cursor_pos(input, cursor_col, cursor_row.saturating_sub(offset)) {
                    let remaining = input.x.saturating_add(input.width).saturating_sub(at.x);
                    frame.render_widget(
                        Line::from(hint).fg(margarita_ui::theme::DIM),
                        Rect::new(at.x, at.y, remaining, 1),
                    );
                }
            }
        }
        if !self.changes.focused {
            self.composer.soft_cursor =
                cursor_pos(input, cursor_col, cursor_row.saturating_sub(offset));
        }
    }

    /// Admitted but not yet delivered prompts for the open session, oldest
    /// first, from whichever authority publishes the queue.
    fn queued_projection(&self) -> Option<QueueProjection> {
        let session = self.conversation.session.as_ref()?;
        let snapshot = self.conversation.snapshot.as_deref()?;
        let projection = QueueProjection::for_session(snapshot, session)?;
        // The conversation preview and the footer count follow the same
        // rule as the queue panel: no inbox feature, no queue shown.
        Self::queue_shown(snapshot, &projection).then_some(projection)
    }

    fn has_notice(&self) -> bool {
        !self.notice.is_empty()
            || self.dispatches.creating()
            || self.persistence.opening.is_some()
            || self.conversation.parent.is_some()
    }

    /// Facts for the waiting slot when root is idle but children run (C3-04).
    #[cfg(test)]
    pub(super) fn waiting_children_facts(&self) -> Option<margarita_ui::throbber::Facts> {
        let rows = agent_rows(&self.conversation);
        self.waiting_children_facts_with(&rows)
    }

    fn waiting_children_facts_with(
        &self,
        rows: &[AgentRowData],
    ) -> Option<margarita_ui::throbber::Facts> {
        let child_count = rows
            .iter()
            .filter(|r| matches!(r, AgentRowData::Child { .. }))
            .count();
        if child_count == 0 {
            return None;
        }
        // Earliest child busy start on the server clock, for elapsed/meta.
        let started = rows
            .iter()
            .filter_map(|r| match r {
                AgentRowData::Child { child_key, .. } => self
                    .conversation
                    .snapshot
                    .as_deref()
                    .and_then(|snap| snap.sessions.iter().find(|s| &s.key == child_key))
                    .and_then(|s| s.busy_ms),
                _ => None,
            })
            .fold(None::<u128>, |acc, busy| {
                let ms = busy.max(0.0) as u128;
                Some(acc.map_or(ms, |a: u128| a.min(ms)))
            })
            .unwrap_or_else(margarita_ui::throbber::now_ms);
        Some(margarita_ui::throbber::Facts {
            phase: margarita_ui::throbber::Phase::Running,
            started_at_ms: started,
            completed_label: None,
            output_tokens: None,
            activity: None,
            seed: started as u64 ^ 0xC3_04,
            reduced_motion: self.activity.reduced_motion,
            ascii: false,
            tone: margarita_ui::throbber::Tone::Accent,
            label_override: Some(if child_count == 1 {
                "Waiting for 1 background agent to finish…".to_owned()
            } else {
                format!("Waiting for {child_count} background agents to finish…")
            }),
            stall: 0,
        })
    }

    #[cfg(test)]
    pub(super) fn activity_facts(&mut self) -> Option<margarita_ui::throbber::Facts> {
        let rows = agent_rows(&self.conversation);
        self.activity_facts_with(&rows)
    }

    fn activity_facts_with(
        &mut self,
        agent_rows: &[AgentRowData],
    ) -> Option<margarita_ui::throbber::Facts> {
        if self
            .permissions
            .requests
            .needs_input(self.conversation.session.as_ref())
        {
            return None;
        }
        let busy = matches!(
            self.session_activity(),
            Some(SessionActivity::Busy | SessionActivity::Retry { .. })
        );
        if !busy && !self.compacting_now() {
            // C3-04 waiting line slot: root idle but children run -> keep the
            // orbit alive in the live-turn slot. Exact "Waiting for N..."
            // wording rides throbber::Facts.label_override.
            if let Some(waiting) = self.waiting_children_facts_with(agent_rows) {
                return Some(waiting);
            }
            // Brief idle between agent steps keeps the same throbber row
            // (same start and seed) until the grace period expires, so the
            // transcript does not jump.
            let within_grace = self
                .activity
                .idle_since
                .is_some_and(|since| since.elapsed() <= super::TURN_IDLE_GRACE)
                && self.activity.started.is_some();
            if !within_grace {
                if self.activity.done_line.is_none() && self.activity.started.is_some() {
                    self.activity.done_line = self.make_done_line();
                }
                return self.activity.done_line.clone();
            }
        }
        let instant = *self
            .activity
            .started
            .get_or_insert_with(std::time::Instant::now);
        let started = match self.activity.clock {
            Some((at, started)) if at == instant => started,
            _ => {
                let started = self.turn_started_ms(instant);
                self.activity.clock = Some((instant, started));
                started
            }
        };
        let activity = self
            .conversation
            .session
            .as_ref()
            .zip(self.conversation.snapshot.as_ref()?.active.as_ref())
            .filter(|(session, active)| *session == &active.key)
            .and_then(|(_, active)| running_activity(&active.items));
        let activity = self.activity.steady_activity(activity);
        let output_tokens = self
            .conversation
            .session
            .as_ref()
            .zip(self.conversation.snapshot.as_deref())
            .filter(|(session, snap)| {
                snap.active
                    .as_ref()
                    .is_some_and(|active| &active.key == *session)
            })
            .and_then(|(_, snap)| snap.active.as_ref())
            .and_then(|active| active.usage.current_turn)
            .map(|turn| turn.output_tokens.round().max(0.0) as u64);
        let stall = self.activity.stall_now();
        let (label_override, tone) = self.throbber_owned_text();
        Some(margarita_ui::throbber::Facts {
            phase: margarita_ui::throbber::Phase::Running,
            started_at_ms: started,
            completed_label: None,
            output_tokens,
            activity,
            seed: started as u64,
            reduced_motion: self.activity.reduced_motion,
            ascii: false,
            label_override,
            tone,
            stall,
        })
    }

    /// Whether the open session is compacting now (requested or running). A
    /// compaction brings the throbber up even when the session is not busy.
    fn compacting_now(&self) -> bool {
        let snapshot = self.conversation.snapshot.as_deref();
        self.conversation
            .session
            .as_ref()
            .and_then(|session| super::compaction::phase(snapshot, session))
            .is_some_and(|phase| {
                matches!(
                    phase,
                    runtime::CompactionPhase::Requested | runtime::CompactionPhase::Running
                )
            })
    }

    /// The throbber's action text and colour when the server reports a
    /// compaction or an error (M7). A compaction wins: its text and blue replace
    /// the verb and the accent. Otherwise the snapshot's last error shows in red.
    /// Both are the throbber's wording only, never a transcript row.
    fn throbber_owned_text(&self) -> (Option<String>, margarita_ui::throbber::Tone) {
        use margarita_ui::throbber::Tone;
        let snapshot = self.conversation.snapshot.as_deref();
        let compaction = self
            .conversation
            .session
            .as_ref()
            .and_then(|session| super::compaction::phase(snapshot, session));
        if let Some(phase) = compaction.filter(|phase| {
            matches!(
                phase,
                runtime::CompactionPhase::Requested | runtime::CompactionPhase::Running
            )
        }) {
            return (super::compaction::notice(phase), Tone::Compaction);
        }
        match snapshot
            .and_then(|snapshot| snapshot.last_error.clone())
            .or_else(|| self.conversation.turn_error())
        {
            Some(error) => (Some(error), Tone::Error),
            None => (None, Tone::Accent),
        }
    }

    /// The open session's goal badge, painted on the row above the prompt.
    fn goal_badge(&self) -> Option<(String, bool)> {
        let snapshot = self.conversation.snapshot.as_ref()?;
        let active = snapshot.active.as_ref()?;
        if Some(&active.key) != self.conversation.session.as_ref() {
            return None;
        }
        let advertised = snapshot.catalog_for(&active.key).is_some_and(|catalog| {
            catalog
                .commands
                .items
                .iter()
                .any(|command| command.name == "goal")
        });
        let active = crate::goal::badge_active(&snapshot.goal);
        crate::goal::badge(
            &snapshot.goal,
            if advertised {
                Advertised::Advertised
            } else {
                Advertised::Hidden
            },
            if snapshot.status == runtime::ConnectionStatus::Ready {
                Connection::Connected
            } else {
                Connection::Disconnected
            },
        )
        .map(|text| (text, active))
    }

    /// Whether running child rows exist (C3-04 list; C3-03 viewing-notice rule).
    pub(super) fn agent_list_visible(&self) -> bool {
        agent_rows_preview(&self.conversation).is_some()
    }

    /// The open session, while the row above the prompt may say that it waits
    /// for the reader: no dialog covers the conversation.
    pub(super) fn waiting_session(&self) -> Option<&identity::SessionKey> {
        let visible =
            self.screen.overlay_base.is_none() && matches!(self.screen.route, Route::Conversation);
        self.conversation.session.as_ref().filter(|_| visible)
    }

    /// The row above the prompt: the current notice on the left, toned like
    /// the reference (errors red, everything else dim), and the goal badge
    /// on the right.
    fn render_notice(&self, frame: &mut Frame<'_>, area: Rect, agent_list_visible: bool) {
        if area.is_empty() {
            // Nothing paints here (e.g. under an open overlay), so
            // skip the goal-badge and notice prep entirely.
            return;
        }
        // `agent_list_visible` comes from the caller: the
        // conversation passes the once-per-frame agent rows, the
        // overview its preview check.
        let viewing = self
            .conversation
            .parent
            .as_ref()
            .filter(|_| !agent_list_visible)
            .map(|_| ())
            .map(|_| {
                let title = self
                    .conversation
                    .summary()
                    .map_or_else(|| "subagent".to_owned(), |summary| summary.title.clone());
                let escape = "esc return";
                format!("Viewing {title} · {escape}")
            });
        let waiting = self
            .waiting_session()
            .and_then(|session| {
                let requests = &self.permissions.requests;
                requests.waiting_line(session, std::time::Instant::now())
            })
            .filter(|_| self.notice.is_empty());
        let notice: &str = if let Some(waiting) = &waiting {
            waiting
        } else if !self.notice.is_empty() {
            &self.notice.text
        } else if self.persistence.opening.is_some() {
            "Opening session…"
        } else if self.dispatches.creating() {
            "Creating session…"
        } else if let Some(viewing) = &viewing {
            viewing
        } else {
            ""
        };
        let tone = if self.notice.tone == super::Tone::Error {
            margarita_ui::theme::ERROR
        } else if waiting.is_some() {
            margarita_ui::theme::WARNING
        } else {
            margarita_ui::theme::DIM
        };
        let inset = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        let badge = if matches!(self.screen.route, Route::Conversation) {
            match &self.screen.frame_goal_badge {
                Some(badge) => badge.clone(),
                None => self.goal_badge(),
            }
        } else {
            None
        };
        let notice_text = safe_text(notice);
        let badge_width = badge.as_ref().map_or(0, |(text, _)| text.width());
        let notice_width = usize::from(inset.width);
        let allowed = notice_width.saturating_sub(badge_width);
        let notice_text = margarita_ui::ui::truncate_end(&notice_text, allowed);
        frame.render_widget(Line::from(notice_text).fg(tone), inset);
        if let Some((badge_text, active)) = badge {
            let colour = if active {
                margarita_ui::theme::GOAL
            } else {
                margarita_ui::theme::DIM
            };
            frame.render_widget(Line::from(badge_text).fg(colour).right_aligned(), inset);
        }
    }
}

/// The newest genuinely running tool of the active turn, classified by the
/// real upstream name. A finished child never drives the live indicator.
#[must_use]
fn running_activity(
    items: &projection::TranscriptRows,
) -> Option<margarita_ui::throbber::Activity> {
    use projection::ItemStatus;
    use projection::ToolCategory;

    for item in items.iter().rev() {
        for child in item.children.iter().rev() {
            if child.status != ItemStatus::Running {
                continue;
            }
            return Some(match ToolCategory::from(child.kind) {
                ToolCategory::Read => margarita_ui::throbber::Activity::Read,
                ToolCategory::Search => margarita_ui::throbber::Activity::Search,
                ToolCategory::Edit => margarita_ui::throbber::Activity::Edit,
                ToolCategory::Shell => margarita_ui::throbber::Activity::Shell,
                ToolCategory::Code => margarita_ui::throbber::Activity::Code,
                ToolCategory::Web => margarita_ui::throbber::Activity::Web,
                ToolCategory::Delegate => margarita_ui::throbber::Activity::Delegate,
                ToolCategory::Other => margarita_ui::throbber::Activity::Other,
            });
        }
    }
    None
}

/// Reference `queued-preview.tsx`: at most this many queued prompts show.
const QUEUED_SHOWN: usize = 3;

/// Reference `queued-preview.tsx` and its `transcript.queued` strings. The
/// oldest prompts show oldest first; one already steering is marked `⤷` and
/// dimmed. The next prompt still queued carries the F6 hint, and when it is
/// past the shown rows the overflow line carries it instead.
fn queued_lines(queue: Option<&QueueProjection>) -> Vec<Line<'static>> {
    let Some(queue) = queue else {
        return Vec::new();
    };
    // A steering prompt has been dispatched, so it is not pending:
    // it does not count and does not take the opening selection.
    // The preview still shows it in flight, marked with the
    // steering row, until the server settles it.
    let entries: Vec<&QueueEntry> = queue
        .entries
        .iter()
        .filter(|entry| entry.pending || entry.state == "steering")
        .collect();
    let hinted = entries.iter().position(|entry| entry.dispatchable);
    let shown = entries.len().min(QUEUED_SHOWN);
    let mut lines = Vec::new();
    for (index, entry) in entries[..shown].iter().enumerate() {
        let text = safe_text(&entry.text.replace(['\n', '\r'], " "));
        let (marker, fg) =
            if entry.state.starts_with("failed") || entry.state.starts_with("unknown") {
                (" ! ", margarita_ui::theme::DIM)
            } else if entry.state == "steering" {
                (" ⤷ ", margarita_ui::theme::DIM)
            } else {
                (" ❯ ", margarita_ui::theme::USER_FG)
            };
        lines.push(
            Line::from(vec![
                Span::from(marker).fg(margarita_ui::theme::DIM),
                Span::from(text).fg(fg),
            ])
            .bg(margarita_ui::theme::PILL_BG),
        );
        if hinted == Some(index) {
            let hint = if queue.paused.is_some() {
                "  └ Queued · S to resume"
            } else {
                "  └ Queued · F6 to steer now"
            };
            lines.push(Line::from(hint).fg(margarita_ui::theme::DIM));
        }
    }
    let overflow = entries.len() - shown;
    if overflow > 0 {
        let next = if hinted.is_some_and(|index| index >= shown) {
            if queue.paused.is_some() {
                " · S to resume"
            } else {
                " · F6 to steer the next now"
            }
        } else {
            ""
        };
        lines.push(
            Line::from(format!("  └ … and {overflow} more queued{next}"))
                .fg(margarita_ui::theme::DIM),
        );
    }
    lines
}

/// One completion row via ui::list_row semantics with matched-range bold (C3-05).
fn completion_row(
    item: &crate::completion::Item,
    label_width: usize,
    width: usize,
    selected: bool,
) -> Line<'static> {
    let label_style_base = if selected {
        Style::default()
            .fg(margarita_ui::theme::SELECTION)
            .add_modifier(ratatui::style::Modifier::BOLD)
    } else {
        Style::default().fg(margarita_ui::theme::TEXT)
    };
    let label_spans = styled_with_match(&item.label, item.label_match.clone(), label_style_base);
    let label_cells = label_spans
        .iter()
        .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
        .sum::<usize>();
    let mut spans = vec![Span::styled(
        if selected {
            "❯ ".to_owned()
        } else {
            "  ".to_owned()
        },
        label_style_base,
    )];
    spans.extend(label_spans);
    if label_cells < label_width {
        spans.push(Span::styled(
            " ".repeat(label_width - label_cells),
            label_style_base,
        ));
    }
    if !item.detail.is_empty() {
        spans.push(Span::raw("   "));
        spans.extend(styled_with_match(
            &item.detail,
            item.detail_match.clone(),
            Style::default().fg(margarita_ui::theme::DIM),
        ));
    }
    Line::from(clip_completion_spans(spans, width))
}

fn styled_with_match(
    text: &str,
    range_: Option<std::ops::Range<usize>>,
    base: Style,
) -> Vec<Span<'static>> {
    let Some(range) = range_.filter(|r| r.start < r.end && r.end <= text.len()) else {
        return vec![Span::styled(text.to_owned(), base)];
    };
    let mut out = Vec::new();
    if range.start > 0 {
        if let Some(slice) = text.get(..range.start) {
            out.push(Span::styled(slice.to_owned(), base));
        }
    }
    if let Some(slice) = text.get(range.clone()) {
        out.push(Span::styled(
            slice.to_owned(),
            base.add_modifier(ratatui::style::Modifier::BOLD),
        ));
    }
    if range.end < text.len() {
        if let Some(slice) = text.get(range.end..) {
            out.push(Span::styled(slice.to_owned(), base));
        }
    }
    if out.is_empty() {
        out.push(Span::styled(text.to_owned(), base));
    }
    out
}

/// The painter text for one permission-preview diff line: headers lose
/// their `--- `/`+++ ` prefix, add/remove lines lose the marker and one
/// following space, context lines lose their leading space. Mirrors the
/// transcript diff painter so `--- a/f` never becomes `-- a/f`.
fn permission_diff_text(kind: projection::DiffLineKind, text: &str) -> &str {
    match kind {
        projection::DiffLineKind::Header => text
            .strip_prefix("--- ")
            .or_else(|| text.strip_prefix("+++ "))
            .or_else(|| text.strip_prefix("---"))
            .or_else(|| text.strip_prefix("+++"))
            .unwrap_or(text),
        projection::DiffLineKind::Add | projection::DiffLineKind::Remove => text
            .strip_prefix(['+', '-'])
            .map_or(text, |rest| rest.strip_prefix(' ').unwrap_or(rest)),
        projection::DiffLineKind::Context => text.strip_prefix(' ').unwrap_or(text),
    }
}

fn clip_completion_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for span in spans {
        if used >= width {
            break;
        }
        let mut text = String::new();
        for grapheme in
            unicode_segmentation::UnicodeSegmentation::graphemes(span.content.as_ref(), true)
        {
            let w = unicode_width::UnicodeWidthStr::width(grapheme);
            if used + w > width {
                break;
            }
            used += w;
            text.push_str(grapheme);
        }
        if !text.is_empty() {
            out.push(Span::styled(text, span.style));
        }
    }
    out
}

/// Help body columns (C3-09): three columns at widths 24/35/rest filling
/// column-major from B17 rows; below 80 cols two columns (label, description).
/// Total width here is overlay body width (frame width - 4 inset by caller via `width` param = frame width).
fn help_lines(rows: &[(String, String)], frame_width: u16) -> Vec<Line<'static>> {
    let body_width = usize::from(frame_width).saturating_sub(4);
    if frame_width < 80 {
        let label_width = rows
            .iter()
            .map(|(l, _)| unicode_width::UnicodeWidthStr::width(l.as_str()))
            .max()
            .unwrap_or(0);
        return rows
            .iter()
            .map(|(label, desc)| {
                Line::from(vec![
                    Span::styled(
                        format!("{label:<label_width$}   "),
                        Style::default().fg(margarita_ui::theme::TEXT),
                    ),
                    Span::styled(desc.clone(), Style::default().fg(margarita_ui::theme::DIM)),
                ])
            })
            .collect();
    }
    let cols = 3usize;
    let col_widths = [24usize, 35usize, body_width.saturating_sub(24 + 35)];
    let per_col = rows.len().div_ceil(cols).max(1);
    let mut lines = Vec::new();
    for r in 0..per_col {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (c, &w) in col_widths.iter().enumerate() {
            let idx = c * per_col + r;
            let Some((label, desc)) = rows.get(idx) else {
                continue;
            };
            let cell = format!("{label} {desc}");
            let clipped = margarita_ui::ui::truncate_end(&cell, w);
            let pad = w.saturating_sub(unicode_width::UnicodeWidthStr::width(clipped.as_str()));
            spans.push(Span::styled(
                clipped,
                Style::default().fg(margarita_ui::theme::TEXT),
            ));
            if c + 1 < cols {
                spans.push(Span::raw(" ".repeat(pad)));
            }
        }
        lines.push(Line::from(spans));
    }
    lines
}

/// The dim hint for an empty composer: the pending attachments, then
/// the queued-message reminder. `None` when there is nothing to say.
fn empty_draft_hint(attachments: &[&str], queued: usize) -> Option<String> {
    let mut parts = Vec::new();
    match attachments {
        [] => {}
        [one] => parts.push(format!("1 attachment: {one}")),
        many => {
            let shown: Vec<&str> = many.iter().take(3).copied().collect();
            let ellipsis = if many.len() > shown.len() { "…" } else { "" };
            parts.push(format!(
                "{} attachments: {}{ellipsis}",
                many.len(),
                shown.join(", ")
            ));
        }
    }
    if queued > 0 {
        parts.push("press ↑ to edit queued messages".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The cursor cell for a wrapped composer position inside `input`:
/// column/row clamped to the rect and added with `checked_add`, so
/// an out-of-range position lands on the last cell instead of
/// wrapping past the edge. `None` only for an empty rect (or an
/// origin the addition cannot represent).
fn cursor_pos(input: Rect, column: usize, row: usize) -> Option<ratatui::layout::Position> {
    if input.is_empty() {
        return None;
    }
    let dx = u16::try_from(column)
        .unwrap_or(u16::MAX)
        .min(input.width.saturating_sub(1));
    let dy = u16::try_from(row)
        .unwrap_or(u16::MAX)
        .min(input.height.saturating_sub(1));
    Some(ratatui::layout::Position::from((
        input.x.checked_add(dx)?,
        input.y.checked_add(dy)?,
    )))
}

fn prompt_box(frame: &mut Frame<'_>, area: Rect, title: Option<&str>, bash: Option<bool>) -> Rect {
    if area.is_empty() {
        return Rect::default();
    }
    let rule_color = if bash == Some(true) {
        margarita_ui::theme::SHELL
    } else {
        margarita_ui::theme::SUBTLE
    };
    // Top rule, with the session title cut into its right end (C3-01).
    frame.render_widget(
        margarita_ui::ui::rule(area.width, '─', rule_color),
        Rect::new(area.x, area.y, area.width, 1),
    );
    if let Some(title) = title {
        if area.width >= 30 {
            let text = format!(
                " {} ",
                margarita_ui::ui::truncate_end(&safe_text(title), usize::from(area.width / 2))
            );
            let title_cells = u32::try_from(text.width()).unwrap_or(u32::MAX) as u16;
            let x = area.x + area.width.saturating_sub(2).saturating_sub(title_cells);
            let rect = Rect::new(x, area.y, title_cells, 1);
            frame.render_widget(
                Line::from(Span::styled(
                    text,
                    Style::default().fg(margarita_ui::theme::DIM),
                )),
                rect,
            );
        }
    }
    let inner = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(2),
    );
    if area.height >= 2 {
        frame.render_widget(
            margarita_ui::ui::rule(area.width, '─', rule_color),
            Rect::new(area.x, area.y + area.height - 1, area.width, 1),
        );
    }
    inner
}

/// Argument hint for a draft that is exactly `/name ` (C3-05).
fn slash_argument_hint(text: &str) -> Option<&'static str> {
    let name = text.strip_prefix('/')?;
    let name = name.strip_suffix(' ')?;
    if name.contains(char::is_whitespace) {
        return None;
    }
    // `/compact` and `/diff` take arguments the shared local grammar
    // refuses, so their hints live with the frontend forms that accept
    // them (`local_extension`); `/attach` is a frontend command too.
    match name {
        "compact" => Some("[--from <seq>] [--to <seq>] [focus]"),
        "diff" => Some("[turn|working|all]"),
        "attach" => Some("<session-id-prefix>"),
        _ => client_core::LocalCommand::from_name(name).and_then(|c| c.arguments().hint()),
    }
}

/// Byte ranges in `text` painted SELECTION: a leading known `/name` and
/// every recognised `@token` (C3-01).
fn composer_highlight_ranges(text: &str, known: &[String]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    if text.starts_with('/') {
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        let name = &text[1..end];
        if !name.is_empty() && known.iter().any(|n| n == name) {
            ranges.push((0, end));
        }
    }
    for mention in client_core::file_reference::find_file_mentions(text) {
        ranges.push((mention.start, mention.end));
    }
    ranges.sort();
    ranges
}

/// One wrapped composer row split into TEXT/SELECTION spans at `row_start`.
fn highlighted_line(row: &str, row_start: usize, ranges: &[(usize, usize)]) -> Line<'static> {
    let row_end = row_start + row.len();
    let mut spans = Vec::new();
    let mut cursor = row_start;
    for (start, end) in ranges {
        let start = (*start).clamp(row_start, row_end);
        let end = (*end).clamp(row_start, row_end);
        if end <= start {
            continue;
        }
        if start > cursor {
            if let Some(slice) = row.get(cursor - row_start..start - row_start) {
                spans.push(Span::styled(
                    slice.to_owned(),
                    Style::default().fg(margarita_ui::theme::TEXT),
                ));
            }
        }
        if let Some(slice) = row.get(start - row_start..end - row_start) {
            spans.push(Span::styled(
                slice.to_owned(),
                Style::default().fg(margarita_ui::theme::SELECTION),
            ));
        }
        cursor = end;
    }
    if cursor < row_end {
        if let Some(slice) = row.get(cursor - row_start..) {
            spans.push(Span::styled(
                slice.to_owned(),
                Style::default().fg(margarita_ui::theme::TEXT),
            ));
        }
    } else if spans.is_empty() {
        spans.push(Span::styled(
            row.to_owned(),
            Style::default().fg(margarita_ui::theme::TEXT),
        ));
    }
    Line::from(spans)
}

fn directory_name(directory: &str) -> String {
    let directory = directory.trim_end_matches(['/', '\\']);
    let name = directory.rsplit(['/', '\\']).next().unwrap_or(directory);
    safe_text(if name.is_empty() { "." } else { name })
}

/// Activity rows for the /usage overlay.
///
/// A zero-count answer is a real, empty range and renders as zeros. A failed
/// or unsupported read keeps its own reason. No read yet renders nothing.
fn session_stats_lines(
    stats: Option<&Result<harness_api::SessionStats, String>>,
) -> Vec<Line<'static>> {
    let Some(stats) = stats else {
        return Vec::new();
    };
    match stats {
        Err(reason) => {
            vec![Line::from(format!("Activity unavailable · {reason}")).fg(margarita_ui::theme::DIM)]
        }
        Ok(stats) => {
            let tokens = stats.tokens.input + stats.tokens.output + stats.tokens.reasoning;
            vec![
                Line::from(""),
                Line::from("Activity")
                    .fg(margarita_ui::theme::TEXT_STRONG)
                    .add_modifier(ratatui::style::Modifier::BOLD),
                Line::from(format!(
                    "{} sessions · {} prompts · {} steps",
                    stats.sessions, stats.prompts, stats.steps
                )),
                Line::from(format!(
                    "{} tokens · ${:.2} · {} active days · best streak {}",
                    margarita_ui::throbber::compact_tokens(tokens as u64),
                    stats.cost,
                    stats.active_days,
                    stats.streak
                )),
                Line::from(format!("{} subagent sessions", stats.subagents)),
            ]
        }
    }
}

/// Status rows for the permission rules beside the policy display.
///
/// A rule for another session is not this session's and is ignored. An empty
/// ruleset is a real answer, and a failed read keeps its own reason.
fn permission_rules_rows(
    session: &identity::SessionKey,
    rules: Option<&super::RulesView>,
) -> Vec<(String, String)> {
    let Some(rules) = rules.filter(|rules| &rules.session == session) else {
        return Vec::new();
    };
    match &rules.result {
        Ok(ruleset) if ruleset.is_empty() => vec![("Rules".to_owned(), "none".to_owned())],
        Ok(ruleset) => ruleset
            .rules()
            .iter()
            .map(|rule| {
                (
                    "Rule".to_owned(),
                    safe_text(&format!(
                        "{} {} {}",
                        rule.effect.as_str(),
                        rule.action,
                        rule.resource
                    )),
                )
            })
            .collect(),
        Err(reason) => vec![("Rules".to_owned(), format!("unavailable · {reason}"))],
    }
}

/// The reported approval and sandbox words, exactly as the harness
/// spelled them. An unrecognized half stays `unknown`; neither half is
/// ever filled in from the other or from a harness default.
pub(super) fn policy_text(policy: harness_api::PermissionPolicy) -> String {
    format!(
        "{} · sandbox {}",
        approval_word(policy.approval),
        sandbox_word(policy.sandbox)
    )
}

const fn approval_word(policy: harness_api::ApprovalPolicy) -> &'static str {
    match policy {
        harness_api::ApprovalPolicy::Untrusted => "untrusted",
        harness_api::ApprovalPolicy::OnRequest => "on request",
        harness_api::ApprovalPolicy::Never => "never",
        harness_api::ApprovalPolicy::Unknown => "unknown",
        _ => "unknown",
    }
}

const fn sandbox_word(policy: harness_api::SandboxPolicy) -> &'static str {
    match policy {
        harness_api::SandboxPolicy::ReadOnly => "read only",
        harness_api::SandboxPolicy::WorkspaceWrite => "workspace write",
        harness_api::SandboxPolicy::DangerFullAccess => "full access",
        harness_api::SandboxPolicy::Unknown => "unknown",
        _ => "unknown",
    }
}

/// Permission dialog body text: keeps line breaks as rows, renders tabs as
/// spaces, and replaces every other control character and bidi override
/// with the replacement glyph so untrusted request text cannot drive the
/// terminal.
fn permission_body_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            ch if ch.is_control()
                || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                out.push('�');
            }
            ch => out.push(ch),
        }
    }
    out
}

pub(crate) fn safe_text(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '�'
            } else {
                ch
            }
        })
        .collect()
}

pub(super) fn agent_rows(conversation: &Conversation) -> Vec<AgentRowData> {
    let Some(root) = conversation.root_session_key() else {
        return Vec::new();
    };
    let snapshot = conversation.snapshot.as_deref();
    let mut rows = vec![AgentRowData::Main];
    let mut child_jobs: Vec<&runtime::JobInfo> = conversation
        .root_jobs()
        .running()
        .iter()
        .filter(|j| j.kind == "subagent" && j.child_session_id.is_some())
        .copied()
        .collect();
    child_jobs.sort_by(|a, b| a.id.cmp(&b.id));
    for job in child_jobs.iter() {
        let Some(child_id_str) = &job.child_session_id else {
            continue;
        };
        let Ok(child_id) = identity::SessionId::try_new(child_id_str.clone()) else {
            continue;
        };
        let child_key = identity::SessionKey::new(root.server(), child_id);
        let summary =
            snapshot.and_then(|snap| snap.sessions.iter().find(|item| item.key == child_key));
        let title = summary.map_or_else(|| child_id_str.clone(), |item| item.title.clone());
        let activity_label = snapshot
            .and_then(|snap| snap.child_activity.get(&child_key))
            .and_then(|a| a.label.clone());
        let busy_ms = summary.and_then(|item| item.busy_ms);
        let elapsed =
            snapshot.and_then(|snap| crate::jobs::elapsed_label(busy_ms, snap.server_now_ms));
        let tokens_output = summary.map_or(0.0, |item| item.tokens.output);
        rows.push(AgentRowData::Child {
            child_key,
            job_id: job.id.clone(),
            title,
            activity_label,
            elapsed,
            tokens_output,
        });
    }
    if rows.len() <= 1 {
        Vec::new()
    } else {
        rows
    }
}

pub(super) fn agent_rows_preview(conversation: &Conversation) -> Option<()> {
    let root = conversation.root_session_key()?;
    let has_child = conversation
        .root_jobs()
        .running()
        .iter()
        .any(|job| job.kind == "subagent" && job.child_session_id.is_some());
    drop(root);
    has_child.then_some(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use identity::ServerId;

    use identity::SessionId;

    use identity::SessionKey;
    use projection::ItemKind;
    use projection::ItemStatus;
    use projection::ToolChild;
    use projection::TranscriptItem;
    use projection::TranscriptItemId;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::composer_lines;
    use super::empty_draft_hint;
    use super::policy_text;
    use super::queued_lines;
    use super::running_activity;
    use super::safe_text;
    use super::AgentRowData;
    use super::ComposerLayout;
    use crate::app::screen::Route;
    use crate::app::shell::App;
    use crate::app::Draft;
    use crate::editor::Editor;
    use crate::queues::QueueProjection;
    use harness_api::InboxUser;
    use margarita_ui::throbber::Activity;
    use ratatui::text::Line;
    use runtime::SessionActivity;
    use runtime::SessionSummary;

    fn tool_item(name: &str, status: ItemStatus) -> Arc<TranscriptItem> {
        let key = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_test").expect("session"),
        );
        Arc::new(TranscriptItem {
            level: None,
            background: None,
            id: TranscriptItemId::from_encoded("item"),
            item: harness_api::ItemId::try_new(key.clone(), None, "row").expect("item"),
            session: key,
            message: None,
            kind: ItemKind::Tool,
            content_rev: 1,
            heading: String::new(),
            body: String::new(),
            status: ItemStatus::None,
            has_full_content: false,
            truncated: false,
            shell_id: None,
            model: None,
            children: vec![ToolChild {
                description: None,
                command: None,
                delegate: None,
                mcp_server: None,
                id: TranscriptItemId::from_encoded("child"),
                name: name.to_owned(),
                kind: match name {
                    "bash" => harness_api::ToolKind::Shell,
                    "read" => harness_api::ToolKind::Read,
                    "edit" => harness_api::ToolKind::Edit,
                    "webfetch" => harness_api::ToolKind::Web,
                    "task" => harness_api::ToolKind::Delegate,
                    _ => harness_api::ToolKind::Other,
                },
                label: String::new(),
                status,
                body: String::new(),
                diffs: Vec::new(),
                todos: None,
                has_full_content: false,
                truncated: false,
            }],
            diffs: Vec::new(),
            created_ms: None,
            duration_ms: None,
            exit_code: None,
            shell_end: None,
            marker: None,
        })
    }

    fn activity(items: &[Arc<TranscriptItem>]) -> Option<Activity> {
        running_activity(&projection::TranscriptRows::from_items(items))
    }

    #[test]
    fn running_activity_names_the_real_running_tool_only() {
        assert_eq!(
            activity(&[tool_item("bash", ItemStatus::Running)]),
            Some(Activity::Shell)
        );
        assert_eq!(
            activity(&[tool_item("read", ItemStatus::Running)]),
            Some(Activity::Read)
        );
        assert_eq!(
            activity(&[tool_item("edit", ItemStatus::Running)]),
            Some(Activity::Edit)
        );
        assert_eq!(
            activity(&[tool_item("webfetch", ItemStatus::Running)]),
            Some(Activity::Web)
        );
        assert_eq!(
            activity(&[tool_item("task", ItemStatus::Running)]),
            Some(Activity::Delegate)
        );
        assert_eq!(
            activity(&[tool_item("unknown_mcp", ItemStatus::Running)]),
            Some(Activity::Other)
        );
        assert_eq!(
            activity(&[tool_item("bash", ItemStatus::Completed)]),
            None,
            "a finished tool must not drive the live indicator"
        );
        assert_eq!(activity(&[]), None);
    }

    fn inbox(items: &[(&str, &str)]) -> Vec<InboxUser> {
        items
            .iter()
            .enumerate()
            .map(|(index, (text, delivery))| {
                let wire: protocol_v2::InboxUser = serde_json::from_value(serde_json::json!({
                    "id": format!("msg_{index}"),
                    "sessionID": "ses_1",
                    "time": {"created": index},
                    "payload": {"text": text},
                    "delivery": delivery,
                }))
                .expect("inbox item");
                backend_opencode::inbox_user(&wire)
            })
            .collect()
    }

    fn queue(items: &[(&str, &str)]) -> Option<QueueProjection> {
        Some(QueueProjection::server(&inbox(items)))
    }

    fn plain(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn permission_policy_is_shown_as_reported_never_guessed() {
        use harness_api::ApprovalPolicy;
        use harness_api::PermissionPolicy;
        use harness_api::SandboxPolicy;

        assert_eq!(
            policy_text(PermissionPolicy::new(
                ApprovalPolicy::OnRequest,
                SandboxPolicy::WorkspaceWrite
            )),
            "on request · sandbox workspace write"
        );
        assert_eq!(
            policy_text(PermissionPolicy::new(
                ApprovalPolicy::Unknown,
                SandboxPolicy::DangerFullAccess
            )),
            "unknown · sandbox full access",
            "an unknown approval stays unknown and does not hide the sandbox"
        );
        assert_eq!(
            policy_text(PermissionPolicy::new(
                ApprovalPolicy::Never,
                SandboxPolicy::Unknown
            )),
            "never · sandbox unknown",
            "an unknown sandbox stays unknown and does not hide the approval"
        );
    }

    #[test]
    fn queued_preview_matches_the_reference_rows() {
        assert_eq!(
            plain(&queued_lines(queue(&[("first", "queue")]).as_ref())),
            [" ❯ first", "  └ Queued · F6 to steer now"]
        );
        assert_eq!(
            plain(&queued_lines(
                queue(&[
                    ("steering", "steer"),
                    ("next", "queue"),
                    ("later", "queue"),
                    ("last", "queue"),
                ])
                .as_ref(),
            )),
            [
                " ⤷ steering",
                " ❯ next",
                "  └ Queued · F6 to steer now",
                " ❯ later",
                "  └ … and 1 more queued",
            ]
        );
    }

    #[test]
    fn the_overflow_line_carries_the_hint_when_the_next_prompt_is_hidden() {
        let lines = queued_lines(
            queue(&[
                ("a", "steer"),
                ("b", "steer"),
                ("c", "steer"),
                ("d", "queue"),
            ])
            .as_ref(),
        );
        assert_eq!(
            plain(&lines),
            [
                " ⤷ a",
                " ⤷ b",
                " ⤷ c",
                "  └ … and 1 more queued · F6 to steer the next now",
            ]
        );
        assert!(queued_lines(None).is_empty());
    }

    #[test]
    fn empty_draft_hint_names_attachments_then_the_queue() {
        assert_eq!(empty_draft_hint(&[], 0), None);
        assert_eq!(
            empty_draft_hint(&[], 2).as_deref(),
            Some("press ↑ to edit queued messages")
        );
        assert_eq!(
            empty_draft_hint(&["clipboard.png"], 0).as_deref(),
            Some("1 attachment: clipboard.png")
        );
        assert_eq!(
            empty_draft_hint(&["a.png", "b.pdf", "c.txt", "d.md"], 1).as_deref(),
            Some("4 attachments: a.png, b.pdf, c.txt… · press ↑ to edit queued messages")
        );
    }

    #[test]
    fn a_wrapped_draft_uses_terminal_cell_widths() {
        let text = "a界e\u{301}b";
        let ComposerLayout {
            lines,
            row_starts,
            cursor_row: row,
            cursor_column: column,
        } = composer_lines(text, text.len(), 3);
        assert_eq!(row_starts, [0, "a界".len()]);
        assert_eq!(lines, ["a界", "e\u{301}b"]);
        assert_eq!((row, column), (1, 2));
    }

    #[test]
    fn server_labels_cannot_embed_terminal_controls_or_bidi_overrides() {
        assert_eq!(safe_text("x\x1b\u{202e}y"), "x��y");
    }

    #[test]
    fn conversation_places_welcome_and_prompt_in_the_reference_regions() {
        let mut terminal = Terminal::new(TestBackend::new(136, 44)).expect("test backend");
        let mut app = App::new(None, None);
        app.overview.working_directory = r"C:\work\margarita".to_owned();
        app.screen.route = Route::Conversation;
        app.catalog.fresh_greeting = "hey!".to_owned();
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw conversation");
        let buffer = terminal.backend().buffer();
        assert!(screen_row(buffer, 2).contains("( o.o )"));
        // Header rows: blank, greeting, version, directory (C2-11, trimmed).
        assert!(screen_row(buffer, 1).contains("hey!"));
        assert!(
            screen_row(buffer, 2).contains("margarita v"),
            "version row: {}",
            screen_row(buffer, 2)
        );
        assert!(
            screen_row(buffer, 3).contains(r"C:\work\margarita"),
            "directory row: {}",
            screen_row(buffer, 3)
        );
        assert!(screen_row(buffer, 40).starts_with('─'));
        assert_eq!(
            screen_row(buffer, 41).trim_end(),
            "❯",
            "empty draft paints nothing (C3-01)"
        );
        assert!(screen_row(buffer, 42).starts_with('─'));
    }

    #[test]
    fn a_retained_history_error_stays_visible_in_the_conversation() {
        let (mut app, session) = composer_app("");
        let resource = runtime::SessionResource {
            running_jobs: None,
            key: session.clone(),
            binding: identity::BindingRevision::INITIAL,
            activity: SessionActivity::Idle,
            transcript: runtime::TranscriptState::Materialized,
            history_error: Some("history tail read failed".to_owned()),
            inbox: runtime::InboxState::Loaded,
            queued: None,
            pending_permissions: 0,
            pending_forms: 0,
            pending_reads: runtime::PendingReads::default(),
            unresolved_work: true,
            readiness: runtime::SessionReadiness::Ready,
        };
        let snapshot = Arc::make_mut(app.conversation.snapshot.as_mut().expect("snapshot"));
        snapshot.resources = Arc::from(vec![resource]);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test backend");
        terminal.draw(|frame| app.render(frame)).expect("draw");
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..24).map(|row| screen_row(buffer, row)).collect();
        assert!(
            rows.iter()
                .any(|row| row.contains("History failed to load")),
            "the retained failure is painted, not just noticed once: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("history tail read failed")),
            "the reported reason rides with it: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("Ctrl+Page Up to retry")),
            "the existing retry key is named: {rows:?}"
        );
    }

    #[test]
    fn launching_without_a_session_opens_a_blank_new_session() {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test backend");
        let mut app = App::new(None, None);
        app.overview.working_directory = "/work/margarita".to_owned();
        app.catalog.fresh_greeting = "hey!".to_owned();
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw new session");
        let buffer = terminal.backend().buffer();
        assert!(
            screen_row(buffer, 1).contains("hey!"),
            "{}",
            screen_row(buffer, 1)
        );
        assert!(
            screen_row(buffer, 3).contains("/work/margarita"),
            "directory row: {}",
            screen_row(buffer, 3)
        );
        assert!(screen_row(buffer, 21).starts_with("❯ working in margarita · ← overview"));
    }

    #[test]
    fn welcome_lines_are_cached_across_identical_frames() {
        let mut app = App::new(None, None);
        app.overview.working_directory = "/work/margarita".to_owned();
        app.catalog.fresh_greeting = "hey!".to_owned();
        drop(app.welcome_lines(80));
        let after_first = app.activity.counters.welcome_rebuilds;
        assert_eq!(after_first, 1);
        drop(app.welcome_lines(80));
        drop(app.welcome_lines(80));
        assert_eq!(
            app.activity.counters.welcome_rebuilds, after_first,
            "same inputs do not rebuild"
        );
        drop(app.welcome_lines(120));
        assert_eq!(
            app.activity.counters.welcome_rebuilds,
            after_first + 1,
            "width change rebuilds"
        );
    }

    #[test]
    fn overview_has_tabs_and_uses_the_same_bottom_composer() {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test backend");
        let mut app = App::new(None, None);
        app.overview.working_directory = "/work/margarita".to_owned();
        app.screen.fresh = false;
        app.overview.focused = false;
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw overview");
        let buffer = terminal.backend().buffer();
        assert!(screen_row(buffer, 0).contains("Needs input"));
        assert!(screen_row(buffer, 21).starts_with("❯ New session in margarita"));
        assert!(screen_row(buffer, 22).starts_with('─'));
    }

    #[test]
    fn baseline_captures_cover_the_target_size_matrix() {
        for (width, height) in [
            (24, 8),
            (40, 12),
            (60, 18),
            (80, 24),
            (100, 30),
            (120, 36),
            (160, 48),
        ] {
            let mut terminal =
                Terminal::new(TestBackend::new(width, height)).expect("test backend");
            let mut app = App::new(None, None);
            app.screen.route = Route::Conversation;
            app.overview.working_directory = "/work/margarita".to_owned();
            app.catalog.fresh_greeting = "hey!".to_owned();
            terminal
                .draw(|frame| app.render(frame))
                .unwrap_or_else(|error| panic!("render at {width}x{height}: {error}"));
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer.area.width, width, "capture width");
            assert_eq!(buffer.area.height, height, "capture height");
            println!("{width}x{height}");
            for row in 0..height {
                println!("{row:02}|{}|", screen_row(buffer, row).trim_end());
            }
            assert!(
                !screen_row(buffer, height - 1).trim().is_empty(),
                "the footer must occupy exactly the last row at {width}x{height}"
            );
        }
    }

    #[test]
    fn a_long_agent_list_scrolls_the_focused_row_into_view() {
        let server = ServerId::new();
        let mut rows = vec![AgentRowData::Main];
        for index in 0..30 {
            rows.push(AgentRowData::Child {
                child_key: SessionKey::new(
                    server,
                    SessionId::try_new(format!("ses_child_{index:02}")).expect("session"),
                ),
                job_id: format!("job-{index:02}"),
                title: format!("agent {index:02}"),
                activity_label: None,
                elapsed: None,
                tokens_output: 0.0,
            });
        }
        let mut app = App::new(None, None);
        // Five rows of agent list: more rows than fit, so the window moves.
        let area = ratatui::layout::Rect::new(0, 0, 100, 5);
        let mut terminal = Terminal::new(TestBackend::new(100, 5)).expect("test backend");
        for focus in 0..rows.len() {
            app.catalog.agent_focus = Some(focus);
            terminal
                .draw(|frame| app.render_agent_list(frame, area, &rows))
                .expect("draw agent list");
            let buffer = terminal.backend().buffer();
            let text: String = (0..5)
                .map(|y| screen_row(buffer, y))
                .collect::<Vec<_>>()
                .join("\n");
            let expected = match &rows[focus] {
                AgentRowData::Main => "main".to_owned(),
                AgentRowData::Child { title, .. } => title.clone(),
            };
            assert!(
                text.contains(&expected),
                "focused row {focus} ({expected}) must be on screen:\n{text}"
            );
        }
    }

    #[test]
    fn agent_rows_wanted_saturates_instead_of_wrapping() {
        // 65,536 would wrap to 0 under a truncating cast; the cap is 7
        // rows and a tall frame has room for all of them.
        assert_eq!(super::agent_rows_wanted(65_536, 100), 7);
        assert_eq!(super::agent_rows_wanted(usize::MAX, 100), 7);
        assert_eq!(super::agent_rows_wanted(0, 100), 0);
    }

    #[test]
    fn footer_shows_the_pending_agent_over_the_current_one() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_footer_pending").expect("session"),
        );
        let mut summary = summary_for(&session, "pending agent");
        summary.pending_agent = Some("plan".to_owned());
        let mut app = App::new(None, None);
        app.screen.route = Route::Conversation;
        app.conversation.session = Some(session);
        app.conversation.snapshot = Some(snapshot_with(summary));
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("test backend");
        terminal.draw(|frame| app.render(frame)).expect("draw wide");
        let footer = screen_row(terminal.backend().buffer(), 23);
        assert!(footer.contains("plan"), "pending agent painted: {footer:?}");
        assert!(
            !footer.contains("build"),
            "current agent is superseded by the pending one: {footer:?}"
        );
    }

    #[test]
    fn footer_stays_one_row_and_degrades_without_overflow() {
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("test backend");
        let mut app = App::new(None, None);
        app.screen.route = Route::Conversation;
        terminal.draw(|frame| app.render(frame)).expect("draw wide");
        let footer = screen_row(terminal.backend().buffer(), 23);
        assert!(
            footer.contains("connecting"),
            "wide footer state: {footer:?}"
        );
        assert!(
            footer.contains("cost —"),
            "absent spend is explicit: {footer:?}"
        );
        assert!(
            app.screen.footer_hits.iter().all(|(rect, _)| rect.y == 23),
            "footer actions must stay in the single footer row"
        );

        let mut narrow = Terminal::new(TestBackend::new(40, 12)).expect("test backend");
        let mut narrow_app = App::new(None, None);
        narrow_app.screen.route = Route::Conversation;
        narrow
            .draw(|frame| narrow_app.render(frame))
            .expect("draw narrow");
        let narrow_footer = screen_row(narrow.backend().buffer(), 11);
        assert!(
            narrow_footer.contains("connecting"),
            "narrow state: {narrow_footer:?}"
        );
        assert!(
            !narrow_footer.contains("cost"),
            "money is dropped at 40 columns: {narrow_footer:?}"
        );
    }

    fn summary_for(key: &SessionKey, title: &str) -> SessionSummary {
        SessionSummary {
            permission_mode: None,
            permission_policy: None,
            revert: None,
            key: key.clone(),
            title: title.to_owned(),
            project_id: identity::ProjectId::try_new("project").expect("project"),
            location: "/work".to_owned(),
            parent: None,
            updated_ms: 1,
            agent: Some("build".to_owned()),
            pending_agent: None,
            pending_model: None,
            model: None,
            cost: None,
            tokens: harness_api::Usage::default(),
            outcome: None,
            viewed: false,
            idle_ms: None,
            activity: SessionActivity::Idle,
            last_execution: None,
            status_observed_ms: 0,
            busy: false,
            busy_ms: None,
            archived: false,
            binding: identity::BindingRevision::INITIAL,
        }
    }

    fn snapshot_with(summary: SessionSummary) -> std::sync::Arc<runtime::ServerSnapshot> {
        std::sync::Arc::new(runtime::ServerSnapshot {
            server: summary.key.server(),
            epoch: identity::ConnectionEpoch::INITIAL,
            status: runtime::ConnectionStatus::Ready,
            version: None,
            server_now_ms: 0,
            sessions: Arc::from(vec![summary]),
            resources: Arc::from(Vec::new()),
            models: Arc::from(Vec::new()),
            agents: Arc::from(Vec::new()),
            commands: Arc::from(Vec::new()),
            mcp_servers: Arc::from(Vec::new()),
            location_catalogs: Arc::from(Vec::new()),
            capabilities: runtime::Capabilities::default(),
            prompt_policy: harness_api::PromptPolicy::default(),
            inbox: Arc::from(Vec::new()),
            compaction: None,
            goal: Default::default(),
            revert_phase: None,
            jobs: Default::default(),
            queue: None,
            turn_work: None,
            live: None,
            live_revision: 0,
            active: None,
            permissions: Arc::from(Vec::new()),
            forms: Arc::from(Vec::new()),
            location_forms: Arc::from(Vec::new()),
            shell_outputs: Arc::from(Vec::new()),
            last_error: None,
            transcript_revision: 0,
            sessions_revision: 0,
            resources_revision: 0,
            interactions_revision: 0,
            inbox_revision: 0,
            catalog_revision: 0,
            child_activity: Default::default(),
            diagnostics: Arc::from(Vec::new()),
            shell_output_revision: 0,
            connection_revision: 0,
            publication_revision: 0,
        })
    }

    fn composer_app(text: &str) -> (App, SessionKey) {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_composer").expect("session"),
        );
        let mut app = App::new(None, None);
        app.screen.route = Route::Conversation;
        app.conversation.session = Some(session.clone());
        app.conversation.snapshot = Some(snapshot_with(summary_for(&session, "margarita-redo")));
        app.composer.drafts.insert(
            session.clone(),
            Draft {
                editor: Editor::with_text(text.to_owned()),
                ..Draft::default()
            },
        );
        (app, session)
    }

    #[test]
    fn composer_title_sits_on_top_rule_and_indicator_is_bold() {
        let (mut app, _session) = composer_app("");
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        // layout at 80x24: notice(>=8) -> transcript 16, notice row 16, composer 17..19, footer 23? use search
        let top_rule = (0..24)
            .find(|y| screen_row(b, *y).trim_start().starts_with('─'))
            .expect("top rule row");
        assert!(
            screen_row(b, top_rule).ends_with(" margarita-redo ──"),
            "{}",
            screen_row(b, top_rule)
        );
        let cell = b.cell((0, top_rule + 1)).expect("indicator");
        assert_eq!(cell.symbol(), "❯");
        assert!(cell.modifier.contains(ratatui::style::Modifier::BOLD));
        assert_eq!(cell.fg, margarita_ui::theme::TEXT);
        assert!(super::composer_highlight_ranges("/model x", &["model".to_owned()]) == [(0, 6)]);
        assert!(super::composer_highlight_ranges("/nope x", &["model".to_owned()]).is_empty());
        assert_eq!(
            super::slash_argument_hint("/model "),
            Some("[provider/model#variant]")
        );
        assert_eq!(
            super::slash_argument_hint("/compact "),
            Some("[--from <seq>] [--to <seq>] [focus]")
        );
        assert_eq!(
            super::slash_argument_hint("/diff "),
            Some("[turn|working|all]")
        );
        assert_eq!(
            super::slash_argument_hint("/attach "),
            Some("<session-id-prefix>")
        );
    }

    #[test]
    fn composer_bash_rules_and_indicator_use_shell_colour() {
        let (mut app, _session) = composer_app("!ls");
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        let top_rule = (0..24)
            .find(|y| screen_row(b, *y).trim_start().starts_with('─'))
            .expect("top rule row");
        assert_eq!(
            b.cell((0, top_rule)).expect("rule").fg,
            margarita_ui::theme::SHELL
        );
        assert_eq!(b.cell((0, top_rule + 1)).expect("indicator").symbol(), "!");
        assert_eq!(
            b.cell((0, top_rule + 1)).expect("indicator").fg,
            margarita_ui::theme::SHELL
        );
    }

    #[test]
    fn composer_ten_line_draft_shows_seven_rows_at_80x24() {
        let text = (0..10)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (mut app, _session) = composer_app(&text);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        // composer draft cap = max(3, 12-5)=7 rows; top rule then 7 draft rows
        let top_rule = (0..24)
            .find(|y| screen_row(b, *y).trim_start().starts_with('─'))
            .expect("top rule row");
        let mut shown = 0usize;
        for y in top_rule + 1..top_rule + 8 {
            if screen_row(b, y).contains("line") {
                shown += 1;
            }
        }
        assert_eq!(
            shown,
            7,
            "rows: {:?}",
            (0..24).map(|y| screen_row(b, y)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn composer_highlights_known_slash_command() {
        let (mut app, _session) = composer_app("/model");
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        let top_rule = (0..24)
            .find(|y| screen_row(b, *y).trim_start().starts_with('─'))
            .expect("top rule row");
        assert_eq!(
            b.cell((2, top_rule + 1)).expect("slash").fg,
            margarita_ui::theme::SELECTION
        );
    }

    #[test]
    fn footer_row_paints_reported_tokens_and_never_a_play_glyph() {
        // What this checks, plainly: the footer row paints the lifetime
        // token totals the server reports, at every width, and never paints
        // a play glyph. Totals that were not reported paint nothing: absent,
        // never fabricated. C3-02 dropped tokens from the footer and the
        // user ruled them back, so this asserts the restored behaviour at
        // render level; the jobs hit rect stays covered by
        // app::tests::footer_counts_click_opens_jobs.
        let (mut app, _session) = composer_app("");
        // The fake snapshot reports zero totals: no token segment anywhere.
        for (w, h) in [(40u16, 12u16), (80, 24), (120, 35)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("backend");
            terminal.draw(|f| app.render(f)).expect("draw");
            let row = screen_row(terminal.backend().buffer(), h - 1);
            assert!(
                !row.contains("in/"),
                "zero totals paint no tokens at {w}: {row}"
            );
            assert!(!row.contains("▶▶"), "no play glyph at {w}: {row}");
        }
        // With reported totals, the tokens ride the footer row at every width.
        let (mut reported, reported_session) = composer_app("");
        let mut summary = summary_for(&reported_session, "margarita-redo");
        summary.tokens = harness_api::Usage {
            input: 84_000.0,
            output: 12_000.0,
            ..harness_api::Usage::default()
        };
        reported.conversation.snapshot = Some(snapshot_with(summary));
        for (w, h) in [(40u16, 12u16), (80, 24), (120, 35)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("backend");
            terminal.draw(|f| reported.render(f)).expect("draw");
            let row = screen_row(terminal.backend().buffer(), h - 1);
            assert!(
                row.contains("84k in/12k out"),
                "reported tokens ride the footer at {w}: {row}"
            );
            assert!(!row.contains("▶▶"), "no play glyph at {w}: {row}");
        }
    }
    fn active_with(
        session: &SessionKey,
        items: Vec<Arc<projection::TranscriptItem>>,
    ) -> runtime::ActiveConversation {
        runtime::ActiveConversation {
            key: session.clone(),
            target: identity::OperationTarget::new(
                session.clone(),
                identity::BindingRevision::INITIAL,
                identity::ConnectionEpoch::INITIAL,
            ),
            items: items.into(),
            older_available: false,
            usage: Default::default(),
            responses: Arc::default(),
            requires_reconciliation: false,
        }
    }

    /// The text's first cell colour on every row that paints it.
    fn painted_fg(
        buffer: &ratatui::buffer::Buffer,
        text: &str,
    ) -> Vec<(u16, ratatui::style::Color)> {
        let mut found = Vec::new();
        for y in 0..buffer.area.height {
            let row = screen_row(buffer, y);
            if let Some(at) = row.find(text) {
                let x = row[..at].chars().count() as u16;
                found.push((y, buffer.cell((x, y)).expect("cell").fg));
            }
        }
        found
    }

    #[test]
    fn a_compaction_alone_brings_up_the_throbber_in_its_tone() {
        let (mut app, session) = composer_app("");
        let mut snap = app.conversation.snapshot.clone().expect("snapshot");
        Arc::make_mut(&mut snap).active = Some(Arc::new(active_with(&session, Vec::new())));
        Arc::make_mut(&mut snap).compaction = Some(runtime::CompactionPhase::Running);
        app.conversation.snapshot = Some(snap);
        let facts = app
            .activity_facts_with(&[])
            .expect("a compaction shows the throbber even when the session is idle");
        assert_eq!(
            facts.label_override.as_deref(),
            Some("Compacting the context…")
        );
        assert_eq!(facts.tone, margarita_ui::throbber::Tone::Compaction);
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let painted = painted_fg(terminal.backend().buffer(), "Compacting the context");
        assert_eq!(painted.len(), 1, "one throbber row: {painted:?}");
        assert_eq!(
            painted[0].1,
            margarita_ui::theme::GOAL,
            "compaction paints blue"
        );
    }

    #[test]
    fn compaction_label_disappears_when_the_phase_settles() {
        let cases = [
            ("completed", Some(runtime::CompactionPhase::Completed)),
            (
                "failed",
                Some(runtime::CompactionPhase::Failed {
                    reason: "summary request timed out".to_owned(),
                }),
            ),
            ("unknown", Some(runtime::CompactionPhase::Unknown)),
            ("none", None),
        ];
        for (name, phase) in cases {
            let (mut app, session) = composer_app("");
            let mut snap = app.conversation.snapshot.clone().expect("snapshot");
            Arc::make_mut(&mut snap).active = Some(Arc::new(active_with(&session, Vec::new())));
            Arc::make_mut(&mut snap).compaction = Some(runtime::CompactionPhase::Running);
            app.conversation.snapshot = Some(snap);
            let running = app
                .activity_facts_with(&[])
                .expect("running compaction shows the throbber");
            assert_eq!(
                running.label_override.as_deref(),
                Some("Compacting the context…"),
                "{name}: setup shows the compaction label"
            );
            let mut settled = app.conversation.snapshot.clone().expect("snapshot");
            Arc::make_mut(&mut settled).compaction = phase;
            app.conversation.snapshot = Some(settled);
            let facts = app.activity_facts_with(&[]);
            assert_ne!(
                facts
                    .as_ref()
                    .and_then(|facts| facts.label_override.as_deref()),
                Some("Compacting the context…"),
                "{name}: the settled phase drops the compaction label"
            );
            let mut terminal = Terminal::new(TestBackend::new(80, 12)).expect("backend");
            terminal.draw(|f| app.render(f)).expect("draw");
            let painted = painted_fg(terminal.backend().buffer(), "Compacting the context");
            assert!(
                painted.is_empty(),
                "{name}: the activity row no longer shows the label: {painted:?}"
            );
        }
    }

    /// A busy session with a server error, optionally with one item.
    fn busy_app_with_error(
        session: &SessionKey,
        error: Option<&str>,
        items: Vec<Arc<projection::TranscriptItem>>,
    ) -> App {
        let mut summary = summary_for(session, "margarita-redo");
        summary.activity = runtime::SessionActivity::Busy;
        let mut snap = snapshot_with(summary);
        Arc::make_mut(&mut snap).last_error = error.map(str::to_owned);
        Arc::make_mut(&mut snap).active = Some(Arc::new(active_with(session, items)));
        let mut app = App::new(None, None);
        app.screen.route = Route::Conversation;
        app.conversation.session = Some(session.clone());
        app.conversation.snapshot = Some(snap);
        app
    }

    #[test]
    fn a_server_error_paints_the_throbber_red_and_is_not_repeated_while_busy() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_error_busy").expect("session"),
        );
        let mut app = busy_app_with_error(&session, Some("upstream returned 500"), Vec::new());
        app.retire_notice();
        assert!(
            !app.notice.text.contains("upstream returned 500"),
            "the notice row is suppressed while the throbber carries the error"
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let painted = painted_fg(terminal.backend().buffer(), "upstream returned 500");
        assert_eq!(painted.len(), 1, "one row, the throbber: {painted:?}");
        assert_eq!(painted[0].1, margarita_ui::theme::ERROR, "error paints red");

        // After the turn ends the error is announced once in the notice row.
        let mut idle = busy_app_with_error(&session, Some("upstream returned 500"), Vec::new());
        Arc::make_mut(idle.conversation.snapshot.as_mut().expect("snapshot"))
            .active
            .take();
        idle.conversation.snapshot = Some({
            let mut summary = summary_for(&session, "margarita-redo");
            summary.activity = runtime::SessionActivity::Idle;
            let mut snap = snapshot_with(summary);
            Arc::make_mut(&mut snap).last_error = Some("upstream returned 500".to_owned());
            snap
        });
        idle.retire_notice();
        assert!(
            idle.notice.text.contains("upstream returned 500"),
            "the error reaches the notice row once the turn has ended"
        );
    }

    #[test]
    fn a_turn_error_notice_row_is_the_throbber_text_not_a_transcript_row() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_error_row").expect("session"),
        );
        let mut row =
            projection::TranscriptItem::local_user_text(&session, "err-1", "provider returned 503")
                .expect("row");
        row.kind = projection::ItemKind::System;
        row.level = Some(harness_api::NoticeSeverity::Error);
        let mut app = busy_app_with_error(&session, None, vec![Arc::new(row)]);
        let facts = app
            .activity_facts_with(&[])
            .expect("a busy turn shows the throbber");
        assert_eq!(
            facts.label_override.as_deref(),
            Some("provider returned 503")
        );
        assert_eq!(facts.tone, margarita_ui::throbber::Tone::Error);
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let painted = painted_fg(terminal.backend().buffer(), "provider returned 503");
        assert_eq!(painted.len(), 1, "one throbber row: {painted:?}");
        assert_eq!(painted[0].1, margarita_ui::theme::ERROR);
    }

    #[test]
    fn notice_truncates_before_goal_badge_and_badge_colour_follows_active() {
        let (mut app, _session) = composer_app("");
        let mut snap = app.conversation.snapshot.clone().expect("snapshot");
        Arc::make_mut(&mut snap).goal =
            runtime::NativeGoalState::Verified(harness_api::GoalState {
                id: "g1".to_owned(),
                objective: "ship it".to_owned(),
                status: harness_api::GoalStatus::Active,
                reason: None,
                rounds: 3,
                max_rounds: 9,
            });
        Arc::make_mut(&mut snap).active = Some(Arc::new(runtime::ActiveConversation {
            key: _session.clone(),
            target: identity::OperationTarget::new(
                _session.clone(),
                identity::BindingRevision::INITIAL,
                identity::ConnectionEpoch::INITIAL,
            ),
            items: Vec::new().into(),
            older_available: false,
            usage: Default::default(),
            responses: Arc::default(),
            requires_reconciliation: false,
        }));
        app.conversation.snapshot = Some(snap);
        app.notice_info("a very long notice that would fill the whole narrow row");
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        let rows: Vec<String> = (0..12).map(|y| screen_row(b, y)).collect();
        let badge = "goal \u{b7} round 3";
        let row = rows
            .iter()
            .find(|r| r.contains(badge))
            .expect("badge survives whole beside a long notice");
        assert!(
            crate::goal::badge_active(&runtime::NativeGoalState::Verified(
                harness_api::GoalState {
                    id: "g1".to_owned(),
                    objective: "ship it".to_owned(),
                    status: harness_api::GoalStatus::Active,
                    reason: None,
                    rounds: 3,
                    max_rounds: 9,
                }
            )),
            "an active goal paints its badge in the GOAL colour"
        );
        // The badge glyph cell carries the GOAL colour, not DIM.
        let (badge_x, badge_y) = rows
            .iter()
            .enumerate()
            .find_map(|(y, r)| r.find('\u{25ce}').map(|x| (x, y)))
            .expect("badge glyph painted");
        let cell = b
            .cell((badge_x as u16, badge_y as u16))
            .expect("badge cell");
        assert_eq!(
            cell.fg,
            margarita_ui::theme::GOAL,
            "active badge in GOAL: {row}"
        );
        assert!(!crate::goal::badge_active(
            &runtime::NativeGoalState::Unknown
        ));
    }

    fn app_with_children() -> (App, SessionKey, SessionKey, SessionKey) {
        let server = ServerId::new();
        let root = SessionKey::new(server, SessionId::try_new("ses_root").expect("root"));
        let child1 = SessionKey::new(server, SessionId::try_new("ses_child1").expect("child1"));
        let child2 = SessionKey::new(server, SessionId::try_new("ses_child2").expect("child2"));
        let mut snap = (*snapshot_with(summary_for(&root, "root title"))).clone();
        let mut s1 = summary_for(&child1, "general-purpose");
        s1.tokens.output = 110_500.0;
        s1.busy_ms = Some(10_000.0);
        s1.parent = Some(root.session().clone());
        let mut s2 = summary_for(&child2, "explorer");
        s2.parent = Some(root.session().clone());
        snap.sessions = Arc::from(vec![snap.sessions[0].clone(), s1, s2]);
        snap.server_now_ms = 114_000;
        snap.child_activity = std::collections::BTreeMap::from([
            (
                child1.clone(),
                runtime::ChildActivity {
                    session: child1.clone(),
                    label: Some("Reading five files…".to_owned()),
                    category: None,
                    tool_calls: 5,
                },
            ),
            (
                child2.clone(),
                runtime::ChildActivity {
                    session: child2.clone(),
                    label: Some("Searching…".to_owned()),
                    category: None,
                    tool_calls: 1,
                },
            ),
        ]);
        let mut app = App::new(None, None);
        app.screen.route = Route::Conversation;
        app.conversation.session = Some(root.clone());
        app.conversation.snapshot = Some(Arc::new(snap));
        app.composer.drafts.insert(root.clone(), Draft::default());
        // jobs: two running subagents
        let job1 = runtime::JobInfo {
            id: "job1".to_owned(),
            session_id: None,
            kind: "subagent".to_owned(),
            status: "running".to_owned(),
            title: None,
            description: None,
            shell_id: None,
            command: None,
            child_session_id: Some("ses_child1".to_owned()),
        };
        let mut job2 = job1.clone();
        job2.id = "job2".to_owned();
        job2.child_session_id = Some("ses_child2".to_owned());
        app.conversation
            .jobs
            .update(&root, &runtime::JobsState::Confirmed(vec![job1, job2]), &[]);
        (app, root, child1, child2)
    }

    #[test]
    fn agent_list_renders_main_and_children() {
        let (mut app, _root, child1, _child2) = app_with_children();
        let rows = super::agent_rows(&app.conversation);
        assert_eq!(rows.len(), 3, "main + 2 children: {rows:?}");
        let mut terminal = Terminal::new(TestBackend::new(120, 35)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        let text: Vec<String> = (0..35).map(|y| screen_row(b, y)).collect();
        assert!(text.iter().any(|r| r.contains("● main")), "{text:?}");
        assert!(
            text.iter().any(|r| r.contains("general-purpose")
                && r.contains("Reading five files")
                && r.contains("1m 44s")
                && r.contains("110.5k tokens")),
            "{text:?}"
        );
        assert!(!app.catalog.agent_hits.is_empty());
        assert_eq!(app.catalog.agent_hits[0].1, crate::app::AgentTarget::Main);
        assert_eq!(
            app.catalog.agent_hits[1].1,
            crate::app::AgentTarget::Child(child1.session().clone())
        );
    }

    #[test]
    fn footer_and_layout_agree_on_agent_rows_at_small_heights() {
        // Regression: the footer sized its agent rows from the frame
        // height while the layout sized them from the body height, so a
        // footer could paint rows the layout never reserved.
        let (mut app, root, _c1, _c2) = app_with_children();
        app.conversation.session = Some(root.clone());
        let wanted = super::agent_rows(&app.conversation).len();
        // A large draft is the case where the layout's own shrink would
        // otherwise drop agent rows the footer still painted.
        for draft_lines in [0usize, 20] {
            let text = (0..draft_lines)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n");
            app.composer.drafts.insert(
                root.clone(),
                Draft {
                    editor: Editor::with_text(text),
                    ..Draft::default()
                },
            );
            for height in 4..=12u16 {
                let mut terminal = Terminal::new(TestBackend::new(40, height)).expect("backend");
                terminal.draw(|f| app.render(f)).expect("draw");
                let allotted = app.agent_allotment(
                    ratatui::layout::Rect::new(0, 0, 40, height),
                    wanted,
                    &app.measure_conversation(40, false),
                );
                // A clipped list gives up to two of its allotted slots to the
                // ↑/↓ more markers, which record no hit.
                let hits = app.catalog.agent_hits.len();
                assert!(
                    hits <= usize::from(allotted) && hits + 2 >= usize::from(allotted),
                    "draft {draft_lines} lines, height {height}: painted {hits} agent rows against the layout allotment {allotted}"
                );
            }
        }
    }

    #[test]
    fn agent_list_narrow_drops_activity_and_tokens() {
        let (mut app, _r, _c1, _c2) = app_with_children();
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        let text: Vec<String> = (0..12).map(|y| screen_row(b, y)).collect();
        assert!(
            text.iter().any(|r| r.contains("general-purpose")),
            "{text:?}"
        );
        assert!(
            !text.iter().any(|r| r.contains("Reading five")),
            "activity dropped <60: {text:?}"
        );
        assert!(
            !text.iter().any(|r| r.contains("tokens")),
            "tokens dropped <45: {text:?}"
        );
    }

    #[test]
    fn agent_list_hidden_without_children_and_pending_permission_waiting() {
        let (app, _session) = composer_app("");
        assert!(super::agent_rows(&app.conversation).is_empty());
        assert!(app.waiting_children_facts().is_none());
        let (app2, _r, _c1, _c2) = app_with_children();
        assert!(
            app2.waiting_children_facts().is_some(),
            "root idle + children -> waiting slot facts"
        );
    }

    #[test]
    fn agent_list_cjk_title_pads_by_cells_so_the_right_side_fits() {
        let (mut app, _root, child1, _child2) = app_with_children();
        // Eight CJK chars are 16 cells: the title column must pad to
        // 24 cells, not 24 chars, or the right-aligned tokens clip off.
        let mut snap = (*app.conversation.snapshot.expect("snapshot")).clone();
        snap.sessions = Arc::from(
            snap.sessions
                .iter()
                .enumerate()
                .map(|(index, summary)| {
                    let mut summary = summary.clone();
                    if index == 1 {
                        summary.title = "日本語日本語日本".to_owned();
                    }
                    summary
                })
                .collect::<Vec<_>>(),
        );
        snap.child_activity.remove(&child1);
        app.conversation.snapshot = Some(Arc::new(snap));
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).expect("backend");
        terminal.draw(|f| app.render(f)).expect("draw");
        let b = terminal.backend().buffer();
        let text: Vec<String> = (0..12).map(|y| screen_row(b, y)).collect();
        assert!(
            text.iter()
                .any(|r| r.contains('日') && r.contains("110.5k tokens")),
            "cjk title row keeps its right side: {text:?}"
        );
    }

    #[test]
    fn permission_diff_headers_keep_their_paths() {
        use projection::DiffLineKind;
        assert_eq!(
            super::permission_diff_text(DiffLineKind::Header, "--- a/f.rs"),
            "a/f.rs"
        );
        assert_eq!(
            super::permission_diff_text(DiffLineKind::Header, "+++ b/f.rs"),
            "b/f.rs"
        );
        assert_eq!(
            super::permission_diff_text(DiffLineKind::Add, "+ added"),
            "added"
        );
        assert_eq!(
            super::permission_diff_text(DiffLineKind::Remove, "-removed"),
            "removed"
        );
        assert_eq!(
            super::permission_diff_text(DiffLineKind::Context, " ctx"),
            "ctx"
        );
    }

    #[test]
    fn completion_clip_never_splits_a_grapheme() {
        use ratatui::style::Style;
        use ratatui::text::Span;
        let family = "👨‍👩‍👧‍👦";
        let spans = vec![Span::styled(format!("{family}xy"), Style::default())];
        let clipped = super::clip_completion_spans(spans, 2);
        let joined: String = clipped.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, family, "whole family or nothing: {joined:?}");
    }

    fn permission_screen() -> super::super::PermissionScreen {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_perm").expect("session"),
        );
        let request = harness_api::PermissionRequest {
            id: identity::PermissionId::try_new("perm_test").expect("perm"),
            session_id: session.session().clone(),
            action: "Run cargo test in the workspace".to_owned(),
            resources: vec!["src/main.rs".to_owned()],
            save: vec!["cargo test".to_owned()],
            message: Some("Allow this?".to_owned()),
            decisions: vec![
                harness_api::PermissionReply::Once,
                harness_api::PermissionReply::Always,
                harness_api::PermissionReply::Reject,
            ],
            remember_scope: None,
        };
        let target = identity::OperationTarget::new(
            session.clone(),
            identity::BindingRevision::new(1),
            identity::ConnectionEpoch::new(1),
        );
        super::super::PermissionScreen::new(runtime::PermissionView {
            request,
            target,
            stale: false,
        })
    }

    #[test]
    fn permission_subtitle_names_the_requesting_session_not_the_viewed_one() {
        let (mut app, viewed) = composer_app("");
        let screen = permission_screen();
        let requester = SessionKey::new(
            viewed.server(),
            SessionId::try_new("ses_perm").expect("session"),
        );
        let subtitle = |app: &App| {
            app.permission_overlay_lines(&screen, 80, 24)
                .subtitle
                .unwrap_or_default()
        };

        // The viewed session is a root and the requesting session is a child.
        app.conversation.snapshot = Some(snapshot_with(SessionSummary {
            parent: Some(viewed.session().clone()),
            ..summary_for(&requester, "Child task")
        }));
        assert!(
            subtitle(&app).ends_with("· Child task"),
            "the request's own child title labels it: {}",
            subtitle(&app)
        );

        // The viewed session is a child and the requesting session is not listed.
        app.conversation.snapshot = Some(snapshot_with(SessionSummary {
            parent: Some(requester.session().clone()),
            ..summary_for(&viewed, "Viewed child")
        }));
        assert!(
            !subtitle(&app).contains("Viewed child"),
            "the viewed session's title does not label another session's request: {}",
            subtitle(&app)
        );
    }

    #[test]
    fn permission_preview_skips_newer_unrelated_diffs_and_keeps_the_request() {
        fn diff_item(
            id: &str,
            session: &SessionKey,
            path: Option<&str>,
            text: &str,
        ) -> Arc<TranscriptItem> {
            Arc::new(TranscriptItem {
                level: None,
                background: None,
                id: TranscriptItemId::from_encoded(id),
                item: harness_api::ItemId::try_new(session.clone(), None, "row").expect("item"),
                session: session.clone(),
                message: None,
                kind: ItemKind::Tool,
                content_rev: 1,
                heading: String::new(),
                body: String::new(),
                status: ItemStatus::None,
                has_full_content: false,
                truncated: false,
                shell_id: None,
                model: None,
                children: Vec::new(),
                diffs: vec![projection::DiffPreview {
                    path: path.map(str::to_owned),
                    lines: vec![projection::DiffLine {
                        kind: projection::DiffLineKind::Add,
                        text: format!("+{text}"),
                        old_line: None,
                        new_line: Some(1),
                    }],
                    additions: 1,
                    deletions: 0,
                    hidden: 0,
                    numbered: false,
                }],
                created_ms: None,
                duration_ms: None,
                exit_code: None,
                shell_end: None,
                marker: None,
            })
        }

        let (mut app, session) = composer_app("");
        let screen = permission_screen();
        let mut snap = app.conversation.snapshot.clone().expect("snapshot");
        Arc::make_mut(&mut snap).active = Some(Arc::new(runtime::ActiveConversation {
            key: session.clone(),
            target: identity::OperationTarget::new(
                session.clone(),
                identity::BindingRevision::INITIAL,
                identity::ConnectionEpoch::INITIAL,
            ),
            // Transcript order: the matching edit is oldest; a prefix-only
            // path and a pathless diff sit newer than it.
            items: vec![
                diff_item("exact", &session, Some("src/main.rs"), "matching change"),
                diff_item("prefix", &session, Some("src"), "prefix change"),
                diff_item("pathless", &session, None, "pathless change"),
            ]
            .into(),
            older_available: false,
            usage: Default::default(),
            responses: Arc::default(),
            requires_reconciliation: false,
        }));
        app.conversation.snapshot = Some(snap);
        let content = app.permission_overlay_lines(&screen, 80, 24);
        let body: String = content
            .lines
            .iter()
            .flat_map(|line| line.spans.iter().map(|span| span.content.as_ref()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            body.contains("Allow this?"),
            "the request message stays visible above the diff: {body}"
        );
        assert!(
            body.contains("matching change"),
            "the exact-path diff previews: {body}"
        );
        assert!(
            !body.contains("prefix change"),
            "a directory-prefix path must not match: {body}"
        );
        assert!(
            !body.contains("pathless change"),
            "a pathless diff must not match: {body}"
        );
    }

    #[test]
    fn permission_options_always_visible_at_small_sizes() {
        let (app, _s) = composer_app("");
        let screen = permission_screen();
        for (w, h) in [(80u16, 24u16), (40, 12)] {
            let content = app.permission_overlay_lines(&screen, w, h);
            assert_eq!(content.title, "Permission request");
            // overlay title PERMISSION bold is painted by paint_overlay (C1); subtitle keeps action end
            assert!(
                content
                    .subtitle
                    .as_deref()
                    .is_some_and(|t| t.contains("workspace")),
                "{:?}",
                content.subtitle
            );
            let body: Vec<String> = content
                .lines
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|sp| sp.content.as_ref())
                        .collect::<String>()
                })
                .collect();
            assert!(body.iter().any(|l| l.contains("1. Yes")), "{body:?}");
            assert!(body.iter().any(|l| l.contains("3. No")), "{body:?}");
            assert!(content.hints.iter().any(|h| h.contains("esc to dismiss")));
            assert!(body.iter().any(|l| l.contains("Allow this?")), "{body:?}");
        }
    }

    fn permission_screen_for(
        action: &str,
        message: Option<&str>,
        resources: &[&str],
    ) -> super::super::PermissionScreen {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_perm_lines").expect("session"),
        );
        let request = harness_api::PermissionRequest {
            id: identity::PermissionId::try_new("perm_lines").expect("perm"),
            session_id: session.session().clone(),
            action: action.to_owned(),
            resources: resources.iter().map(|r| (*r).to_owned()).collect(),
            save: Vec::new(),
            message: message.map(str::to_owned),
            decisions: vec![
                harness_api::PermissionReply::Once,
                harness_api::PermissionReply::Reject,
            ],
            remember_scope: None,
        };
        let target = identity::OperationTarget::new(
            session.clone(),
            identity::BindingRevision::new(1),
            identity::ConnectionEpoch::new(1),
        );
        super::super::PermissionScreen::new(runtime::PermissionView {
            request,
            target,
            stale: false,
        })
    }

    fn overlay_line_texts(content: &crate::app::overlay::LinesContent) -> Vec<String> {
        content
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn permission_command_prints_once_with_real_line_breaks() {
        let (app, _s) = composer_app("");
        let command = "echo one\necho two\n";
        let screen = permission_screen_for("Run command", Some(command), &[command]);
        let content = app.permission_overlay_lines(&screen, 80, 24);
        let lines = overlay_line_texts(&content);
        let body = lines.join("\n");
        assert_eq!(
            body.matches("echo one").count(),
            1,
            "the command appears once: {body}"
        );
        assert_eq!(
            body.matches("echo two").count(),
            1,
            "the command appears once: {body}"
        );
        assert!(
            !body.contains('\u{fffd}'),
            "line breaks do not turn into replacement glyphs: {body}"
        );
        assert!(
            lines.iter().any(|line| line == "echo one"),
            "the first line is its own row: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line == "echo two"),
            "the second line is its own row: {lines:?}"
        );
    }

    #[test]
    fn permission_body_sanitizes_controls_and_keeps_distinct_texts() {
        let (app, _s) = composer_app("");
        let screen = permission_screen_for(
            "Run command",
            Some("echo\tone\u{1b}[31m\u{7}\r\nsecond"),
            &["a different resource"],
        );
        let content = app.permission_overlay_lines(&screen, 80, 24);
        let lines = overlay_line_texts(&content);
        let body = lines.join("\n");
        assert!(
            !body.chars().any(|ch| ch.is_control() && ch != '\n'),
            "no control character reaches the dialog: {body:?}"
        );
        assert!(
            body.contains("echo    one"),
            "a tab becomes spaces: {body:?}"
        );
        assert!(
            body.contains("a different resource"),
            "two texts that differ are both shown: {body:?}"
        );
        assert!(
            lines.iter().any(|line| line == "second"),
            "a carriage-return line break becomes a row: {lines:?}"
        );
    }

    #[test]
    fn editor_overlay_wraps_at_the_frame_width_not_a_fixed_width() {
        use unicode_width::UnicodeWidthStr as _;
        let (app, _session) = composer_app("");
        let editor = Editor::with_text("x".repeat(60));
        let content = app.editor_overlay_lines(40, "Find in transcript", &editor, vec![]);
        assert!(
            content.lines.len() > 1,
            "long search text wraps at 40 columns: {} lines",
            content.lines.len()
        );
        for line in &content.lines {
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            assert!(
                text.width() <= 36,
                "wrapped line fits the painted body: {text:?}"
            );
        }
    }

    #[test]
    fn help_three_columns_at_120_and_status_keys_dim() {
        let rows: Vec<(String, String)> = (0..30)
            .map(|i| (format!("/cmd{i}"), format!("does {i}")))
            .collect();
        let lines = super::help_lines(&rows, 120);
        // Column-major: row0 = cmd0, cmd10, cmd20 starting at overlay body cells 0,24,59 (+2 inset by painter => 2,26,61).
        let text0: String = lines[0]
            .spans
            .iter()
            .map(|sp| sp.content.as_ref())
            .collect();
        assert!(text0.starts_with("/cmd0"), "{text0}");
        assert!(text0.contains("/cmd10"), "{text0}");
        assert!(text0.contains("/cmd20"), "{text0}");
        // Positions in the painted line (body starts at frame x+2): col2 at 24, col3 at 24+35=59.
        assert_eq!(text0.find("/cmd10"), Some(24));
        assert_eq!(text0.find("/cmd20"), Some(24 + 35));
        // Below 80: two columns, one row per entry.
        let lines60 = super::help_lines(&rows, 60);
        assert_eq!(lines60.len(), 30);
        // Status keys DIM via ui::key_value (checked in ui tests + usage popup paint).
        assert_eq!(
            margarita_ui::ui::key_value("Session", "x", 9).spans[0]
                .style
                .fg,
            Some(margarita_ui::theme::DIM)
        );
    }

    fn screen_row(buffer: &ratatui::buffer::Buffer, row: u16) -> String {
        (0..buffer.area.width)
            .filter_map(|column| buffer.cell((column, row)))
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn narrow_changes_view_and_wide_split_preserve_the_same_draft() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_draw").expect("session"),
        );
        let mut app = App::new(None, None);
        app.conversation.session = Some(session.clone());
        app.screen.route = Route::Conversation;
        app.changes.open = true;
        app.composer.drafts.insert(
            session.clone(),
            Draft {
                editor: Editor::with_text("draft retained".to_owned()),
                ..Draft::default()
            },
        );

        let mut narrow = Terminal::new(TestBackend::new(60, 16)).expect("narrow backend");
        narrow
            .draw(|frame| app.render(frame))
            .expect("draw narrow changes");
        assert!(
            app.conversation.transcript_area.is_empty(),
            "narrow diff owns the body"
        );

        let mut wide = Terminal::new(TestBackend::new(136, 24)).expect("wide backend");
        wide.draw(|frame| app.render(frame))
            .expect("draw split changes");
        assert!(app.conversation.transcript_area.width >= 72);
        assert_eq!(
            app.composer
                .drafts
                .get(&session)
                .expect("draft")
                .editor
                .text(),
            "draft retained"
        );
    }
}

#[cfg(test)]
mod permission_rules_tests {
    use super::permission_rules_rows;
    use crate::app::shell::RulesView;
    use harness_api::PermissionEffect;
    use harness_api::PermissionRule;
    use harness_api::PermissionRuleset;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    fn session() -> SessionKey {
        SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_r").expect("session id"),
        )
    }

    #[test]
    fn no_read_is_no_row_and_another_sessions_read_is_ignored() {
        assert!(permission_rules_rows(&session(), None).is_empty());
        let other = RulesView {
            session: SessionKey::new(
                ServerId::new(),
                SessionId::try_new("ses_other").expect("session id"),
            ),
            result: Ok(PermissionRuleset::default()),
        };
        assert!(permission_rules_rows(&session(), Some(&other)).is_empty());
    }

    #[test]
    fn an_empty_ruleset_is_named_none() {
        let session = session();
        let read = RulesView {
            session: session.clone(),
            result: Ok(PermissionRuleset::default()),
        };
        assert_eq!(
            permission_rules_rows(&session, Some(&read)),
            [("Rules".to_owned(), "none".to_owned())]
        );
    }

    #[test]
    fn rules_keep_harness_order_and_spell_effect_action_resource() {
        let ruleset = PermissionRuleset::new(vec![
            PermissionRule::new("read", "src/*", PermissionEffect::Allow),
            PermissionRule::new("bash", "rm", PermissionEffect::Deny),
        ]);
        let session = session();
        let read = RulesView {
            session: session.clone(),
            result: Ok(ruleset),
        };
        assert_eq!(
            permission_rules_rows(&session, Some(&read)),
            [
                ("Rule".to_owned(), "allow read src/*".to_owned()),
                ("Rule".to_owned(), "deny bash rm".to_owned()),
            ]
        );
    }

    #[test]
    fn a_failed_read_keeps_its_reason() {
        let session = session();
        let read = RulesView {
            session: session.clone(),
            result: Err("no rules route".to_owned()),
        };
        let rows = permission_rules_rows(&session, Some(&read));
        assert!(rows[0].1.contains("unavailable"), "{rows:?}");
        assert!(rows[0].1.contains("no rules route"), "{rows:?}");
    }
}

#[cfg(test)]
mod session_stats_tests {
    use super::session_stats_lines;
    use harness_api::SessionStats;
    use harness_api::StatsRange;
    use harness_api::StatsTools;
    use harness_api::Usage;

    fn text(line: &ratatui::text::Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>()
            .join("")
    }

    fn stats(sessions: u64, prompts: u64) -> SessionStats {
        SessionStats {
            range: StatsRange {
                from_ms: 0.0,
                to_ms: 1.0,
            },
            sessions,
            subagents: 2,
            prompts,
            steps: 7,
            tokens: Usage {
                input: 100.0,
                output: 20.0,
                reasoning: 3.0,
                cache_read: 0.0,
                cache_write: 0.0,
            },
            cost: 1.5,
            tools: StatsTools::None,
            active_days: 4,
            streak: 2,
            activity: Vec::new(),
            models: Vec::new(),
            extra: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn no_read_renders_nothing() {
        assert!(session_stats_lines(None).is_empty());
    }

    #[test]
    fn a_zero_count_answer_is_zeros_not_a_failure() {
        let rows: Vec<String> = session_stats_lines(Some(&Ok(stats(0, 0))))
            .iter()
            .map(text)
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("0 sessions")),
            "{rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.contains("unavailable")),
            "{rows:?}"
        );
    }

    #[test]
    fn reported_counts_and_cost_are_shown() {
        let rows: Vec<String> = session_stats_lines(Some(&Ok(stats(3, 9))))
            .iter()
            .map(text)
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("3 sessions")),
            "{rows:?}"
        );
        assert!(rows.iter().any(|row| row.contains("9 prompts")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("$1.50")), "{rows:?}");
        assert!(
            rows.iter().any(|row| row.contains("4 active days")),
            "{rows:?}"
        );
    }

    #[test]
    fn a_failed_read_keeps_its_reason() {
        let rows = session_stats_lines(Some(&Err("no stats route".to_owned())));
        assert!(text(&rows[0]).contains("unavailable"), "{rows:?}");
        assert!(text(&rows[0]).contains("no stats route"), "{rows:?}");
    }
}
