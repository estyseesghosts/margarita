//! Project-grouped session overview for Margarita.

use std::collections::BTreeMap;
use std::time::Instant;

use client_core::OverviewCoordinator;

use client_core::OverviewFreshness;

use client_core::OverviewProject;

use client_core::OverviewSession;
use client_core::ServerLocality;
use client_core::SessionSelection;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use identity::LocationKey;
use identity::ProjectId;
use identity::ServerId;
use identity::SessionKey;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Scrollbar;
use ratatui::widgets::ScrollbarOrientation;
use ratatui::widgets::ScrollbarState;
use ratatui::Frame;
use runtime::ExecutionResult;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const COLLAPSED: usize = 6;
const PAGE_SIZE: usize = 24;

/// An overview action for the app's route handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum OverviewAction {
    /// The key did not belong to the overview list.
    Unhandled,
    /// The overview selection or filter changed.
    Moved,
    /// Open the selected server-qualified session.
    Open(SessionSelection),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Filter {
    #[default]
    All,
    Local,
    Remote,
    Active,
    NeedsInput,
}

const FILTERS: [Filter; 5] = [
    Filter::All,
    Filter::Local,
    Filter::Remote,
    Filter::Active,
    Filter::NeedsInput,
];

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct GroupKey {
    server: ServerId,
    project: ProjectId,
    location: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Target {
    Session(SessionSelection),
    Control {
        group: GroupKey,
        action: WindowAction,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WindowAction {
    More,
    Older,
    Newer,
    Less,
}

#[derive(Clone, Copy, Debug, Default)]
struct Window {
    start: usize,
    expanded: bool,
}

#[derive(Clone, Debug)]
struct SessionRow {
    selection: SessionSelection,
    title: String,
    updated_ms: i64,
    last_execution: Option<ExecutionResult>,
    locality: ServerLocality,
    freshness: OverviewFreshness,
    needs_input: bool,
    has_pending_input: bool,
    working: bool,
}

#[derive(Clone, Debug)]
struct ProjectGroup {
    key: GroupKey,
    server: ServerId,
    location_key: Option<LocationKey>,
    name: String,
    location: String,
    locality: ServerLocality,
    freshness: OverviewFreshness,
    sessions: Vec<SessionRow>,
}

/// A view of exact session identities grouped by server and project.
#[derive(Default)]
pub(crate) struct SessionOverviewView {
    groups: Vec<ProjectGroup>,
    filter: Filter,
    /// Case-insensitive text filter over session titles. Empty shows all.
    search: String,
    selected: Option<Target>,
    /// Tabs take the arrow keys only after Up reaches the top of the list.
    tabs_focused: bool,
    windows: BTreeMap<GroupKey, Window>,
    /// Per-server (server_now_ms, local Instant) captured from snapshots,
    /// so ages compare server timestamps against the server clock.
    server_clocks: BTreeMap<ServerId, (i64, Instant)>,
}

/// Whether the session overview currently holds focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    Focused,
    Unfocused,
}

impl SessionOverviewView {
    /// Creates an empty overview.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Updates project and session data while retaining the selected identity.
    pub(crate) fn sync(&mut self, overview: &OverviewCoordinator) {
        self.groups = overview.projects().map(project_group).collect();
        self.groups.retain(|group| !group.sessions.is_empty());
        for group in &mut self.groups {
            group.sessions.sort_by(|left, right| {
                right.updated_ms.cmp(&left.updated_ms).then_with(|| {
                    left.selection
                        .session()
                        .session()
                        .as_str()
                        .cmp(right.selection.session().session().as_str())
                })
            });
        }
        self.groups.sort_by(|left, right| {
            let left_time = left.sessions.first().map_or(0, |row| row.updated_ms);
            let right_time = right.sessions.first().map_or(0, |row| row.updated_ms);
            right_time
                .cmp(&left_time)
                .then_with(|| left.key.cmp(&right.key))
        });
        self.windows
            .retain(|key, _| self.groups.iter().any(|group| &group.key == key));
        self.server_clocks
            .retain(|server, _| self.groups.iter().any(|group| &group.server == server));
        self.repair_selection();
    }

    /// Records one server snapshot clock for age rendering. A non-positive
    /// value is unknown and ages for that server stay unshown.
    pub(crate) fn note_server_now(&mut self, server: ServerId, server_now_ms: i64) {
        if server_now_ms > 0 {
            self.server_clocks
                .insert(server, (server_now_ms, Instant::now()));
        }
    }

    fn server_now_ms(&self, server: ServerId) -> Option<i64> {
        let (server_now_ms, captured_at) = self.server_clocks.get(&server)?;
        let elapsed = i64::try_from(captured_at.elapsed().as_millis()).unwrap_or(i64::MAX);
        Some(server_now_ms.saturating_add(elapsed))
    }

    /// Selects the requested exact session, exposing its page when necessary.
    pub(crate) fn select_session(&mut self, session: &SessionKey) -> bool {
        let Some((group, index)) = self.groups.iter().find_map(|group| {
            group
                .sessions
                .iter()
                .position(|row| row.selection.session() == session)
                .map(|index| (group, index))
        }) else {
            return false;
        };
        let Some(selection) = SessionSelection::new(session.server(), session.clone()) else {
            return false;
        };
        self.filter = Filter::All;
        let window = self.windows.get(&group.key).copied().unwrap_or_default();
        let count = if window.expanded {
            PAGE_SIZE
        } else {
            COLLAPSED
        };
        let end = (window.start + count).min(group.sessions.len());
        if index < window.start || index >= end {
            // The selection must land in the visible window: a session on an
            // earlier page is outside a window paged older, and a session
            // past the collapsed rows needs its page opened.
            if index >= COLLAPSED {
                let start = (index / PAGE_SIZE) * PAGE_SIZE;
                self.windows.insert(
                    group.key.clone(),
                    Window {
                        start,
                        expanded: true,
                    },
                );
            } else {
                self.windows.insert(group.key.clone(), Window::default());
            }
        }
        self.selected = Some(Target::Session(selection));
        self.tabs_focused = false;
        true
    }

    /// Applies a case-insensitive title search and keeps the selection valid.
    ///
    /// An empty query shows every row again, exactly as before a search.
    pub(crate) fn set_search(&mut self, query: &str) {
        self.search = query.to_owned();
        self.repair_selection();
    }

    /// Returns the owning server and directory for the selected project row.
    #[must_use]
    pub(crate) fn selected_location(&self) -> Option<(&LocationKey, ServerId)> {
        let selected = self.selected.as_ref()?;
        let group = self.groups.iter().find(|group| match selected {
            Target::Session(selection) => {
                group.sessions.iter().any(|row| row.selection == *selection)
            }
            Target::Control { group: key, .. } => &group.key == key,
        })?;
        Some((group.location_key.as_ref()?, group.server))
    }

    /// Handles filter tabs, selection, and bounded project pagination.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> OverviewAction {
        if !key.modifiers.is_empty()
            && !(key.code == KeyCode::BackTab
                && key.modifiers == crossterm::event::KeyModifiers::SHIFT)
        {
            return OverviewAction::Unhandled;
        }
        if self.tabs_focused {
            return match key.code {
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    self.cycle_filter(matches!(key.code, KeyCode::Right | KeyCode::Tab));
                    OverviewAction::Moved
                }
                KeyCode::Down | KeyCode::Enter => {
                    self.tabs_focused = false;
                    self.repair_selection();
                    OverviewAction::Moved
                }
                KeyCode::Esc => {
                    self.tabs_focused = false;
                    OverviewAction::Moved
                }
                _ => OverviewAction::Unhandled,
            };
        }
        match key.code {
            KeyCode::Up if self.selected_index() == Some(0) => {
                self.tabs_focused = true;
                OverviewAction::Moved
            }
            KeyCode::Up => self.move_selection(false),
            KeyCode::Down => self.move_selection(true),
            KeyCode::Right => self.open_selected(),
            KeyCode::Left if self.selected_index() == Some(0) => {
                self.tabs_focused = true;
                OverviewAction::Moved
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.cycle_filter(key.code == KeyCode::Tab);
                OverviewAction::Moved
            }
            KeyCode::Enter => self.open_selected(),
            _ => OverviewAction::Unhandled,
        }
    }

    fn selected_index(&self) -> Option<usize> {
        self.selected
            .as_ref()
            .and_then(|selected| self.targets().iter().position(|target| target == selected))
    }

    fn cycle_filter(&mut self, forward: bool) {
        let current = FILTERS
            .iter()
            .position(|filter| *filter == self.filter)
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % FILTERS.len()
        } else {
            (current + FILTERS.len() - 1) % FILTERS.len()
        };
        self.filter = FILTERS[next];
        self.selected = None;
        self.repair_selection();
    }

    fn open_selected(&mut self) -> OverviewAction {
        match self.selected.clone() {
            Some(Target::Session(selection)) => OverviewAction::Open(selection),
            Some(Target::Control { group, action }) => {
                let window = self.windows.entry(group.clone()).or_default();
                match action {
                    WindowAction::More => window.expanded = true,
                    WindowAction::Older => window.start += PAGE_SIZE,
                    WindowAction::Newer => window.start = window.start.saturating_sub(PAGE_SIZE),
                    WindowAction::Less => *window = Window::default(),
                }
                self.selected =
                    self.groups
                        .iter()
                        .find(|item| item.key == group)
                        .and_then(|item| {
                            let rows = self.filtered_rows(item);
                            let window = self.window(item, rows.len());
                            let index = match action {
                                WindowAction::More => COLLAPSED,
                                WindowAction::Older | WindowAction::Newer => window.start,
                                WindowAction::Less => 0,
                            };
                            rows.get(index)
                                .map(|row| Target::Session(row.selection.clone()))
                        });
                self.repair_selection();
                OverviewAction::Moved
            }
            None => OverviewAction::Unhandled,
        }
    }

    /// Draws tabs, project headings, and visible session rows.
    pub(crate) fn render(&self, frame: &mut Frame<'_>, area: Rect, focused: Focus) {
        let focused = focused == Focus::Focused;
        if area.is_empty() {
            return;
        }
        let list_area = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
        let width = list_area.width.saturating_sub(2);
        let mut items = vec![
            ListItem::new(Line::from(Span::styled(
                " Sessions",
                Style::default().add_modifier(Modifier::BOLD),
            ))),
            ListItem::new(""),
            ListItem::new(self.tabs(width)),
            ListItem::new(""),
        ];
        let mut selected_index = None;
        for group in &self.groups {
            let rows = self.filtered_rows(group);
            if rows.is_empty() {
                continue;
            }
            items.push(project_item(group, width));
            let window = self.window(group, rows.len());
            if window.start > 0 {
                self.push_control(
                    &mut items,
                    &mut selected_index,
                    group,
                    WindowAction::Newer,
                    format!("[Newer] {}", window.start),
                );
            }
            let count = if window.expanded {
                PAGE_SIZE
            } else {
                COLLAPSED
            };
            let end = (window.start + count).min(rows.len());
            for row in &rows[window.start..end] {
                let target = Target::Session(row.selection.clone());
                let selected = self.selected.as_ref() == Some(&target);
                if selected {
                    selected_index = Some(items.len());
                }
                items.push(session_item(
                    row,
                    width,
                    selected && focused,
                    self.server_now_ms(row.selection.session().server()),
                ));
            }
            if end < rows.len() {
                let action = if window.expanded {
                    WindowAction::Older
                } else {
                    WindowAction::More
                };
                let text = if window.expanded {
                    format!("[Older] {}", rows.len() - end)
                } else {
                    format!("[Show more] {}", rows.len() - end)
                };
                self.push_control(&mut items, &mut selected_index, group, action, text);
            }
            if window.expanded {
                self.push_control(
                    &mut items,
                    &mut selected_index,
                    group,
                    WindowAction::Less,
                    "[Show less]".to_owned(),
                );
            }
            items.push(ListItem::new(""));
        }
        if items.len() == 4 {
            items.push(ListItem::new(
                Line::from(" No sessions available")
                    .style(Style::default().fg(margarita_ui::theme::DIM)),
            ));
        }
        let item_count = items.len();
        let mut state = ListState::default();
        state.select(selected_index);
        frame.render_stateful_widget(List::new(items), list_area, &mut state);
        if item_count > usize::from(area.height) && area.width > 1 {
            let mut scrollbar_state = ScrollbarState::new(item_count)
                .viewport_content_length(usize::from(area.height))
                .position(state.offset());
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None),
                area,
                &mut scrollbar_state,
            );
        }
    }

    fn tabs(&self, width: u16) -> Line<'static> {
        let counts = FILTERS.map(|filter| {
            self.groups
                .iter()
                .flat_map(|group| &group.sessions)
                .filter(|row| matches_filter(row, filter) && matches_search(row, &self.search))
                .count()
        });
        let labels = ["All", "Local", "Remotes", "Active", "Needs input"];
        let mut spans = vec![Span::raw(" ")];
        for (index, filter) in FILTERS.into_iter().enumerate() {
            let label = format!("{} {}", labels[index], counts[index]);
            let text = if self.filter == filter {
                format!("[{label}]")
            } else {
                label
            };
            spans.push(Span::styled(
                text,
                Style::default().fg(if self.filter == filter {
                    margarita_ui::theme::PERMISSION
                } else {
                    margarita_ui::theme::DIM
                }),
            ));
            spans.push(Span::raw(if width < 60 { " " } else { "  " }));
        }
        if !self.search.is_empty() {
            spans.push(Span::styled(
                format!("/{}", self.search),
                Style::default().fg(margarita_ui::theme::TEXT_STRONG),
            ));
        }
        Line::from(spans)
    }

    fn filtered_rows<'a>(&self, group: &'a ProjectGroup) -> Vec<&'a SessionRow> {
        group
            .sessions
            .iter()
            .filter(|row| matches_filter(row, self.filter) && matches_search(row, &self.search))
            .collect()
    }

    fn window(&self, group: &ProjectGroup, total: usize) -> Window {
        let mut window = self.windows.get(&group.key).copied().unwrap_or_default();
        if total == 0 {
            window.start = 0;
        } else if window.start >= total {
            window.start = ((total - 1) / PAGE_SIZE) * PAGE_SIZE;
        }
        window
    }

    fn targets(&self) -> Vec<Target> {
        let mut result = Vec::new();
        for group in &self.groups {
            let rows = self.filtered_rows(group);
            if rows.is_empty() {
                continue;
            }
            let window = self.window(group, rows.len());
            if window.start > 0 {
                result.push(Target::Control {
                    group: group.key.clone(),
                    action: WindowAction::Newer,
                });
            }
            let count = if window.expanded {
                PAGE_SIZE
            } else {
                COLLAPSED
            };
            let end = (window.start + count).min(rows.len());
            result.extend(
                rows[window.start..end]
                    .iter()
                    .map(|row| Target::Session(row.selection.clone())),
            );
            if end < rows.len() {
                result.push(Target::Control {
                    group: group.key.clone(),
                    action: if window.expanded {
                        WindowAction::Older
                    } else {
                        WindowAction::More
                    },
                });
            }
            if window.expanded {
                result.push(Target::Control {
                    group: group.key.clone(),
                    action: WindowAction::Less,
                });
            }
        }
        result
    }

    fn repair_selection(&mut self) {
        let targets = self.targets();
        if self
            .selected
            .as_ref()
            .is_none_or(|selected| !targets.contains(selected))
        {
            self.selected = targets.into_iter().next();
        }
    }

    fn move_selection(&mut self, down: bool) -> OverviewAction {
        let targets = self.targets();
        if targets.is_empty() {
            return OverviewAction::Unhandled;
        }
        let index = self
            .selected
            .as_ref()
            .and_then(|selected| targets.iter().position(|target| target == selected))
            .unwrap_or(0);
        let next = if down {
            (index + 1).min(targets.len() - 1)
        } else {
            index.saturating_sub(1)
        };
        self.selected = targets.get(next).cloned();
        OverviewAction::Moved
    }

    fn push_control(
        &self,
        items: &mut Vec<ListItem<'static>>,
        selected_index: &mut Option<usize>,
        group: &ProjectGroup,
        action: WindowAction,
        text: String,
    ) {
        let target = Target::Control {
            group: group.key.clone(),
            action,
        };
        let selected = self.selected.as_ref() == Some(&target);
        if selected {
            *selected_index = Some(items.len());
        }
        let marker = if selected { "  ❯ " } else { "    " };
        items.push(ListItem::new(Line::from(vec![
            Span::styled(marker, Style::default().fg(margarita_ui::theme::PERMISSION)),
            Span::styled(text, Style::default().fg(margarita_ui::theme::DIM)),
        ])));
    }
}

fn project_group(project: &OverviewProject) -> ProjectGroup {
    let location = safe_text(&project.location);
    let name = location
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(&location)
        .to_owned();
    ProjectGroup {
        key: GroupKey {
            server: project.server,
            project: project.project_id.clone(),
            location: project.location.clone(),
        },
        server: project.server,
        location_key: LocationKey::try_new(project.location.clone()).ok(),
        name,
        location,
        locality: project.locality,
        freshness: project.freshness,
        sessions: project
            .sessions
            .iter()
            .filter(|session| !session.archived && session.parent.is_none())
            .map(session_row)
            .collect(),
    }
}

fn session_row(session: &OverviewSession) -> SessionRow {
    SessionRow {
        selection: SessionSelection::new(session.key.server(), session.key.clone())
            .expect("overview session keys carry the owning server"),
        title: safe_text(&session.title),
        updated_ms: session.updated_ms,
        last_execution: session.last_execution,
        locality: session.locality,
        freshness: session.freshness,
        needs_input: session.needs_input(),
        has_pending_input: session.pending_input.total() > 0,
        working: session.is_working(),
    }
}

fn matches_search(row: &SessionRow, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    row.title.to_lowercase().contains(&query.to_lowercase())
}

fn matches_filter(row: &SessionRow, filter: Filter) -> bool {
    match filter {
        Filter::All => true,
        Filter::Local => row.locality == ServerLocality::Local,
        Filter::Remote => row.locality == ServerLocality::Remote,
        Filter::Active => row.working,
        Filter::NeedsInput => row.needs_input,
    }
}

fn project_item(group: &ProjectGroup, width: u16) -> ListItem<'static> {
    let badge = Style::default()
        .fg(margarita_ui::theme::TEXT_STRONG)
        .bg(margarita_ui::theme::GOAL)
        .add_modifier(Modifier::BOLD);
    let name = truncate_cells(&group.name, usize::from(width.saturating_sub(4)));
    let used = UnicodeWidthStr::width(name.as_str()) + 4;
    let mut spans = vec![Span::raw(" "), Span::styled(format!(" {name} "), badge)];
    if group.locality == ServerLocality::Remote {
        spans.push(Span::styled(
            "  remote",
            Style::default().fg(margarita_ui::theme::PERMISSION),
        ));
    }
    if group.freshness != OverviewFreshness::Live {
        spans.push(Span::styled(
            "  offline",
            Style::default().fg(margarita_ui::theme::DIM),
        ));
    }
    if usize::from(width) > used + 4 {
        spans.push(Span::styled(
            format!(
                "  {}",
                truncate_cells(&group.location, usize::from(width).saturating_sub(used + 2))
            ),
            Style::default().fg(margarita_ui::theme::DIM),
        ));
    }
    ListItem::new(Line::from(spans))
}

fn session_item(
    row: &SessionRow,
    width: u16,
    selected: bool,
    server_now_ms: Option<i64>,
) -> ListItem<'static> {
    let (state, dot_color) = if row.needs_input {
        ("needs input", margarita_ui::theme::WARNING)
    } else if row.has_pending_input {
        ("input pending", margarita_ui::theme::DIM)
    } else if row.working {
        ("working", margarita_ui::theme::BACKGROUND_WORK)
    } else if row.freshness != OverviewFreshness::Live {
        ("offline", margarita_ui::theme::DIM)
    } else {
        match row.last_execution {
            Some(ExecutionResult::Failed) => ("failed", margarita_ui::theme::ERROR),
            Some(ExecutionResult::Interrupted) => ("interrupted", margarita_ui::theme::DIM),
            _ => ("idle", margarita_ui::theme::DIM),
        }
    };
    let marker = if selected { "  ❯ " } else { "    " };
    let age = age(row.updated_ms, server_now_ms);
    let status = format!("{state} · {age}");
    let available = usize::from(width);
    let status_width = if available >= 42 {
        22.min(available.saturating_sub(22))
    } else if available >= 28 {
        4
    } else {
        0
    };
    let title_width = available.saturating_sub(6 + usize::from(status_width > 0) + status_width);
    let title = truncate_cells(&row.title, title_width);
    let padding = title_width.saturating_sub(UnicodeWidthStr::width(title.as_str()));
    let mut spans = vec![
        Span::styled(marker, Style::default().fg(margarita_ui::theme::PERMISSION)),
        Span::styled("● ", Style::default().fg(dot_color)),
        Span::raw(title),
    ];
    if status_width > 0 {
        spans.push(Span::raw(" ".repeat(padding + 1)));
        let value = if status_width == 4 { age } else { status };
        spans.push(Span::styled(
            truncate_cells(&value, status_width),
            Style::default().fg(if row.needs_input {
                margarita_ui::theme::WARNING
            } else {
                margarita_ui::theme::DIM
            }),
        ));
    }
    ListItem::new(Line::from(spans))
}

fn age(timestamp_ms: i64, server_now_ms: Option<i64>) -> String {
    // Timestamps are server-clock values; without a server clock no
    // duration is invented, matching the jobs elapsed rule.
    let Some(now_ms) = server_now_ms.filter(|now| *now > 0) else {
        return "—".to_owned();
    };
    if timestamp_ms <= 0 {
        return "—".to_owned();
    }
    let elapsed = u128::try_from(now_ms.saturating_sub(timestamp_ms).max(0)).unwrap_or(0) / 1000;
    if elapsed < 60 {
        "now".to_owned()
    } else if elapsed < 3600 {
        format!("{}m", (elapsed + 30) / 60)
    } else if elapsed < 48 * 3600 {
        format!("{}h", (elapsed + 1800) / 3600)
    } else {
        format!("{}d", (elapsed + 43_200) / 86_400)
    }
}

fn safe_text(text: &str) -> String {
    text.chars().map(|character| {
        if character.is_control() || matches!(character,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            '�'
        } else { character }
    }).collect()
}

fn truncate_cells(text: &str, width: usize) -> String {
    if UnicodeWidthStr::width(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut result = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let grapheme_width = UnicodeWidthStr::width(grapheme);
        if used + grapheme_width > width.saturating_sub(1) {
            break;
        }
        result.push_str(grapheme);
        used += grapheme_width;
    }
    result.push('…');
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use identity::SessionId;

    fn overview() -> SessionOverviewView {
        let server = ServerId::new();
        let sessions = (0..60)
            .map(|index| {
                let session = SessionKey::new(
                    server,
                    SessionId::try_new(format!("session_{index}")).expect("valid fixture session"),
                );
                SessionRow {
                    selection: SessionSelection::new(server, session).expect("qualified session"),
                    title: format!("Session {index}"),
                    updated_ms: 1,
                    last_execution: None,
                    locality: ServerLocality::Local,
                    freshness: OverviewFreshness::Live,
                    needs_input: false,
                    has_pending_input: false,
                    working: index == 0,
                }
            })
            .collect();
        SessionOverviewView {
            groups: vec![ProjectGroup {
                key: GroupKey {
                    server,
                    project: ProjectId::try_new("project").expect("valid project"),
                    location: "/work/project".into(),
                },
                server,
                location_key: Some(LocationKey::try_new("/work/project").expect("valid location")),
                name: "project".into(),
                location: "/work/project".into(),
                locality: ServerLocality::Local,
                freshness: OverviewFreshness::Live,
                sessions,
            }],
            ..SessionOverviewView::new()
        }
    }

    fn row(
        server: ServerId,
        name: &str,
        locality: ServerLocality,
        working: bool,
        needs_input: bool,
    ) -> SessionRow {
        let session = SessionKey::new(server, SessionId::try_new(name).expect("session"));
        SessionRow {
            selection: SessionSelection::new(server, session).expect("qualified session"),
            title: name.to_owned(),
            updated_ms: 1,
            last_execution: None,
            locality,
            freshness: OverviewFreshness::Live,
            needs_input,
            has_pending_input: false,
            working,
        }
    }

    #[test]
    fn filters_count_local_remote_active_and_needs_input_rows() {
        let local = ServerId::new();
        let remote = ServerId::new();
        let mut view = SessionOverviewView::new();
        view.groups = vec![
            ProjectGroup {
                key: GroupKey {
                    server: local,
                    project: ProjectId::try_new("prj_local").expect("project"),
                    location: "/work/local".into(),
                },
                server: local,
                location_key: Some(LocationKey::try_new("/work/local").expect("location")),
                name: "local".into(),
                location: "/work/local".into(),
                locality: ServerLocality::Local,
                freshness: OverviewFreshness::Live,
                sessions: vec![
                    row(local, "ses_working", ServerLocality::Local, true, false),
                    row(local, "ses_waiting", ServerLocality::Local, false, true),
                ],
            },
            ProjectGroup {
                key: GroupKey {
                    server: remote,
                    project: ProjectId::try_new("prj_remote").expect("project"),
                    location: "/srv/remote".into(),
                },
                server: remote,
                location_key: Some(LocationKey::try_new("/srv/remote").expect("location")),
                name: "remote".into(),
                location: "/srv/remote".into(),
                locality: ServerLocality::Remote,
                freshness: OverviewFreshness::Offline,
                sessions: vec![
                    row(
                        remote,
                        "ses_remote_working",
                        ServerLocality::Remote,
                        true,
                        true,
                    ),
                    row(
                        remote,
                        "ses_remote_idle",
                        ServerLocality::Remote,
                        false,
                        false,
                    ),
                ],
            },
        ];
        let count = |view: &SessionOverviewView| {
            view.groups
                .iter()
                .map(|group| view.filtered_rows(group).len())
                .sum::<usize>()
        };
        for (filter, expected) in [
            (Filter::All, 4),
            (Filter::Local, 2),
            (Filter::Remote, 2),
            (Filter::Active, 2),
            (Filter::NeedsInput, 2),
        ] {
            view.filter = filter;
            assert_eq!(count(&view), expected, "filter {filter:?}");
        }

        view.filter = Filter::All;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).expect("backend");
        terminal
            .draw(|frame| view.render(frame, frame.area(), Focus::Focused))
            .expect("render overview");
        let text: String = (0..24)
            .map(|row| {
                (0..80)
                    .filter_map(|column| terminal.backend().buffer().cell((column, row)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Remotes 2"), "remote filter count: {text}");
        assert!(text.contains("offline"), "stale rows are labeled: {text}");
        assert!(text.contains("remote"), "remote rows are labeled: {text}");
    }

    #[test]
    fn identical_ids_stay_qualified_and_server_paths_keep_their_spelling() {
        let first = ServerId::new();
        let second = ServerId::new();
        let windows = LocationKey::try_new(r"C:\work\same").expect("Windows server path");
        let posix = LocationKey::try_new("/srv/same").expect("POSIX server path");
        let project = ProjectId::try_new("prj_same").expect("project");
        let mut view = SessionOverviewView::new();
        view.groups = vec![
            ProjectGroup {
                key: GroupKey {
                    server: first,
                    project: project.clone(),
                    location: windows.as_str().to_owned(),
                },
                server: first,
                location_key: Some(windows.clone()),
                name: "same".into(),
                location: windows.as_str().to_owned(),
                locality: ServerLocality::Local,
                freshness: OverviewFreshness::Live,
                sessions: vec![row(first, "ses_same", ServerLocality::Local, false, false)],
            },
            ProjectGroup {
                key: GroupKey {
                    server: second,
                    project,
                    location: posix.as_str().to_owned(),
                },
                server: second,
                location_key: Some(posix.clone()),
                name: "same".into(),
                location: posix.as_str().to_owned(),
                locality: ServerLocality::Remote,
                freshness: OverviewFreshness::Live,
                sessions: vec![row(
                    second,
                    "ses_same",
                    ServerLocality::Remote,
                    false,
                    false,
                )],
            },
        ];
        assert_eq!(view.groups[0].location, r"C:\work\same");
        assert_eq!(view.groups[1].location, "/srv/same");
        let targets = view.targets();
        assert_eq!(targets.len(), 2, "both qualified sessions are listed");
        let Target::Session(first_selection) = &targets[0] else {
            panic!("expected a session row");
        };
        let Target::Session(second_selection) = &targets[1] else {
            panic!("expected a session row");
        };
        assert_eq!(first_selection.session().session().as_str(), "ses_same");
        assert_eq!(second_selection.session().session().as_str(), "ses_same");
        assert_ne!(
            first_selection.session().server(),
            second_selection.session().server(),
            "identical raw IDs remain distinct hosts"
        );
        assert!(view.select_session(&SessionKey::new(
            second,
            SessionId::try_new("ses_same").expect("session")
        )));
        assert_eq!(
            view.selected_location(),
            Some((&posix, second)),
            "the exact server path is selected, not a local spelling"
        );
    }

    #[test]
    fn pagination_exposes_sessions_in_bounded_pages() {
        let mut overview = overview();
        overview.repair_selection();
        assert_eq!(overview.targets().len(), 7);
        overview.selected = Some(Target::Control {
            group: overview.groups[0].key.clone(),
            action: WindowAction::More,
        });
        assert_eq!(
            overview.handle_key(KeyEvent::from(KeyCode::Enter)),
            OverviewAction::Moved
        );
        assert_eq!(overview.targets().len(), PAGE_SIZE + 2);
        assert_eq!(
            overview.selected,
            Some(Target::Session(
                overview.groups[0].sessions[COLLAPSED].selection.clone()
            ))
        );
        overview.selected = Some(Target::Control {
            group: overview.groups[0].key.clone(),
            action: WindowAction::Older,
        });
        overview.handle_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(
            overview.selected,
            Some(Target::Session(
                overview.groups[0].sessions[PAGE_SIZE].selection.clone()
            ))
        );
        assert_eq!(overview.targets().len(), PAGE_SIZE + 3);
    }

    #[test]
    fn arrows_navigate_sessions_and_tabs_only_own_arrows_at_the_top() {
        let mut overview = overview();
        overview.repair_selection();
        let first = overview.selected.clone();

        assert!(matches!(
            overview.handle_key(KeyEvent::from(KeyCode::Right)),
            OverviewAction::Open(_)
        ));

        overview.handle_key(KeyEvent::from(KeyCode::Up));
        assert!(overview.tabs_focused);
        let filter = overview.filter;
        overview.handle_key(KeyEvent::from(KeyCode::Right));
        assert_ne!(overview.filter, filter);

        overview.handle_key(KeyEvent::from(KeyCode::Down));
        assert!(!overview.tabs_focused);
        assert_eq!(overview.selected, first);
        overview.handle_key(KeyEvent::from(KeyCode::Down));
        assert_ne!(overview.selected, first);
    }

    #[test]
    fn selecting_a_first_page_session_after_paging_older_lands_in_the_window() {
        let mut overview = overview();
        overview.windows.insert(
            overview.groups[0].key.clone(),
            Window {
                start: PAGE_SIZE,
                expanded: true,
            },
        );
        let session = overview.groups[0].sessions[2].selection.session().clone();
        assert!(overview.select_session(&session));
        let target = Target::Session(
            SessionSelection::new(session.server(), session).expect("qualified session"),
        );
        assert!(
            overview.targets().contains(&target),
            "the selected session is in the visible window"
        );
        assert_eq!(
            overview.selected_index(),
            overview.targets().iter().position(|item| item == &target)
        );
    }

    #[test]
    fn ages_use_the_server_clock_and_refuse_without_one() {
        assert_eq!(age(1_000, Some(61_000)), "1m");
        assert_eq!(age(1_000, None), "—", "no server clock, no invented age");
        assert_eq!(age(1_000, Some(0)), "—");
        assert_eq!(
            age(120_000, Some(61_000)),
            "now",
            "a future stamp clamps to now"
        );
        let server = ServerId::new();
        let mut view = SessionOverviewView::new();
        view.note_server_now(server, 61_000);
        let now_ms = view.server_now_ms(server).expect("clock recorded");
        assert!((60_000..=62_000).contains(&now_ms), "{now_ms}");
        assert_eq!(view.server_now_ms(ServerId::new()), None);
    }

    #[test]
    fn search_filters_titles_and_clearing_restores_every_row() {
        let server = ServerId::new();
        let mut view = SessionOverviewView::new();
        view.groups = vec![ProjectGroup {
            key: GroupKey {
                server,
                project: ProjectId::try_new("project").expect("valid project"),
                location: "/work/project".into(),
            },
            server,
            location_key: Some(LocationKey::try_new("/work/project").expect("valid location")),
            name: "project".into(),
            location: "/work/project".into(),
            locality: ServerLocality::Local,
            freshness: OverviewFreshness::Live,
            sessions: vec![
                row(server, "Alpha", ServerLocality::Local, false, false),
                row(server, "beta", ServerLocality::Local, false, false),
                row(server, "alphabet", ServerLocality::Local, false, false),
            ],
        }];
        let visible = |view: &SessionOverviewView| {
            view.groups
                .iter()
                .map(|group| view.filtered_rows(group).len())
                .sum::<usize>()
        };
        assert_eq!(visible(&view), 3, "an empty query shows every row");
        view.set_search("alpha");
        assert_eq!(
            visible(&view),
            2,
            "matching is a case-insensitive substring"
        );
        view.set_search("");
        assert_eq!(visible(&view), 3, "clearing restores the full list");
    }

    #[test]
    fn search_repairs_a_selection_it_hides() {
        let mut overview = overview();
        overview.repair_selection();
        let hidden = overview.groups[0].sessions[1].selection.clone();
        overview.selected = Some(Target::Session(hidden));
        overview.set_search("Session 0");
        let selected = overview.selected.as_ref().expect("a visible selection");
        assert!(
            overview.targets().contains(selected),
            "the selection moved to a row the search still shows"
        );
    }

    #[test]
    fn opening_an_older_session_selects_its_page_and_exact_identity() {
        let mut overview = overview();
        let session = overview.groups[0].sessions[49].selection.session().clone();
        assert!(overview.select_session(&session));
        assert!(overview.targets().contains(&Target::Session(
            SessionSelection::new(session.server(), session).expect("qualified session")
        )));
        assert!(overview.targets().len() <= PAGE_SIZE + 3);
    }
}
