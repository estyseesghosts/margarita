//! Terminal drawing and cell measurement for application routes.

use ratatui::layout::Constraint;
use ratatui::layout::Layout;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use runtime::ConnectionStatus;
use runtime::PermissionView;
use runtime::SessionActivity;
use runtime::SessionSummary;
use unicode_width::UnicodeWidthStr;

use super::App;
use super::Route;
use crate::editor::composer_lines;
use crate::editor::ComposerLayout;
use crate::footer::ExecutionState;
use crate::footer::FooterFacts;
use crate::queues::QueueEntry;
use crate::queues::QueueProjection;

impl App {
    pub(super) fn render(&mut self, frame: &mut Frame<'_>) {
        #[cfg(test)]
        {
            self.counters.renders = self.counters.renders.saturating_add(1);
        }
        let area = frame.area();
        self.overlay_area = Rect::default();
        if let Some(base) = self.overlay_base {
            // Paint the ordinary route first, then the bounded popup over it.
            let saved = std::mem::replace(&mut self.route, base.route());
            if matches!(saved, Route::Help) {
                self.overlay_area = Rect::new(
                    area.x,
                    area.y + 2,
                    area.width,
                    area.height.saturating_sub(2),
                );
            }
            self.render_base(frame, area);
            self.route = saved;
            if let Route::Catalog(picker) = &self.route {
                picker.render(frame, area);
            }
            if let Route::History(history) = &self.route {
                history.render(frame, area);
            }
            if let Route::Plan(plan) = &self.route {
                plan.render(frame, area);
            }
            if let Route::Rewind(rewind) = &self.route {
                rewind.render(frame, area);
            }
            if matches!(self.route, Route::Usage) {
                self.render_usage(frame, area);
            }
            if matches!(self.route, Route::Help) {
                self.render_help_overlay(frame, area);
            }
            // Footer clicks must not fire through a foreground popup.
            self.footer_hits.clear();
            return;
        }
        self.render_base(frame, area);
    }

    fn render_base(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if self.overlay_area.height > 0 && matches!(self.route, Route::Conversation) {
            // Overlay open: transcript takes the top via the pure layout,
            // the overlay pane takes the bottom; no composer/footer.
            self.render_conversation(frame, area);
            return;
        }
        if matches!(self.route, Route::Overview | Route::Conversation) {
            // The ↓ panel takes the footer's place while it is open.
            let panel = self
                .jobs_panel
                .filter(|_| matches!(self.route, Route::Conversation));
            let footer_height = panel.map_or(1, |_| {
                let rows = self.jobs.running().len().min(crate::jobs::PANEL_ROWS);
                u16::try_from(rows + 1).unwrap_or(1)
            });
            let [body, footer] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(footer_height)])
                    .areas(area);
            if matches!(self.route, Route::Overview) {
                self.render_overview(frame, body);
            } else {
                self.render_session(frame, body);
            }
            if self.overlay_active() && (self.overlay_area.height > 0) {
                // Help overlay: base route paints no footer row.
                self.footer_hits.clear();
            } else {
                match panel {
                    Some(selected) => {
                        self.footer_hits.clear();
                        self.jobs.render_panel(frame, footer, selected);
                    }
                    None => self.render_footer(frame, footer),
                }
            }
            return;
        }
        let [header, body, status] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        let connection = match self.snapshot.as_ref().map(|snapshot| snapshot.status) {
            None | Some(ConnectionStatus::Connecting) => "Connecting",
            Some(ConnectionStatus::Ready) => "Connected",
            Some(ConnectionStatus::Offline) => "Offline",
            Some(ConnectionStatus::Unauthorized) => "Unauthorized",
            Some(ConnectionStatus::Incompatible) => "Incompatible server",
            Some(ConnectionStatus::Stopped) => "Disconnected",
        };
        let title = match self.route {
            Route::Overview => "Sessions",
            Route::Conversation => self
                .snapshot
                .as_ref()
                .and_then(|snapshot| {
                    snapshot
                        .sessions
                        .iter()
                        .find(|summary| Some(&summary.key) == self.session.as_ref())
                })
                .map_or("Conversation", |summary| &summary.title),
            Route::Permission(_) => "Permission request",
            Route::Requests => "Input requests",
            Route::Review(_) => "Review changes",
            Route::Help => "Commands",
            Route::Queue => "Queued prompts",
            Route::Status => "Session status",
            Route::Usage => "Usage",
            Route::Jobs => "Background jobs",
            Route::Search(_) => "Find in loaded transcript",
            Route::Export(_) => "Export transcript · Local path",
            Route::Question(_) => "OpenCode question",
            Route::Catalog(_) => "Session catalog",
            Route::History(_) => "Prompt history",
            Route::Plan(_) => "Criteria and plan",
            Route::Rewind(_) => "Rewind",
        };
        frame.render_widget(
            Line::from(vec![
                " MARGARITA ".bold().fg(crate::theme::PERMISSION),
                safe_text(title).into(),
                format!("  ·  {connection}").dim(),
            ]),
            header,
        );
        match &self.route {
            Route::Overview => self.render_overview(frame, body),
            Route::Conversation => self.render_session(frame, body),
            // Help paints through the bottom overlay slot (C1-05); with
            // no base route it still owns the screen via render_help_overlay.
            Route::Help => {}
            Route::Queue => self.render_queue(frame, body),
            Route::Review(picker) => picker.render(frame, body),
            Route::Status => self.render_status(frame, body),
            Route::Usage => {}
            Route::History(_) | Route::Plan(_) | Route::Rewind(_) => {}
            Route::Jobs => self.jobs.render(frame, body),
            Route::Search(editor) | Route::Export(editor) => {
                let width = usize::from(body.width.max(1));
                let ComposerLayout {
                    lines,
                    cursor_row: row,
                    cursor_column: column,
                } = composer_lines(editor.text(), editor.cursor(), width);
                let offset = row.saturating_sub(usize::from(body.height.saturating_sub(1)));
                let text = lines
                    .into_iter()
                    .skip(offset)
                    .take(usize::from(body.height))
                    .map(Line::from)
                    .collect::<Vec<_>>();
                frame.render_widget(Paragraph::new(text), body);
                if !body.is_empty() {
                    let x = body.x
                        + u16::try_from(column)
                            .unwrap_or(u16::MAX)
                            .min(body.width - 1);
                    let y = body.y + (row - offset) as u16;
                    self.soft_cursor = Some(ratatui::layout::Position::from((x, y)));
                }
            }
            Route::Question(question) => {
                let [form, notice] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(body);
                question.render(frame, form);
                self.render_notice(frame, notice);
            }
            Route::Catalog(picker) => picker.render(frame, body),
            Route::Permission(screen) => {
                let text = permission_text(&screen.view);
                let ComposerLayout { lines, .. } =
                    composer_lines(&text, 0, usize::from(body.width.max(1)));
                let choices = screen.choices.len() as u16;
                let [text_area, choices_area] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(choices)]).areas(body);
                let visible: Vec<String> = lines
                    .into_iter()
                    .skip(screen.scroll)
                    .take(usize::from(text_area.height))
                    .collect();
                frame.render_widget(Paragraph::new(visible.join("\n")), text_area);
                let choice_lines: Vec<Line<'static>> = screen
                    .choices
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let marker = if index == screen.selected { ">" } else { " " };
                        Line::from(format!("{marker} {}. {}", index + 1, choice.label))
                    })
                    .collect();
                frame.render_widget(Paragraph::new(choice_lines), choices_area);
            }
            Route::Requests => self.render_requests(frame, body),
        }
        let hints = match &self.route {
            Route::Queue if self.queue_confirm.is_some() => {
                " Y Confirm removal   Esc Keep prompt"
            }
            Route::Queue => {
                if self.queue_authority() == Some(crate::queues::QueueAuthority::Local) {
                    " ↑/↓ Select   S Resume   X Remove prompt   Esc Back"
                } else {
                    " ↑/↓ Select   S Steer   X Cancel prompt   Esc Back"
                }
            }
            Route::Review(_) => " ↑/↓ Select   Type a target   Enter Start review   Esc Back",
            Route::Help => " ↑/↓ Scroll   Esc Back",
            Route::Status => " Esc Back",
            Route::Usage => " Esc Back",
            Route::History(_) | Route::Plan(_) | Route::Rewind(_) => " Esc Back",
            Route::Export(_) => " Enter Export   Esc Back   Existing files are preserved",
            Route::Search(_) => " Enter Find   Ctrl+G Next   Ctrl+Shift+G Previous   Esc Back",
            Route::Jobs if self.jobs.selected_job().is_some_and(crate::jobs::can_stop_child) => {
                " ↑/↓ Select job   PgUp/PgDn Output   Enter Child   X Stop child   Esc Back"
            }
            Route::Jobs if self.jobs.selected_job().is_some_and(crate::jobs::can_kill_shell) => {
                " ↑/↓ Select job   PgUp/PgDn Output   X Kill shell   Esc Back"
            }
            Route::Jobs => " ↑/↓ Select job   PgUp/PgDn Output   Enter Child   Esc Back",
            Route::Catalog(_) => " ↑/↓ Select   Enter Apply   Esc Back",
            Route::Conversation if self.changes_open && self.changes_focused => {
                " ↑/↓ Files   PgUp/PgDn Patch   Tab Composer   Esc Close"
            }
            Route::Overview => " ↑/↓ Select   Enter Open   F7 New   F2 Back   Ctrl+C Quit",
            Route::Conversation if self.requests.needs_input(self.session.as_ref()) => {
                " /requests Input requested   F2 Sessions"
            }
            Route::Conversation if self.parent.is_some() => {
                " Esc Parent   Enter Send   F2 Sessions   ? Help"
            }
            Route::Conversation => {
                " Enter Send   Shift+Enter or Ctrl+J Newline   Ctrl+O Detail   F8 Expand   [/] Children   Shift+Tab Agent   Alt+E Effort   F2 Sessions   F9 Changes   F12 Jobs   Ctrl+B Background   ? Help"
            }
            Route::Permission(_) => " ↑/↓ Select   Enter Confirm   PgUp/PgDn Scroll   Esc Back",
            Route::Requests => " ↑/↓ Select   Enter Review   Esc Back",
            Route::Question(_) => " Tab Fields   F6 Submit   Ctrl+X Cancel   Esc Back",
        };
        frame.render_widget(Line::from(hints).fg(crate::theme::DIM), status);
    }

    /// Bounded list of every actionable request. The owner, the kind and the
    /// owning directory are visible without opening the request, and the
    /// reader's selection always stays on screen.
    fn render_requests(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let block = Block::default()
            .borders(Borders::ALL)
            .title("Input requests");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let pending = self.requests.pending();
        if pending.is_empty() {
            frame.render_widget(Paragraph::new("No request is waiting."), inner);
            return;
        }
        let height = usize::from(inner.height.max(1));
        let selected = self.requests.selected();
        let start = selected.saturating_sub(height.saturating_sub(1));
        let lines: Vec<Line<'static>> = pending
            .iter()
            .skip(start)
            .take(height)
            .enumerate()
            .map(|(offset, request)| {
                let index = start + offset;
                let marker = if index == selected { "> " } else { "  " };
                let owner = if request.child {
                    format!("{} · child", request.session)
                } else if let Some(directory) = &request.directory {
                    format!("{} · {directory}", request.session)
                } else {
                    request.session.to_string()
                };
                let line = Line::from(format!(
                    "{marker}{} · {owner} · {}",
                    request.kind.label(),
                    request.title
                ));
                if index == selected {
                    line.fg(crate::theme::SELECTION)
                } else {
                    line
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn render_overview(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let has_notice = self.has_notice();
        let width = area.width.saturating_sub(2).max(1);
        let ComposerLayout {
            lines,
            cursor_row: row,
            cursor_column: column,
        } = composer_lines(
            self.overview_editor.text(),
            self.overview_editor.cursor(),
            usize::from(width),
        );
        let rows = lines.len().min(usize::from((area.height / 4).max(1))) as u16;
        let [list, notice, composer] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(u16::from(has_notice)),
            Constraint::Length(rows.saturating_add(2)),
        ])
        .areas(area);
        if self.fresh {
            let header = self.welcome_lines(usize::from(list.width.saturating_sub(2)));
            let inset = Rect::new(
                list.x.saturating_add(1),
                list.y,
                list.width.saturating_sub(2),
                list.height,
            );
            frame.render_widget(Paragraph::new(header), inset);
        } else {
            self.overview.render(frame, list, !self.overview_focused);
        }
        self.render_notice(frame, notice);
        let inner = prompt_box(frame, composer);
        let location = self
            .overview_project
            .as_ref()
            .map_or(self.working_directory.as_str(), |(location, _)| {
                location.as_str()
            });
        let directory = directory_name(location);
        frame.render_widget(
            Line::from("❯").fg(if self.overview_focused {
                Color::Reset
            } else {
                crate::theme::DIM
            }),
            inner,
        );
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
        if self.overview_editor.text().is_empty() {
            frame.render_widget(
                Line::from(if self.fresh {
                    format!("working in {directory} · ← overview")
                } else {
                    format!("New session in {directory}")
                })
                .fg(crate::theme::DIM),
                input,
            );
        } else {
            let visible = lines
                .into_iter()
                .skip(offset)
                .take(usize::from(input.height))
                .map(Line::from)
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(visible), input);
        }
        if self.overview_focused && !self.creating {
            self.soft_cursor = Some(ratatui::layout::Position::from((
                input.x
                    + u16::try_from(column)
                        .unwrap_or(u16::MAX)
                        .min(input.width - 1),
                input.y + (row - offset) as u16,
            )));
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
        let selected = self.completion_index.min(items.len().saturating_sub(1));
        let rows = usize::from(area.height);
        let start = (selected + 1).saturating_sub(rows);
        for (offset, item) in items.iter().skip(start).take(rows).enumerate() {
            let color = if start + offset == selected {
                crate::theme::ACCENT
            } else {
                crate::theme::DIM
            };
            let line = Line::from(vec![
                Span::styled(format!("  {}  ", item.label), Style::default().fg(color)),
                Span::styled(item.detail.clone(), Style::default().fg(crate::theme::DIM)),
            ]);
            let y = area.y + offset as u16;
            frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
        }
    }

    pub(super) fn session_summary(&self) -> Option<&SessionSummary> {
        self.snapshot
            .as_ref()?
            .sessions
            .iter()
            .find(|summary| Some(&summary.key) == self.session.as_ref())
    }

    fn render_footer(&mut self, frame: &mut Frame<'_>, area: Rect) {
        // A blank new session is a conversation-to-be, not the session list.
        let fresh = matches!(self.route, Route::Overview) && self.fresh;
        let overview = matches!(self.route, Route::Overview) && !fresh;
        // On the overview the footer shows what a new session would start
        // with, not the last opened session.
        let summary = self
            .session_summary()
            .filter(|_| !matches!(self.route, Route::Overview));
        let choosing = matches!(self.route, Route::Overview);
        let status = if choosing {
            &self.new_snapshot
        } else {
            &self.snapshot
        }
        .as_ref()
        .map(|snapshot| snapshot.status);
        let state = if !overview && self.requests.needs_input(self.session.as_ref()) {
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
        let facts = FooterFacts {
            agent: summary.and_then(|item| item.agent.as_deref()).or_else(|| {
                choosing
                    .then_some(self.new_choice.agent.as_deref())
                    .flatten()
            }),
            // A deferred choice is what the next message will use.
            model: self
                .session
                .as_ref()
                .filter(|_| !choosing)
                .and_then(|session| self.pending_models.get(session))
                .or_else(|| summary.and_then(|item| item.model.as_ref()))
                .or_else(|| choosing.then_some(self.new_choice.model.as_ref()).flatten()),
            state,
            queued: self
                .queued_projection()
                .map_or(0, |queue| queue.pending_count()),
            lifetime: summary.map(|item| &item.tokens),
            cost: summary.map(|item| item.cost),
            stale: status != Some(ConnectionStatus::Ready),
        };
        let segments = crate::footer::footer_segments(&facts, area.width);
        let mut parts = vec![Span::raw(" ")];
        let mut column = area.x + 1;
        self.footer_hits.clear();
        for (index, segment) in segments.iter().enumerate() {
            if index > 0 {
                parts.push(Span::raw(" · ").fg(crate::theme::DIM));
                column += 3;
            }
            let width = u16::try_from(segment.text.width()).unwrap_or(u16::MAX);
            let style = match segment.role {
                crate::footer::SegmentRole::Agent => Style::default().fg(crate::theme::AGENT),
                crate::footer::SegmentRole::Queue | crate::footer::SegmentRole::State
                    if state == ExecutionState::NeedsInput =>
                {
                    Style::default().fg(crate::theme::WARNING)
                }
                _ => Style::default().fg(crate::theme::DIM),
            };
            if let Some(action) = segment.action {
                self.footer_hits
                    .push((Rect::new(column, area.y, width, 1), action));
            }
            parts.push(Span::styled(safe_text(&segment.text), style));
            column += width;
        }
        frame.render_widget(Line::from(parts), area);
    }

    /// The reference session header for the open session, or for a new
    /// session in the launch directory when none is open yet.
    pub(super) fn welcome_lines(&mut self, width: usize) -> Vec<Line<'static>> {
        let greeting = match self.session.clone() {
            Some(key) => {
                if !self.greetings.contains_key(&key) {
                    let pick = crate::welcome::greeting(&self.recent_greetings);
                    self.recent_greetings.push(pick.clone());
                    if self.recent_greetings.len() > 8 {
                        self.recent_greetings.remove(0);
                    }
                    self.greetings.insert(key.clone(), pick);
                }
                self.greetings.get(&key).cloned().unwrap_or_default()
            }
            None => self.fresh_greeting.clone(),
        };
        let summary = if self.session.is_some() {
            self.session_summary()
        } else {
            None
        };
        let directory = summary.map_or_else(
            || {
                self.overview_project
                    .as_ref()
                    .map_or(self.working_directory.clone(), |(location, _)| {
                        location.as_str().to_owned()
                    })
            },
            |item| item.location.as_str().to_owned(),
        );
        let model = self
            .session
            .as_ref()
            .and_then(|session| self.pending_models.get(session))
            .or_else(|| summary.and_then(|item| item.model.as_ref()))
            .or_else(|| {
                (summary.is_none() && self.fresh)
                    .then_some(self.new_choice.model.as_ref())
                    .flatten()
            })
            .map(|model| {
                let mut text = format!("{}/{}", model.provider_id, model.id);
                if let Some(variant) = &model.variant {
                    text.push('#');
                    text.push_str(variant);
                }
                text
            });
        let agent = summary.and_then(|item| item.agent.clone()).or_else(|| {
            (summary.is_none() && self.fresh)
                .then(|| self.new_choice.agent.clone())
                .flatten()
        });
        let detail = match (agent, model) {
            (Some(agent), Some(model)) => format!("{agent} · {model}"),
            (Some(agent), None) => agent,
            (None, Some(model)) => model,
            (None, None) if self.snapshot.is_none() => "connecting…".to_owned(),
            (None, None) => "agent unavailable".to_owned(),
        };
        let directory = safe_text(&directory);
        crate::welcome::lines(
            &crate::welcome::Facts {
                greeting: &greeting,
                detail: safe_text(&detail),
                directory: &directory,
            },
            width,
        )
    }

    /// Whether the bottom overlay slot is open over the base route.
    pub(super) fn overlay_active(&self) -> bool {
        self.overlay_base.is_some() || matches!(self.route, Route::Help)
    }

    /// Server commands for Help rows (same filter as completion).
    fn help_server_commands(&self) -> Vec<harness_api::CommandInfo> {
        self.snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
            .zip(self.session.as_ref())
            .and_then(|(snapshot, session)| snapshot.catalog_for(session))
            .and_then(|catalog| catalog.commands.loaded())
            .unwrap_or_default()
            .to_vec()
    }

    /// Help on the bottom overlay slot (C1-05, proving content): the
    /// transcript is painted by the base route into the layout's
    /// transcript rect, this pane takes the bottom rows.
    fn render_help_overlay(&mut self, frame: &mut Frame<'_>, area: Rect) {
        use super::overlay::OverlayContent as _;
        let rows = crate::help::rows(&self.help_server_commands());
        let content = super::overlay::HelpContent {
            scroll: self.help_scroll,
            rows,
        };
        let total = super::overlay::total_height(content.body_rows(area.width)).max(6);
        let layout_area = Rect::new(area.x, area.y, area.width, area.height);
        let areas = super::layout::conversation_layout(
            layout_area,
            &super::layout::ScreenFacts {
                composer_rows: 1,
                queued_rows: 0,
                notice_row: false,
                agent_rows: 0,
                overlay_rows: Some(total),
            },
        );
        self.overlay_area = areas.overlay;
        super::overlay::paint_overlay(frame, areas.overlay, &content);
        // Keep the stored scroll inside what the clamped body can show.
        let body_h = areas
            .overlay
            .height
            .saturating_sub(super::overlay::OVERLAY_FIXED_ROWS);
        let max_scroll = content
            .rows
            .len()
            .saturating_sub(usize::from(body_h.max(1)));
        self.help_scroll = self.help_scroll.min(max_scroll);
    }

    /// The bounded usage popup: authoritative numbers over the still-painted
    /// conversation. Missing history or a stale target are named, not zeroed.
    fn render_usage(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.width < 8 || area.height < 3 {
            return;
        }
        let width = area.width.min(64);
        let height = area.height.min(12);
        let modal = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        );
        frame.render_widget(ratatui::widgets::Clear, modal);
        let title = self.session_summary().map_or_else(
            || " Usage ".to_owned(),
            |summary| format!(" Usage · {} ", safe_text(&summary.title)),
        );
        let block = Block::new()
            .borders(Borders::ALL)
            .title(title)
            .border_style(crate::theme::PERMISSION);
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
        if inner.is_empty() {
            return;
        }
        let lines = match self.usage_now() {
            Some(usage) => {
                let mut lines = crate::usage::lines(&usage);
                lines.extend(crate::usage::limit_lines(self.usage_limits_now()));
                lines
            }
            None => vec![
                Line::from("Usage is not available yet."),
                Line::from("Waiting for this session's loaded history and connection."),
            ],
        };
        let content_height = inner.height.saturating_sub(1);
        let visible = lines
            .into_iter()
            .take(usize::from(content_height))
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(visible),
            Rect::new(inner.x, inner.y, inner.width, content_height),
        );
        frame.render_widget(
            Line::from(" Esc Close ").fg(crate::theme::DIM),
            Rect::new(
                inner.x,
                inner.y + inner.height.saturating_sub(1),
                inner.width,
                1,
            ),
        );
    }

    fn render_status(&self, frame: &mut Frame<'_>, area: Rect) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| Some(&summary.key) == self.session.as_ref())
        else {
            return;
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
        let mut lines = vec![
            Line::from(format!("Session    {}", safe_text(&summary.title))),
            Line::from(format!("Directory  {}", safe_text(&summary.location))),
            Line::from(format!("Activity   {:?}", summary.activity)),
            Line::from(format!("Model      {}", safe_text(&model))),
            Line::from(format!(
                "Agent      {}",
                safe_text(summary.agent.as_deref().unwrap_or("Unknown"))
            )),
        ];
        if summary.archived {
            lines.push(Line::from("Archived   yes"));
        }
        let children = snapshot.children_of(&summary.key);
        if !children.is_empty() {
            let running = children
                .iter()
                .filter(|child| child.activity.is_working())
                .count();
            let waiting = children
                .iter()
                .filter(|child| self.requests.needs_input(Some(&child.key)))
                .count();
            let mut parts = vec![format!("{} total", children.len())];
            if running > 0 {
                parts.push(format!("{running} running"));
            }
            if waiting > 0 {
                parts.push(format!("{waiting} need input"));
            }
            lines.push(Line::from(format!("Children   {}", parts.join(", "))));
        }
        if let Some(pending) = self.pending_models.get(&summary.key) {
            lines.push(Line::from(format!(
                "Next turn  {} (applies to your next message)",
                safe_text(&crate::model_defaults::format_model(pending))
            )));
        }
        lines.extend(self.status_mcp_lines(snapshot, &summary.key));
        if let Some(policy) = self
            .permission_policy
            .as_ref()
            .filter(|policy| policy.session == summary.key)
        {
            let text = match &policy.result {
                Ok(policy) => format!(
                    "Approvals  {} · sandbox {}",
                    approval_word(policy.approval),
                    sandbox_word(policy.sandbox)
                ),
                Err(reason) => format!("Approvals  unavailable · {reason}"),
            };
            lines.push(Line::from(safe_text(&format!(
                "{text} · {}",
                policy.location
            ))));
        }
        frame.render_widget(Paragraph::new(lines), area);
    }

    /// The configured MCP inventory for one session's location, with each
    /// server's own connection state and the reported failure text.
    fn status_mcp_lines(
        &self,
        snapshot: &runtime::ServerSnapshot,
        session: &identity::SessionKey,
    ) -> Vec<Line<'static>> {
        if let Some(reason) = snapshot
            .capabilities
            .state(harness_api::Feature::Mcp)
            .reason()
        {
            return vec![Line::from(format!("MCP        unavailable · {reason}"))];
        }
        let Some(catalog) = snapshot.catalog_for(session) else {
            return vec![Line::from("MCP        not read for this location yet")];
        };
        match &catalog.mcp_servers.status {
            runtime::CatalogStatus::Unloaded => {
                vec![Line::from("MCP        not read for this location yet")]
            }
            runtime::CatalogStatus::Loading => vec![Line::from("MCP        reading…")],
            runtime::CatalogStatus::Failed { message } => {
                vec![Line::from(format!("MCP        catalog failed · {message}"))]
            }
            runtime::CatalogStatus::Loaded => {
                let servers = &catalog.mcp_servers.items;
                if servers.is_empty() {
                    return vec![Line::from("MCP        none configured")];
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
                let mut lines = vec![Line::from(format!(
                    "MCP        {} configured · {connected} connected{}",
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
                    lines.push(Line::from(format!(
                        "           {} · {state} · {}",
                        safe_text(&server.name),
                        safe_text(reason)
                    )));
                }
                lines
            }
        }
    }

    fn render_session(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if !self.changes_open {
            self.render_conversation(frame, area);
        } else if area.width >= 112 {
            let [conversation, changes] = Layout::horizontal([
                Constraint::Min(72),
                Constraint::Length((area.width / 3).max(36)),
            ])
            .areas(area);
            self.render_conversation(frame, conversation);
            self.changes.render(frame, changes);
        } else {
            self.transcript_area = Rect::default();
            self.changes_focused = true;
            self.changes.render(frame, area);
        }
    }

    fn render_conversation(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let activity = self.activity_facts();
        // Transcript content is inset one column on each side.
        let header = self.welcome_lines(usize::from(area.width.saturating_sub(2)));
        let draft = self
            .session
            .as_ref()
            .and_then(|session| self.drafts.get(session));
        let draft_text = draft.map_or("", |draft| draft.editor.text());
        let cursor = draft.map_or(0, |draft| draft.editor.cursor());
        let width = usize::from(area.width.saturating_sub(2).max(1));
        let ComposerLayout {
            lines,
            cursor_row,
            cursor_column: cursor_col,
        } = composer_lines(draft_text, cursor, width);
        let has_notice = self.has_notice() || self.goal_badge().is_some();
        let queued = self.queued_projection();
        let queued_lines = queued_lines(&queued);
        let queued_count = queued.as_ref().map_or(0, QueueProjection::pending_count);
        let completions = self.completion_items();
        let completion_rows = completions.len().min(crate::completion::VISIBLE) as u16;
        // C1-04: one pure layout. `render_base` owns the footer row below
        // `area`, so the layout sees the full conversation height (area
        // plus that footer row); its footer rect is painted by
        // `render_base`, everything else is painted here. The B18 notice
        // rule is evaluated on the body height, exactly as before.
        let layout_area = Rect::new(area.x, area.y, area.width, area.height.saturating_add(1));
        let areas = super::layout::conversation_layout(
            layout_area,
            &super::layout::ScreenFacts {
                composer_rows: lines.len().min(u16::MAX as usize) as u16,
                queued_rows: queued_lines.len().min(u16::MAX as usize) as u16,
                notice_row: area.height >= 8 || has_notice,
                agent_rows: 0,
                // C1-05: when an overlay is open the base route only
                // paints the transcript into the shrunken rect.
                overlay_rows: (self.overlay_area.height > 0).then_some(self.overlay_area.height),
            },
        );
        let document = areas.transcript;
        let notice = areas.notice;
        let queued_area = areas.queued;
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
        self.transcript.set_header(header);
        self.transcript_area = transcript;
        self.transcript.set_activity(activity);
        self.transcript.render(frame, transcript);
        if self.overlay_area.height > 0 {
            // The overlay owns the bottom rows: repaint the transcript
            // above it (already done via the shrunken rect) and paint
            // the pane below. Composer/footer stay hidden.
            self.render_notice(frame, notice);
            return;
        }
        self.render_notice(frame, notice);
        if queued_count > 0 && !queued_area.is_empty() {
            frame.render_widget(Paragraph::new(queued_lines), queued_area);
        }
        if !completion_area.is_empty() {
            frame.render_widget(ratatui::widgets::Clear, completion_area);
            self.render_completion(frame, completion_area, &completions);
        }

        let inner = prompt_box(frame, composer);
        if inner.is_empty() {
            return;
        }
        frame.render_widget(Line::from("❯").bold(), inner);
        let input = Rect::new(
            inner.x.saturating_add(2),
            inner.y,
            inner.width.saturating_sub(2),
            inner.height,
        );
        if input.is_empty() {
            return;
        }
        self.composer_width = usize::from(input.width);
        let offset = cursor_row.saturating_sub(usize::from(input.height.saturating_sub(1)));
        if draft_text.is_empty() {
            let placeholder = if queued_count == 0 {
                "← overview"
            } else {
                "/queue to inspect queued messages"
            };
            frame.render_widget(Line::from(placeholder).fg(crate::theme::DIM), input);
        } else {
            let visible = lines
                .into_iter()
                .skip(offset)
                .take(usize::from(input.height))
                .map(Line::from)
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(visible), input);
        }
        if !self.changes_focused {
            let x = input.x + (cursor_col as u16).min(input.width - 1);
            let y = input.y + (cursor_row - offset) as u16;
            self.soft_cursor = Some(ratatui::layout::Position::from((x, y)));
        }
    }

    /// Admitted but not yet delivered prompts for the open session, oldest
    /// first, from whichever authority publishes the queue.
    fn queued_projection(&self) -> Option<QueueProjection> {
        let session = self.session.as_ref()?;
        QueueProjection::for_session(self.snapshot.as_deref()?, session)
    }

    fn has_notice(&self) -> bool {
        !self.notice.is_empty() || self.creating || self.opening || self.parent.is_some()
    }

    pub(super) fn activity_facts(&mut self) -> Option<crate::throbber::Facts> {
        if self.requests.needs_input(self.session.as_ref()) {
            return None;
        }
        let busy = matches!(
            self.session_activity(),
            Some(SessionActivity::Busy | SessionActivity::Retry { .. })
        );
        if !busy {
            // Brief idle between agent steps keeps the same throbber row
            // (same start and seed) until the grace period expires, so the
            // transcript does not jump.
            let within_grace = self
                .idle_since
                .is_some_and(|since| since.elapsed() <= super::TURN_IDLE_GRACE)
                && self.activity_started.is_some();
            if !within_grace {
                return None;
            }
        }
        let instant = self.activity_started?;
        let started = match self.activity_clock {
            Some((at, started)) if at == instant => started,
            _ => {
                let started =
                    crate::throbber::now_ms().saturating_sub(instant.elapsed().as_millis());
                self.activity_clock = Some((instant, started));
                started
            }
        };
        let activity = self
            .session
            .as_ref()
            .zip(self.snapshot.as_ref()?.active.as_ref())
            .filter(|(session, active)| *session == &active.key)
            .and_then(|(_, active)| running_activity(&active.items));
        let activity = self.steady_activity(activity);
        Some(crate::throbber::Facts {
            phase: crate::throbber::Phase::Running,
            started_at_ms: started,
            completed_label: None,
            // The runtime snapshot has lifetime totals, not per-turn output
            // usage. Never turn a lifetime figure into a turn figure.
            output_tokens: None,
            activity,
            seed: started as u64,
            reduced_motion: self.reduced_motion,
            ascii: false,
        })
    }

    /// The open session's goal badge, painted on the row above the prompt.
    fn goal_badge(&self) -> Option<String> {
        let snapshot = self.snapshot.as_ref()?;
        let active = snapshot.active.as_ref()?;
        if Some(&active.key) != self.session.as_ref() {
            return None;
        }
        let advertised = snapshot.catalog_for(&active.key).is_some_and(|catalog| {
            catalog
                .commands
                .items
                .iter()
                .any(|command| command.name == "goal")
        });
        crate::goal::badge(
            &snapshot.goal,
            advertised,
            snapshot.status == runtime::ConnectionStatus::Ready,
        )
    }

    /// The row above the prompt: the current notice on the left, toned like
    /// the reference (errors red, everything else dim), and the goal badge
    /// on the right.
    fn render_notice(&self, frame: &mut Frame<'_>, area: Rect) {
        let compaction_pending = self.session.as_ref().and_then(|session| {
            match super::compaction::phase(self.snapshot.as_deref(), session) {
                Some(runtime::CompactionPhase::Requested) => Some("Compaction pending"),
                Some(runtime::CompactionPhase::Running) => Some("Compacting the context…"),
                _ => None,
            }
        });
        let viewing = self.parent.as_ref().map(|_| {
            let title = self
                .session_summary()
                .map_or_else(|| "subagent".to_owned(), |summary| summary.title.clone());
            let escape = if self
                .session_activity()
                .is_some_and(runtime::SessionActivity::is_working)
            {
                "esc interrupt"
            } else {
                "esc return"
            };
            format!("Viewing {title} · {escape}")
        });
        let notice: &str = if !self.notice.is_empty() {
            &self.notice.text
        } else if self.opening {
            "Opening session…"
        } else if self.creating {
            "Creating session…"
        } else if let Some(compaction) = compaction_pending {
            compaction
        } else if let Some(viewing) = &viewing {
            viewing
        } else {
            ""
        };
        let tone = if self.notice.tone == super::Tone::Error {
            crate::theme::ERROR
        } else {
            crate::theme::DIM
        };
        let inset = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        frame.render_widget(Line::from(safe_text(notice)).fg(tone), inset);
        if matches!(self.route, Route::Conversation) {
            if let Some(badge) = self.goal_badge() {
                frame.render_widget(
                    Line::from(badge).fg(crate::theme::GOAL).right_aligned(),
                    inset,
                );
            }
        }
    }
}

/// The newest genuinely running tool of the active turn, classified by the
/// real upstream name. A finished child never drives the live indicator.
#[must_use]
fn running_activity(items: &projection::TranscriptRows) -> Option<crate::throbber::Activity> {
    use projection::ItemStatus;
    use projection::ToolCategory;

    for item in items.iter().rev() {
        for child in item.children.iter().rev() {
            if child.status != ItemStatus::Running {
                continue;
            }
            return Some(match projection::classify(&child.name) {
                ToolCategory::Read => crate::throbber::Activity::Read,
                ToolCategory::Search => crate::throbber::Activity::Search,
                ToolCategory::Edit => crate::throbber::Activity::Edit,
                ToolCategory::Shell => crate::throbber::Activity::Shell,
                ToolCategory::Code => crate::throbber::Activity::Code,
                ToolCategory::Web => crate::throbber::Activity::Web,
                ToolCategory::Delegate => crate::throbber::Activity::Delegate,
                ToolCategory::Other => crate::throbber::Activity::Other,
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
fn queued_lines(queue: &Option<QueueProjection>) -> Vec<Line<'static>> {
    let Some(queue) = queue else {
        return Vec::new();
    };
    let entries: Vec<&QueueEntry> = queue.pending_entries().collect();
    let hinted = entries.iter().position(|entry| entry.dispatchable);
    let shown = entries.len().min(QUEUED_SHOWN);
    let mut lines = Vec::new();
    for (index, entry) in entries[..shown].iter().enumerate() {
        let text = safe_text(&entry.text.replace(['\n', '\r'], " "));
        let (marker, fg) =
            if entry.state.starts_with("failed") || entry.state.starts_with("unknown") {
                (" ! ", crate::theme::DIM)
            } else if entry.state == "steering" {
                (" ⤷ ", crate::theme::DIM)
            } else {
                (" ❯ ", crate::theme::USER_FG)
            };
        lines.push(
            Line::from(vec![
                Span::from(marker).fg(crate::theme::DIM),
                Span::from(text).fg(fg),
            ])
            .bg(crate::theme::PILL_BG),
        );
        if hinted == Some(index) {
            let hint = if queue.paused.is_some() {
                "  └ Queued · S to resume"
            } else {
                "  └ Queued · F6 to steer now"
            };
            lines.push(Line::from(hint).fg(crate::theme::DIM));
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
            Line::from(format!("  └ … and {overflow} more queued{next}")).fg(crate::theme::DIM),
        );
    }
    lines
}

fn prompt_box(frame: &mut Frame<'_>, area: Rect) -> Rect {
    let border = Block::new()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(crate::theme::SUBTLE);
    let inner = border.inner(area);
    frame.render_widget(border, area);
    inner
}

fn directory_name(directory: &str) -> String {
    let directory = directory.trim_end_matches(['/', '\\']);
    let name = directory.rsplit(['/', '\\']).next().unwrap_or(directory);
    safe_text(if name.is_empty() { "." } else { name })
}

fn permission_text(permission: &PermissionView) -> String {
    let request = &permission.request;
    let mut text = safe_text(&request.action);
    if let Some(message) = &request.message {
        text.push('\n');
        text.push_str(&safe_text(message));
    }
    for resource in &request.resources {
        text.push('\n');
        text.push_str(&safe_text(resource));
    }
    text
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
    use super::queued_lines;
    use super::running_activity;
    use super::safe_text;
    use super::ComposerLayout;
    use crate::app::App;
    use crate::app::Draft;
    use crate::app::Route;
    use crate::editor::Editor;
    use crate::queues::QueueProjection;
    use crate::throbber::Activity;
    use harness_api::InboxUser;
    use ratatui::text::Line;

    fn tool_item(name: &str, status: ItemStatus) -> Arc<TranscriptItem> {
        let key = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_test").expect("session"),
        );
        Arc::new(TranscriptItem {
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
                id: TranscriptItemId::from_encoded("child"),
                name: name.to_owned(),
                label: String::new(),
                status,
                body: String::new(),
                diff: None,
                has_full_content: false,
                truncated: false,
            }],
            diff: None,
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
    fn queued_preview_matches_the_reference_rows() {
        assert_eq!(
            plain(&queued_lines(&queue(&[("first", "queue")]))),
            [" ❯ first", "  └ Queued · F6 to steer now"]
        );
        assert_eq!(
            plain(&queued_lines(&queue(&[
                ("steering", "steer"),
                ("next", "queue"),
                ("later", "queue"),
                ("last", "queue"),
            ]))),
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
        let lines = queued_lines(&queue(&[
            ("a", "steer"),
            ("b", "steer"),
            ("c", "steer"),
            ("d", "queue"),
        ]));
        assert_eq!(
            plain(&lines),
            [
                " ⤷ a",
                " ⤷ b",
                " ⤷ c",
                "  └ … and 1 more queued · F6 to steer the next now",
            ]
        );
        assert!(queued_lines(&None).is_empty());
    }

    #[test]
    fn a_wrapped_draft_uses_terminal_cell_widths() {
        let text = "a界e\u{301}b";
        let ComposerLayout {
            lines,
            cursor_row: row,
            cursor_column: column,
        } = composer_lines(text, text.len(), 3);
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
        app.working_directory = r"C:\work\margarita".to_owned();
        app.route = Route::Conversation;
        app.fresh_greeting = "hey!".to_owned();
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw conversation");
        let buffer = terminal.backend().buffer();
        assert!(screen_row(buffer, 0).contains("hey!"));
        assert!(screen_row(buffer, 2).contains("( o.o )"));
        assert!(screen_row(buffer, 2).contains(r"C:\work\margarita"));
        assert!(screen_row(buffer, 3).contains("ctrl+o full transcript"));
        assert!(screen_row(buffer, 40).starts_with('─'));
        assert!(screen_row(buffer, 41).starts_with("❯ ← overview"));
        assert!(screen_row(buffer, 42).starts_with('─'));
    }

    #[test]
    fn launching_without_a_session_opens_a_blank_new_session() {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test backend");
        let mut app = App::new(None, None);
        app.working_directory = "/work/margarita".to_owned();
        app.fresh_greeting = "hey!".to_owned();
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw new session");
        let buffer = terminal.backend().buffer();
        assert!(
            screen_row(buffer, 0).contains("hey!"),
            "{}",
            screen_row(buffer, 0)
        );
        assert!(screen_row(buffer, 2).contains("/work/margarita"));
        assert!(screen_row(buffer, 21).starts_with("❯ working in margarita · ← overview"));
    }

    #[test]
    fn overview_has_tabs_and_uses_the_same_bottom_composer() {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test backend");
        let mut app = App::new(None, None);
        app.working_directory = "/work/margarita".to_owned();
        app.fresh = false;
        app.overview_focused = false;
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw overview");
        let buffer = terminal.backend().buffer();
        assert_eq!(screen_row(buffer, 0).trim(), "Sessions");
        assert!(screen_row(buffer, 2).contains("Needs input"));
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
            app.route = Route::Conversation;
            app.working_directory = "/work/margarita".to_owned();
            app.fresh_greeting = "hey!".to_owned();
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
    fn footer_stays_one_row_and_degrades_without_overflow() {
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("test backend");
        let mut app = App::new(None, None);
        app.route = Route::Conversation;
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
            app.footer_hits.iter().all(|(rect, _)| rect.y == 23),
            "footer actions must stay in the single footer row"
        );

        let mut narrow = Terminal::new(TestBackend::new(40, 12)).expect("test backend");
        let mut narrow_app = App::new(None, None);
        narrow_app.route = Route::Conversation;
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
        app.session = Some(session.clone());
        app.route = Route::Conversation;
        app.changes_open = true;
        app.drafts.insert(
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
        assert!(app.transcript_area.is_empty(), "narrow diff owns the body");

        let mut wide = Terminal::new(TestBackend::new(136, 24)).expect("wide backend");
        wide.draw(|frame| app.render(frame))
            .expect("draw split changes");
        assert!(app.transcript_area.width >= 72);
        assert_eq!(
            app.drafts.get(&session).expect("draft").editor.text(),
            "draft retained"
        );
    }
}
