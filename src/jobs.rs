//! Session-scoped task list and bounded shell-tail view.

use identity::SessionKey;
use ratatui::layout::Constraint;
use ratatui::layout::Direction;
use ratatui::layout::Layout;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Wrap;
use ratatui::Frame;
use runtime::JobInfo;
use runtime::JobsState;
use runtime::ShellOutputView;

const MAX_JOBS: usize = 128;
const MAX_SHELLS: usize = 32;
const MAX_TAIL_BYTES: usize = 8 * 1024;
const MAX_TAIL_LINES: usize = 80;

/// Only a running subagent with a qualified child can be stopped this way;
/// shells are killed through `remove_shell` instead.
pub(super) fn can_stop_child(job: &JobInfo) -> bool {
    job.status == "running" && job.child_session_id.is_some()
}

/// A running shell the server can kill (`DELETE /api/shell/{id}`).
pub(super) fn can_kill_shell(job: &JobInfo) -> bool {
    job.status == "running" && job.kind == "shell" && job.shell_id.is_some()
}

/// Most rows the inline panel shows before it scrolls.
pub const PANEL_ROWS: usize = 6;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Freshness {
    #[default]
    Unavailable,
    Unsupported,
    Confirmed,
    Stale,
}

/// A bounded task view for one exact qualified session.
#[derive(Debug, Default)]
pub struct JobsView {
    session: Option<SessionKey>,
    jobs: Vec<JobInfo>,
    total_jobs: usize,
    freshness: Freshness,
    selected: usize,
    selected_id: Option<String>,
    shell_outputs: Vec<ShellOutputView>,
    output_offset: usize,
    output_height: usize,
}

impl JobsView {
    /// Creates an empty task view.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies the latest job and shell-tail facts for one qualified session.
    pub fn update(
        &mut self,
        session: &SessionKey,
        jobs: &JobsState,
        shell_outputs: &[ShellOutputView],
    ) {
        if self.session.as_ref() != Some(session) {
            self.selected = 0;
            self.selected_id = None;
            self.output_offset = 0;
        }
        self.session = Some(session.clone());

        let prior_id = self.selected_job().map(|job| job.id.clone());
        let prior_index = self.selected;
        self.freshness = match jobs {
            JobsState::Unavailable => Freshness::Unavailable,
            JobsState::Unsupported => Freshness::Unsupported,
            JobsState::Confirmed(_) => Freshness::Confirmed,
            JobsState::Stale(_) => Freshness::Stale,
            _ => Freshness::Unavailable,
        };
        let records: &[JobInfo] = match jobs {
            JobsState::Confirmed(records) | JobsState::Stale(records) => records.as_slice(),
            JobsState::Unavailable | JobsState::Unsupported => &[],
            _ => &[],
        };
        self.total_jobs = records.len();
        self.jobs = records.iter().take(MAX_JOBS).cloned().collect();

        self.selected = prior_id
            .as_ref()
            .and_then(|id| self.jobs.iter().position(|job| &job.id == id))
            .unwrap_or_else(|| prior_index.min(self.jobs.len().saturating_sub(1)));
        self.selected_id = self.selected_job().map(|job| job.id.clone());

        self.shell_outputs = shell_outputs
            .iter()
            .filter(|output| &output.session == session)
            .take(MAX_SHELLS)
            .map(|output| ShellOutputView {
                tail: bounded_tail(&output.tail),
                ..output.clone()
            })
            .collect();
        self.clamp_output_offset();
    }

    /// Moves focus among the current session's jobs without wrapping.
    pub fn move_selection(&mut self, delta: i32) {
        if self.jobs.is_empty() {
            return;
        }
        if delta < 0 {
            self.selected = self
                .selected
                .saturating_sub(usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX));
        } else {
            self.selected = self
                .selected
                .saturating_add(usize::try_from(delta).unwrap_or(usize::MAX))
                .min(self.jobs.len().saturating_sub(1));
        }
        self.selected_id = self.selected_job().map(|job| job.id.clone());
        self.output_offset = 0;
    }

    /// Scrolls the selected shell's bounded tail. Positive values move older.
    pub fn scroll_output(&mut self, delta: i32) {
        if delta < 0 {
            self.output_offset = self
                .output_offset
                .saturating_sub(usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX));
        } else {
            self.output_offset = self
                .output_offset
                .saturating_add(usize::try_from(delta).unwrap_or(usize::MAX));
        }
        self.clamp_output_offset();
    }

    /// Stable upstream identifier for the focused job, if one is selected.
    #[must_use]
    #[cfg(test)]
    fn selected_job_id(&self) -> Option<&str> {
        self.selected_id.as_deref()
    }

    /// Upstream child session of the selected subagent, when present.
    #[must_use]
    pub fn selected_child(&self) -> Option<&str> {
        self.selected_job()
            .and_then(|job| job.child_session_id.as_deref())
    }

    /// Renders the session job list and selected job detail responsively.
    pub fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let outer = Block::default()
            .title("Session tasks")
            .borders(Borders::ALL);
        let inner = outer.inner(area);
        frame.render_widget(outer, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let header_height = 1.min(inner.height);
        let regions = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(header_height), Constraint::Min(0)])
            .split(inner);
        frame.render_widget(
            Paragraph::new(self.freshness_label()).style(self.freshness_style()),
            regions[0],
        );

        if self.jobs.is_empty() {
            return;
        }
        let content = regions[1];
        let (list_area, detail_area) = if content.width < 72 {
            let list_height = content.height.clamp(1, 6);
            let areas = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(list_height), Constraint::Min(0)])
                .split(content);
            (areas[0], areas[1])
        } else {
            let list_width = (content.width / 3).clamp(20, 36);
            let areas = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(list_width), Constraint::Min(1)])
                .split(content);
            (areas[0], areas[1])
        };

        self.render_job_list(frame, list_area);
        self.render_job_detail(frame, detail_area);
    }

    pub(super) fn selected_job(&self) -> Option<&JobInfo> {
        self.jobs.get(self.selected)
    }

    /// The running shells and subagents, as the inline panel lists them.
    pub fn running(&self) -> Vec<&JobInfo> {
        self.jobs
            .iter()
            .filter(|job| job.status == "running")
            .collect()
    }

    /// Focuses one job by its server identity, e.g. from the inline panel.
    pub fn select(&mut self, id: &str) {
        if let Some(index) = self.jobs.iter().position(|job| job.id == id) {
            self.selected = index;
            self.selected_id = Some(id.to_owned());
            self.output_offset = 0;
        }
    }

    /// The inline panel under the prompt: one row per running job, the
    /// selected one marked, then the key hint.
    pub fn render_panel(&self, frame: &mut Frame<'_>, area: Rect, selected: usize) {
        let running = self.running();
        let rows = usize::from(area.height.saturating_sub(1)).min(PANEL_ROWS);
        let first = selected.saturating_sub(rows.saturating_sub(1));
        let width = usize::from(area.width);
        let mut lines = Vec::new();
        for (index, job) in running.iter().enumerate().skip(first).take(rows) {
            let focused = index == selected;
            let kind = if job.kind == "shell" {
                "shell"
            } else {
                "agent"
            };
            let label = sanitize(&job_title(job)).replace(['\n', '\t'], " ");
            let status = status_label(&job.status);
            // " ▸ ● shell  label   running"
            let room = width.saturating_sub(3 + 2 + 7 + 3 + status.len() + 1);
            let label = truncate(&label, room);
            let gap = room.saturating_sub(unicode_width::UnicodeWidthStr::width(label.as_str()));
            let label_style = if focused {
                Style::default().fg(crate::theme::ACCENT)
            } else {
                Style::default()
            };
            lines.push(Line::from(vec![
                Span::styled(
                    if focused { " ▸ " } else { "   " },
                    Style::default().fg(crate::theme::ACCENT),
                ),
                Span::styled("● ", job_status_style(&job.status)),
                Span::styled(format!("{kind:<7}"), Style::default().fg(crate::theme::DIM)),
                Span::styled(label, label_style),
                Span::raw(" ".repeat(gap + 3)),
                Span::styled(status, Style::default().fg(crate::theme::DIM)),
            ]));
        }
        lines.push(Line::from(Span::styled(
            " ↑↓ select · Enter open · x kill · Esc",
            Style::default().fg(crate::theme::DIM),
        )));
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn freshness_label(&self) -> String {
        let omitted = self.total_jobs.saturating_sub(self.jobs.len());
        let suffix = if omitted > 0 {
            format!(" · {} more not shown", omitted)
        } else {
            String::new()
        };
        match self.freshness {
            Freshness::Unavailable => "Task list unavailable or not loaded".to_owned(),
            Freshness::Unsupported => "This server does not provide a task list".to_owned(),
            Freshness::Confirmed if self.total_jobs == 0 => {
                "No background jobs for this session".to_owned()
            }
            Freshness::Confirmed => format!("{} background jobs{suffix}", self.total_jobs),
            Freshness::Stale if self.total_jobs == 0 => {
                "Task list stale · last confirmed empty".to_owned()
            }
            Freshness::Stale => {
                format!(
                    "Task list stale · showing {} last confirmed{suffix}",
                    self.total_jobs
                )
            }
        }
    }

    fn freshness_style(&self) -> Style {
        match self.freshness {
            Freshness::Stale | Freshness::Unavailable => Style::default().fg(crate::theme::WARNING),
            Freshness::Unsupported => Style::default().fg(crate::theme::DIM),
            Freshness::Confirmed => Style::default().fg(crate::theme::BACKGROUND_WORK),
        }
    }

    fn render_job_list(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let items = self.jobs.iter().map(job_list_item).collect::<Vec<_>>();
        let mut state = ListState::default();
        state.select(Some(self.selected));
        let list = List::new(items)
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
            .highlight_symbol("› ");
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn render_job_detail(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let Some(job) = self.selected_job() else {
            return;
        };
        let job_id = job.id.clone();
        let title = job_title(job);
        let status = status_label(&job.status);
        let details = job_details(job);
        let shell_id = job.shell_id.clone();
        let shell_state = job.status.clone();

        let header_height = 2.min(area.height);
        let regions = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(header_height), Constraint::Min(0)])
            .split(area);
        let heading = vec![
            Line::from(vec![
                Span::styled(
                    sanitize(&title),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(" · "),
                Span::styled(status, job_status_style(&shell_state)),
            ]),
            Line::from(Span::styled(
                sanitize(&details),
                Style::default().fg(crate::theme::DIM),
            )),
        ];
        frame.render_widget(
            Paragraph::new(heading).wrap(Wrap { trim: false }),
            regions[0],
        );

        let Some(shell_id) = shell_id else {
            frame.render_widget(
                Paragraph::new(format!(
                    "Job {} · no shell output for this task",
                    sanitize(&job_id)
                ))
                .style(Style::default().fg(crate::theme::DIM)),
                regions[1],
            );
            return;
        };
        let output = self
            .shell_outputs
            .iter()
            .find(|output| output.shell_id == shell_id)
            .cloned();
        let Some(output) = output else {
            frame.render_widget(
                Paragraph::new("No live shell tail in this snapshot")
                    .style(Style::default().fg(crate::theme::DIM)),
                regions[1],
            );
            return;
        };

        let lines = output.tail.lines().collect::<Vec<_>>();
        self.output_height = usize::from(regions[1].height);
        self.clamp_output_offset();
        let end = lines.len().saturating_sub(self.output_offset);
        let start = end.saturating_sub(self.output_height);
        let visible = lines[start..end]
            .iter()
            .map(|line| Line::from(Span::raw(sanitize(line))))
            .collect::<Vec<_>>();
        let mut text = Vec::new();
        if output.truncated {
            text.push(Line::from(Span::styled(
                "Earlier retained shell output was truncated",
                Style::default().fg(crate::theme::WARNING),
            )));
        }
        if visible.is_empty() {
            let empty = match shell_state.as_str() {
                "running" => "No shell output received yet",
                "completed" | "error" | "cancelled" => "No shell output was received",
                _ => "Shell output status is unknown",
            };
            text.push(Line::from(Span::styled(
                empty,
                Style::default().fg(crate::theme::DIM),
            )));
        } else {
            text.extend(visible);
        }
        frame.render_widget(Paragraph::new(text), regions[1]);
    }

    fn clamp_output_offset(&mut self) {
        let line_count = self
            .selected_job()
            .and_then(|job| job.shell_id.as_ref())
            .and_then(|shell_id| {
                self.shell_outputs
                    .iter()
                    .find(|output| &output.shell_id == shell_id)
            })
            .map_or(0, |output| output.tail.lines().count());
        self.output_offset = self
            .output_offset
            .min(line_count.saturating_sub(self.output_height));
    }
}

fn job_list_item(job: &JobInfo) -> ListItem<'static> {
    let kind = match job.kind.as_str() {
        "shell" => "shell",
        "subagent" => "agent",
        _ => "task",
    };
    let label = job
        .title
        .as_deref()
        .or(job.command.as_deref())
        .or(job.description.as_deref())
        .unwrap_or("Background task");
    ListItem::new(Line::from(vec![
        Span::styled(
            format!("{} ", status_glyph(&job.status)),
            job_status_style(&job.status),
        ),
        Span::styled(format!("{kind}  "), Style::default().fg(crate::theme::DIM)),
        Span::raw(sanitize(label)),
    ]))
}

fn job_title(job: &JobInfo) -> String {
    match job.kind.as_str() {
        "shell" => job
            .title
            .clone()
            .or_else(|| job.command.clone())
            .unwrap_or_else(|| "Shell task".to_owned()),
        "subagent" => job
            .title
            .clone()
            .or_else(|| job.description.clone())
            .unwrap_or_else(|| "Subagent task".to_owned()),
        _ => job
            .title
            .clone()
            .unwrap_or_else(|| "Background task".to_owned()),
    }
}

fn job_details(job: &JobInfo) -> String {
    let mut details = Vec::new();
    if let Some(command) = &job.command {
        details.push(format!("Command: {command}"));
    }
    if let Some(description) = &job.description {
        details.push(description.clone());
    }
    if let Some(child) = &job.child_session_id {
        details.push(format!("Child session: {child}"));
    }
    details.join(" · ")
}

fn status_label(status: &str) -> &'static str {
    match status {
        "running" => "running",
        "completed" => "completed",
        "error" => "failed",
        "cancelled" => "cancelled",
        _ => "unknown",
    }
}

fn status_glyph(status: &str) -> &'static str {
    match status {
        "running" => "●",
        "completed" => "✓",
        "error" => "!",
        "cancelled" => "–",
        _ => "?",
    }
}

fn job_status_style(status: &str) -> Style {
    match status {
        "running" => Style::default().fg(crate::theme::BACKGROUND_WORK),
        "completed" => Style::default().fg(crate::theme::SUCCESS),
        "error" => Style::default().fg(crate::theme::ERROR),
        "cancelled" => Style::default().fg(crate::theme::DIM),
        _ => Style::default().fg(crate::theme::WARNING),
    }
}

fn truncate(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let cell = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        if used + cell > width {
            out.pop();
            out.push('…');
            return out;
        }
        used += cell;
        out.push(character);
    }
    out
}

fn bounded_tail(text: &str) -> String {
    let start = text.len().saturating_sub(MAX_TAIL_BYTES);
    let start = text
        .char_indices()
        .find(|(offset, _)| *offset >= start)
        .map_or(text.len(), |(offset, _)| offset);
    let tail = &text[start..];
    let lines = tail.lines().collect::<Vec<_>>();
    let first = lines.len().saturating_sub(MAX_TAIL_LINES);
    lines[first..].join("\n")
}

fn sanitize(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\n' | '\t' => safe.push(character),
            '\u{1b}' => safe.push('␛'),
            '\u{7f}' => safe.push('␡'),
            character if character.is_control() => {
                safe.push(char::from_u32(0x2400 + u32::from(character)).unwrap_or('�'));
            }
            character if is_bidi_control(character) => {
                safe.push_str(&format!("[U+{:04X}]", u32::from(character)));
            }
            character => safe.push(character),
        }
    }
    safe
}

fn is_bidi_control(character: char) -> bool {
    matches!(
        character,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
mod tests {
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    use super::can_stop_child;
    use super::Freshness;
    use super::JobsView;
    use runtime::JobInfo;
    use runtime::JobsState;
    use runtime::ShellOutputView;

    #[test]
    fn the_inline_panel_lists_running_jobs_with_the_hint() {
        let session = session(ServerId::new());
        let mut agent = job("b");
        agent.kind = "subagent".to_owned();
        agent.shell_id = None;
        agent.command = None;
        agent.title = Some("explore: find tests".to_owned());
        agent.child_session_id = Some("ses_child".to_owned());
        let mut done = job("c");
        done.status = "completed".to_owned();
        let mut view = JobsView::new();
        view.update(
            &session,
            &JobsState::Confirmed(vec![job("a"), agent, done]),
            &[],
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(48, 3)).expect("terminal");
        terminal
            .draw(|frame| view.render_panel(frame, frame.area(), 0))
            .expect("draw");
        let rows = (0..3)
            .map(|y| {
                (0..48)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(rows[0], " ▸ ● shell  cargo test                  running");
        assert_eq!(rows[1], "   ● agent  explore: find tests         running");
        assert_eq!(rows[2], " ↑↓ select · Enter open · x kill · Esc");
        assert!(super::can_kill_shell(&job("a")));
    }

    #[test]
    fn only_running_child_jobs_offer_stop() {
        let shell = job("shell");
        assert!(!can_stop_child(&shell));

        let child = JobInfo {
            id: "child".to_owned(),
            kind: "subagent".to_owned(),
            child_session_id: Some("ses_child".to_owned()),
            shell_id: None,
            command: None,
            ..job("child")
        };
        assert!(can_stop_child(&child));
        assert!(!can_stop_child(&JobInfo {
            status: "completed".to_owned(),
            ..child
        }));
    }

    fn session(server: ServerId) -> SessionKey {
        SessionKey::new(server, SessionId::try_new("ses_same").expect("session id"))
    }

    fn job(id: &str) -> JobInfo {
        JobInfo {
            id: id.to_owned(),
            kind: "shell".to_owned(),
            status: "running".to_owned(),
            title: None,
            description: None,
            shell_id: Some("shell-1".to_owned()),
            command: Some("cargo test".to_owned()),
            child_session_id: None,
        }
    }

    fn shell_output(session: SessionKey, tail: &str) -> ShellOutputView {
        ShellOutputView {
            session,
            shell_id: "shell-1".to_owned(),
            tail: tail.to_owned(),
            cursor: 0,
            size: u64::try_from(tail.len()).unwrap_or(u64::MAX),
            truncated: false,
        }
    }

    #[test]
    fn stale_jobs_are_labeled_and_retain_last_confirmed_rows() {
        let session = session(ServerId::new());
        let mut view = JobsView::new();
        view.update(&session, &JobsState::Stale(vec![job("job-1")]), &[]);

        assert_eq!(view.freshness, Freshness::Stale);
        assert_eq!(view.selected_job_id(), Some("job-1"));
        assert!(view.freshness_label().contains("stale"));
    }

    #[test]
    fn selection_follows_job_identity_when_server_order_changes() {
        let session = session(ServerId::new());
        let mut view = JobsView::new();
        view.update(
            &session,
            &JobsState::Confirmed(vec![job("job-1"), job("job-2")]),
            &[],
        );
        view.move_selection(1);
        view.update(
            &session,
            &JobsState::Confirmed(vec![job("job-2"), job("job-1")]),
            &[],
        );

        assert_eq!(view.selected_job_id(), Some("job-2"));
        assert_eq!(view.selected, 0);
    }

    #[test]
    fn shell_tail_is_scoped_to_the_qualified_session() {
        let owner = session(ServerId::new());
        let other_server = session(ServerId::new());
        let mut view = JobsView::new();
        view.update(
            &owner,
            &JobsState::Confirmed(vec![job("job-1")]),
            &[
                shell_output(other_server, "wrong owner"),
                shell_output(owner.clone(), "right owner"),
            ],
        );

        assert_eq!(view.shell_outputs.len(), 1);
        assert_eq!(view.shell_outputs[0].tail, "right owner");
    }
}
