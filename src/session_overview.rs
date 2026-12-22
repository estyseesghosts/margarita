//! The session list: what needs the reader now, then every project folded.
//!
//! Sessions that wait for an answer, are working, or were used lately come
//! first, whatever project they belong to. Below them each project is one line
//! that opens on demand, and projects nobody touched for a while share one
//! more line. The list keeps its own scroll position, so the mouse wheel moves
//! the view without moving the selection.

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
use crossterm::event::KeyModifiers;
use identity::LocationKey;
use identity::ServerId;
use identity::SessionKey;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Scrollbar;
use ratatui::widgets::ScrollbarOrientation;
use ratatui::widgets::ScrollbarState;
use ratatui::Frame;
use runtime::ExecutionResult;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Sessions the Recent section lists at most.
const RECENT_ROWS: usize = 6;
/// Sessions an opened project shows before its "more" line.
const PROJECT_ROWS: usize = 12;
/// Sessions each press of a "more" line adds.
const PAGE_ROWS: usize = 24;
const HOUR_MS: i64 = 60 * 60 * 1000;
/// A session older than this is found under its project, not under Recent.
const RECENT_AGE_MS: i64 = 3 * 24 * HOUR_MS;
/// A failed session older than this is history rather than current work.
const FAILURE_AGE_MS: i64 = 12 * HOUR_MS;
/// A project with nothing newer than this is folded into the older line.
const QUIET_AGE_MS: i64 = 14 * 24 * HOUR_MS;

/// An overview action for the app's route handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum OverviewAction {
    /// The input did not belong to the overview list.
    Unhandled,
    /// The overview selection, folding or filter changed.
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

const FILTERS: [(Filter, &str); 5] = [
    (Filter::All, "All"),
    (Filter::Local, "Local"),
    (Filter::Remote, "Remotes"),
    (Filter::Active, "Active"),
    (Filter::NeedsInput, "Needs input"),
];

/// One directory. Every local server that works there shares the entry; a
/// remote directory belongs to its own server.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ProjectKey {
    remote: Option<ServerId>,
    location: String,
}

/// Where a session row stands. A session can be listed twice, once among the
/// current work and once in its opened project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Place {
    Current,
    Project,
}

/// A line the reader can select.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Target {
    Session(Place, SessionSelection),
    Project(ProjectKey),
    More(ProjectKey),
    Quiet,
}

/// One line of the list. Indices point into `projects` and its sessions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Entry {
    Blank,
    Heading(&'static str, usize),
    Session {
        place: Place,
        project: usize,
        session: usize,
    },
    Project(usize),
    More {
        project: usize,
        hidden: usize,
    },
    Quiet(usize),
    Empty,
}

#[derive(Clone, Debug)]
struct SessionRow {
    selection: SessionSelection,
    location: Option<LocationKey>,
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
struct Project {
    key: ProjectKey,
    name: String,
    /// Newest first.
    sessions: Vec<SessionRow>,
}

/// What a click on a painted cell means.
#[derive(Clone, Debug)]
enum Hit {
    Filter(Filter),
    Target(Target),
}

/// The session list and the reader's place in it.
#[derive(Default)]
pub(crate) struct SessionOverviewView {
    projects: Vec<Project>,
    filter: Filter,
    /// Case-insensitive text filter over titles and project names.
    search: String,
    selected: Option<Target>,
    /// Position of `selected` among the targets, so a row that disappears
    /// hands the selection to its neighbour instead of the top.
    selected_at: usize,
    /// Tabs take the arrow keys only after Up reaches the top of the list.
    tabs_focused: bool,
    /// Session rows shown per project the reader opened or closed.
    shown: BTreeMap<ProjectKey, usize>,
    quiet_open: bool,
    /// First painted line of the list.
    offset: usize,
    /// The wheel moved the view away from the selection. The next key brings
    /// it back.
    detached: bool,
    /// Click targets of the last painted frame.
    hits: Vec<(Rect, Hit)>,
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
        self.set_projects(merge_projects(overview.projects()));
    }

    fn set_projects(&mut self, projects: Vec<Project>) {
        self.projects = projects;
        self.shown
            .retain(|key, _| self.projects.iter().any(|project| &project.key == key));
        let sessions = || self.projects.iter().flat_map(|project| &project.sessions);
        self.server_clocks
            .retain(|server, _| sessions().any(|row| row.selection.session().server() == *server));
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

    /// Whether the row is known to be older than `limit_ms`. Without a server
    /// clock nothing is known to be old.
    fn older_than(&self, row: &SessionRow, limit_ms: i64) -> bool {
        self.server_now_ms(row.selection.session().server())
            .is_some_and(|now| now.saturating_sub(row.updated_ms) > limit_ms)
    }

    /// Selects the requested exact session, opening its project when it is
    /// not among the current work.
    pub(crate) fn select_session(&mut self, session: &SessionKey) -> bool {
        let Some((project, index)) = self.projects.iter().find_map(|project| {
            project
                .sessions
                .iter()
                .position(|row| row.selection.session() == session)
                .map(|index| (project, index))
        }) else {
            return false;
        };
        let selection = project.sessions[index].selection.clone();
        let key = project.key.clone();
        let quiet = self.is_quiet(project);
        self.filter = Filter::All;
        self.tabs_focused = false;
        self.detached = false;
        let current = Target::Session(Place::Current, selection.clone());
        if self.targets().contains(&current) {
            self.select(current);
            return true;
        }
        self.quiet_open |= quiet;
        let rows = self.shown_rows(&key).max(PROJECT_ROWS).max(index + 1);
        self.shown.insert(key, rows);
        self.select(Target::Session(Place::Project, selection));
        true
    }

    /// Applies a case-insensitive search over titles and project names and
    /// keeps the selection valid. An empty query restores the full list.
    pub(crate) fn set_search(&mut self, query: &str) {
        if self.search != query {
            self.search = query.to_owned();
            self.detached = false;
        }
        self.repair_selection();
    }

    /// Returns the directory and server a new session would use when started
    /// from the selected row.
    #[must_use]
    pub(crate) fn selected_location(&self) -> Option<(&LocationKey, ServerId)> {
        let row = match self.selected.as_ref()? {
            Target::Session(_, selection) => self
                .projects
                .iter()
                .flat_map(|project| &project.sessions)
                .find(|row| row.selection == *selection)?,
            Target::Project(key) | Target::More(key) => {
                let sessions = &self
                    .projects
                    .iter()
                    .find(|project| &project.key == key)?
                    .sessions;
                sessions
                    .iter()
                    .find(|row| row.freshness == OverviewFreshness::Live)
                    .or_else(|| sessions.first())?
            }
            Target::Quiet => return None,
        };
        Some((row.location.as_ref()?, row.selection.session().server()))
    }

    /// Handles filter tabs, selection and folding.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> OverviewAction {
        if !key.modifiers.is_empty()
            && !(key.code == KeyCode::BackTab && key.modifiers == KeyModifiers::SHIFT)
        {
            return OverviewAction::Unhandled;
        }
        let action = if self.tabs_focused {
            self.tab_key(key.code)
        } else {
            self.list_key(key.code)
        };
        if action != OverviewAction::Unhandled {
            self.detached = false;
        }
        action
    }

    fn tab_key(&mut self, code: KeyCode) -> OverviewAction {
        match code {
            KeyCode::Left | KeyCode::BackTab => self.cycle_filter(FILTERS.len() - 1),
            KeyCode::Right | KeyCode::Tab => self.cycle_filter(1),
            KeyCode::Down | KeyCode::Enter | KeyCode::Esc => self.tabs_focused = false,
            _ => return OverviewAction::Unhandled,
        }
        OverviewAction::Moved
    }

    fn list_key(&mut self, code: KeyCode) -> OverviewAction {
        let at_top = self.selected.is_some() && self.selected_at == 0;
        match code {
            KeyCode::Left if self.fold_selected() => {}
            KeyCode::Up | KeyCode::Left if at_top => self.tabs_focused = true,
            KeyCode::Up => return self.move_selection(-1),
            KeyCode::Down => return self.move_selection(1),
            KeyCode::PageUp => return self.move_selection(-10),
            KeyCode::PageDown => return self.move_selection(10),
            KeyCode::Home => return self.move_selection(isize::MIN),
            KeyCode::End => return self.move_selection(isize::MAX),
            KeyCode::Tab => self.cycle_filter(1),
            KeyCode::BackTab => self.cycle_filter(FILTERS.len() - 1),
            KeyCode::Enter | KeyCode::Right => return self.activate_selected(),
            _ => return OverviewAction::Unhandled,
        }
        OverviewAction::Moved
    }

    /// Moves the view without moving the selection. Positive rows scroll
    /// towards the top, as they do in the transcript.
    pub(crate) fn scroll(&mut self, rows: i64) {
        let step = usize::try_from(rows.unsigned_abs()).unwrap_or(usize::MAX);
        self.offset = if rows > 0 {
            self.offset.saturating_sub(step)
        } else {
            self.offset.saturating_add(step)
        };
        self.detached = true;
    }

    /// Acts on the row or tab painted at `at`: a session opens, a project
    /// folds or unfolds, a tab filters.
    pub(crate) fn click(&mut self, at: Position) -> OverviewAction {
        let hit = self
            .hits
            .iter()
            .find(|(area, _)| area.contains(at))
            .map(|(_, hit)| hit.clone());
        match hit {
            Some(Hit::Filter(filter)) => {
                self.set_filter(filter);
                OverviewAction::Moved
            }
            Some(Hit::Target(target)) => {
                self.tabs_focused = false;
                self.select(target);
                self.activate_selected()
            }
            None => OverviewAction::Unhandled,
        }
    }

    fn cycle_filter(&mut self, step: usize) {
        let current = FILTERS
            .iter()
            .position(|(filter, _)| *filter == self.filter)
            .unwrap_or(0);
        self.set_filter(FILTERS[(current + step) % FILTERS.len()].0);
    }

    fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.selected = None;
        self.selected_at = 0;
        self.offset = 0;
        self.detached = false;
        self.repair_selection();
    }

    /// Opens the selected session, or folds or unfolds the selected line.
    fn activate_selected(&mut self) -> OverviewAction {
        match self.selected.clone() {
            Some(Target::Session(_, selection)) => return OverviewAction::Open(selection),
            Some(Target::Project(key)) => {
                let rows = if self.shown_rows(&key) == 0 {
                    PROJECT_ROWS
                } else {
                    0
                };
                self.shown.insert(key, rows);
            }
            Some(Target::More(key)) => {
                let rows = self.shown_rows(&key);
                self.shown.insert(key, rows + PAGE_ROWS);
                // The first added session takes the place of the line.
                self.selected = None;
            }
            Some(Target::Quiet) => self.quiet_open = !self.quiet_open,
            None => return OverviewAction::Unhandled,
        }
        self.repair_selection();
        OverviewAction::Moved
    }

    /// Closes the project the selection is in or on, leaving its line
    /// selected. Returns whether there was one to close.
    fn fold_selected(&mut self) -> bool {
        let key = match &self.selected {
            Some(Target::Session(Place::Project, selection)) => self
                .projects
                .iter()
                .find(|project| {
                    project
                        .sessions
                        .iter()
                        .any(|row| row.selection == *selection)
                })
                .map(|project| project.key.clone()),
            Some(Target::Project(key) | Target::More(key)) => Some(key.clone()),
            _ => None,
        };
        let Some(key) = key.filter(|key| self.shown_rows(key) > 0) else {
            return false;
        };
        self.shown.insert(key.clone(), 0);
        self.select(Target::Project(key));
        true
    }

    /// Session rows an opened project shows; zero when it is folded. A lone
    /// project starts open, since folding it would hide the whole list.
    fn shown_rows(&self, key: &ProjectKey) -> usize {
        self.shown
            .get(key)
            .copied()
            .unwrap_or(if self.projects.len() == 1 {
                PROJECT_ROWS
            } else {
                0
            })
    }

    fn is_quiet(&self, project: &Project) -> bool {
        self.projects.len() > 1
            && project
                .sessions
                .first()
                .is_some_and(|row| self.older_than(row, QUIET_AGE_MS))
    }

    /// Every line of the list, in order.
    fn entries(&self) -> Vec<Entry> {
        let mut waiting = Vec::new();
        let mut working = Vec::new();
        let mut rest = Vec::new();
        for (project, group) in self.projects.iter().enumerate() {
            for (session, row) in group.sessions.iter().enumerate() {
                if !matches_filter(row, self.filter) || !matches_search(group, row, &self.search) {
                    continue;
                }
                if row.needs_input {
                    waiting.push((project, session));
                } else if row.working {
                    working.push((project, session));
                } else {
                    rest.push((project, session));
                }
            }
        }
        for rows in [&mut waiting, &mut working, &mut rest] {
            rows.sort_by_key(|(project, session)| {
                std::cmp::Reverse(self.projects[*project].sessions[*session].updated_ms)
            });
        }

        let mut entries = Vec::new();
        push_section(&mut entries, "Needs you", &waiting);
        push_section(&mut entries, "Working", &working);
        if !self.search.is_empty() {
            push_section(&mut entries, "Matches", &rest);
        } else if matches!(self.filter, Filter::All | Filter::Local | Filter::Remote) {
            if self.projects.len() > 1 {
                rest.retain(|(project, session)| {
                    let row = &self.projects[*project].sessions[*session];
                    let limit = if row.last_execution == Some(ExecutionResult::Failed) {
                        FAILURE_AGE_MS
                    } else {
                        RECENT_AGE_MS
                    };
                    !self.older_than(row, limit)
                });
                rest.truncate(RECENT_ROWS);
                push_section(&mut entries, "Recent", &rest);
            }
            self.push_projects(&mut entries);
        }
        if entries.is_empty() {
            entries.push(Entry::Empty);
        }
        entries
    }

    fn push_projects(&self, entries: &mut Vec<Entry>) {
        let listed: Vec<usize> = (0..self.projects.len())
            .filter(|index| {
                self.projects[*index]
                    .sessions
                    .iter()
                    .any(|row| matches_filter(row, self.filter))
            })
            .collect();
        if listed.is_empty() {
            return;
        }
        let (quiet, lively): (Vec<usize>, Vec<usize>) = listed
            .iter()
            .copied()
            .partition(|index| self.is_quiet(&self.projects[*index]));
        push_gap(entries);
        entries.push(Entry::Heading("Projects", listed.len()));
        for index in lively {
            self.push_project(entries, index);
        }
        if !quiet.is_empty() {
            entries.push(Entry::Quiet(quiet.len()));
            if self.quiet_open {
                for index in quiet {
                    self.push_project(entries, index);
                }
            }
        }
    }

    fn push_project(&self, entries: &mut Vec<Entry>, project: usize) {
        let group = &self.projects[project];
        entries.push(Entry::Project(project));
        let shown = self.shown_rows(&group.key);
        if shown == 0 {
            return;
        }
        let rows: Vec<usize> = (0..group.sessions.len())
            .filter(|session| matches_filter(&group.sessions[*session], self.filter))
            .collect();
        entries.extend(rows.iter().take(shown).map(|session| Entry::Session {
            place: Place::Project,
            project,
            session: *session,
        }));
        if rows.len() > shown {
            entries.push(Entry::More {
                project,
                hidden: rows.len() - shown,
            });
        }
    }

    fn target(&self, entry: &Entry) -> Option<Target> {
        match *entry {
            Entry::Session {
                place,
                project,
                session,
            } => Some(Target::Session(
                place,
                self.projects[project].sessions[session].selection.clone(),
            )),
            Entry::Project(project) => Some(Target::Project(self.projects[project].key.clone())),
            Entry::More { project, .. } => Some(Target::More(self.projects[project].key.clone())),
            Entry::Quiet(_) => Some(Target::Quiet),
            Entry::Blank | Entry::Heading(..) | Entry::Empty => None,
        }
    }

    fn targets(&self) -> Vec<Target> {
        self.entries()
            .iter()
            .filter_map(|entry| self.target(entry))
            .collect()
    }

    fn select(&mut self, target: Target) {
        self.selected = Some(target);
        self.repair_selection();
    }

    /// Keeps the selection on a listed row. A session that moved between the
    /// current work and its project is followed; otherwise the row now in the
    /// same position takes over.
    fn repair_selection(&mut self) {
        let targets = self.targets();
        let found = self.selected.as_ref().and_then(|selected| {
            targets
                .iter()
                .position(|target| target == selected)
                .or_else(|| {
                    let Target::Session(_, wanted) = selected else {
                        return None;
                    };
                    targets.iter().position(
                        |target| matches!(target, Target::Session(_, other) if other == wanted),
                    )
                })
        });
        self.selected_at = found.unwrap_or(self.selected_at.min(targets.len().saturating_sub(1)));
        self.selected = targets.get(self.selected_at).cloned();
    }

    fn move_selection(&mut self, step: isize) -> OverviewAction {
        let targets = self.targets();
        if targets.is_empty() {
            return OverviewAction::Unhandled;
        }
        self.selected_at = self
            .selected_at
            .saturating_add_signed(step)
            .min(targets.len() - 1);
        self.selected = targets.get(self.selected_at).cloned();
        OverviewAction::Moved
    }

    /// Draws the tabs, which stay in place, and the visible part of the list.
    pub(crate) fn render(&mut self, frame: &mut Frame<'_>, area: Rect, focused: Focus) {
        self.hits.clear();
        if area.is_empty() {
            return;
        }
        let width = area.width.saturating_sub(2);
        self.render_tabs(frame, Rect::new(area.x, area.y, area.width, 1));
        let header = area.height.min(2);
        let list = Rect::new(
            area.x,
            area.y + header,
            area.width.saturating_sub(1),
            area.height - header,
        );
        if list.is_empty() {
            return;
        }
        let entries = self.entries();
        let height = usize::from(list.height);
        self.place_view(&entries, height);
        let visible = entries.iter().skip(self.offset).take(height);
        for (y, entry) in (list.y..).zip(visible) {
            let target = self.target(entry);
            let selected =
                focused == Focus::Focused && !self.tabs_focused && target == self.selected;
            let row = Rect::new(list.x, y, list.width, 1);
            frame.render_widget(self.line(entry, width, selected), row);
            if let Some(target) = target {
                self.hits.push((row, Hit::Target(target)));
            }
        }
        if entries.len() > height && area.width > 1 {
            let mut state = ScrollbarState::new(entries.len() - height + 1)
                .viewport_content_length(height)
                .position(self.offset);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None),
                Rect::new(area.x, list.y, area.width, list.height),
                &mut state,
            );
        }
    }

    /// Clamps the scroll position and, unless the wheel moved the view away,
    /// brings the selection into it together with the heading above it.
    fn place_view(&mut self, entries: &[Entry], height: usize) {
        if !self.detached {
            let selected = entries
                .iter()
                .position(|entry| self.selected.is_some() && self.target(entry) == self.selected);
            if let Some(selected) = selected {
                let above = entries[..selected]
                    .iter()
                    .rev()
                    .take_while(|entry| matches!(entry, Entry::Blank | Entry::Heading(..)))
                    .count();
                let first = selected - above.min(height - 1);
                if first < self.offset {
                    self.offset = first;
                }
                if selected >= self.offset + height {
                    self.offset = selected + 1 - height;
                }
            }
        }
        self.offset = self.offset.min(entries.len().saturating_sub(height));
    }

    fn render_tabs(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let gap = if area.width < 60 { 1 } else { 2 };
        let mut spans = vec![Span::raw(" ")];
        let mut x = area.x.saturating_add(1);
        for (filter, label) in FILTERS {
            let count = self
                .projects
                .iter()
                .flat_map(|project| project.sessions.iter().map(move |row| (project, row)))
                .filter(|(project, row)| {
                    matches_filter(row, filter) && matches_search(project, row, &self.search)
                })
                .count();
            let active = self.filter == filter;
            let text = if active {
                format!("[{label} {count}]")
            } else {
                format!("{label} {count}")
            };
            let mut style = Style::default().fg(if active {
                margarita_ui::theme::PERMISSION
            } else {
                margarita_ui::theme::DIM
            });
            if active && self.tabs_focused {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let cells = u16::try_from(text.width()).unwrap_or(u16::MAX);
            let hit = Rect::new(x, area.y, cells, 1).intersection(area);
            self.hits.push((hit, Hit::Filter(filter)));
            x = x.saturating_add(cells).saturating_add(gap);
            spans.push(Span::styled(text, style));
            spans.push(Span::raw(" ".repeat(usize::from(gap))));
        }
        if !self.search.is_empty() {
            spans.push(Span::styled(
                format!("/{}", self.search),
                Style::default().fg(margarita_ui::theme::TEXT_STRONG),
            ));
        }
        frame.render_widget(Line::from(spans), area);
    }

    fn line(&self, entry: &Entry, width: u16, selected: bool) -> Line<'static> {
        let dim = Style::default().fg(margarita_ui::theme::DIM);
        let strong = Style::default()
            .fg(margarita_ui::theme::TEXT_STRONG)
            .add_modifier(Modifier::BOLD);
        let marker = Span::styled(
            if selected { " ❯ " } else { "   " },
            Style::default().fg(margarita_ui::theme::PERMISSION),
        );
        match *entry {
            Entry::Blank => Line::default(),
            Entry::Empty => Line::styled(" No sessions here", dim),
            Entry::Heading(title, count) => Line::from(vec![
                Span::styled(format!(" {title}"), strong),
                Span::styled(format!(" {count}"), dim),
            ]),
            Entry::Quiet(count) => {
                let arrow = if self.quiet_open { "▾" } else { "▸" };
                Line::from(vec![
                    marker,
                    Span::styled(format!("{arrow} {count} older projects"), dim),
                ])
            }
            Entry::More { hidden, .. } => Line::from(vec![
                marker,
                Span::styled(format!("    … {hidden} more"), dim),
            ]),
            Entry::Project(index) => {
                let project = &self.projects[index];
                let arrow = if self.shown_rows(&project.key) > 0 {
                    "▾ "
                } else {
                    "▸ "
                };
                let newest = &project.sessions[0];
                let count = project
                    .sessions
                    .iter()
                    .filter(|row| matches_filter(row, self.filter))
                    .count();
                let noun = if count == 1 { "session" } else { "sessions" };
                let age = age(
                    newest.updated_ms,
                    self.server_now_ms(newest.selection.session().server()),
                );
                columns(
                    vec![marker, Span::styled(arrow, dim)],
                    Cell::new(project.name.clone(), strong),
                    Cell::new(shorten_path(&project.key.location, PLACE_CELLS), dim),
                    Cell::new(format!("{count} {noun} · {age}"), dim),
                    &age,
                    width,
                )
            }
            Entry::Session {
                place,
                project,
                session,
            } => {
                let project = &self.projects[project];
                let row = &project.sessions[session];
                let (state, color) = session_state(row);
                let age = age(
                    row.updated_ms,
                    self.server_now_ms(row.selection.session().server()),
                );
                let status = match state {
                    Some(state) => format!("{state} · {age}"),
                    None => age.clone(),
                };
                let mut owner = match place {
                    Place::Current => project.name.clone(),
                    Place::Project => String::new(),
                };
                if row.locality == ServerLocality::Remote && place == Place::Current {
                    owner.push_str(" (remote)");
                }
                let indent = if place == Place::Project { "  " } else { "" };
                let status_style = if row.needs_input {
                    Style::default().fg(margarita_ui::theme::WARNING)
                } else {
                    dim
                };
                columns(
                    vec![
                        marker,
                        Span::raw(indent),
                        Span::styled("● ", Style::default().fg(color)),
                    ],
                    Cell::new(row.title.clone(), Style::default()),
                    Cell::new(owner, dim),
                    Cell::new(status, status_style),
                    &age,
                    width,
                )
            }
        }
    }
}

/// Cells of the middle column, which names a project or its directory.
const PLACE_CELLS: usize = 24;
/// Cells of the right column, which holds state and age.
const STATUS_CELLS: usize = 20;

struct Cell {
    text: String,
    style: Style,
}

impl Cell {
    fn new(text: String, style: Style) -> Self {
        Self { text, style }
    }

    /// The cell cut or padded to exactly `width` cells.
    fn fill(self, width: usize) -> Span<'static> {
        let text = truncate_cells(&self.text, width);
        let padding = width.saturating_sub(text.width());
        Span::styled(format!("{text}{}", " ".repeat(padding)), self.style)
    }
}

/// Lays one row out as title, place and status. A narrow list drops the
/// place first, then keeps only the age, then only the title.
fn columns(
    mut spans: Vec<Span<'static>>,
    title: Cell,
    place: Cell,
    status: Cell,
    age: &str,
    width: u16,
) -> Line<'static> {
    let width = usize::from(width);
    let lead: usize = spans.iter().map(|span| span.content.width()).sum();
    let room = width.saturating_sub(lead);
    if room >= 40 + PLACE_CELLS + STATUS_CELLS {
        spans.push(title.fill(room - PLACE_CELLS - STATUS_CELLS - 2));
        spans.push(Span::raw(" "));
        spans.push(place.fill(PLACE_CELLS));
        spans.push(Span::raw(" "));
        spans.push(status.fill(STATUS_CELLS));
    } else if room >= 18 + STATUS_CELLS {
        spans.push(title.fill(room - STATUS_CELLS - 1));
        spans.push(Span::raw(" "));
        spans.push(status.fill(STATUS_CELLS));
    } else if room >= 20 {
        spans.push(title.fill(room - 5));
        spans.push(Span::raw(" "));
        spans.push(Cell::new(age.to_owned(), status.style).fill(4));
    } else {
        spans.push(title.fill(room));
    }
    Line::from(spans)
}

fn push_gap(entries: &mut Vec<Entry>) {
    if !entries.is_empty() {
        entries.push(Entry::Blank);
    }
}

fn push_section(entries: &mut Vec<Entry>, title: &'static str, rows: &[(usize, usize)]) {
    if rows.is_empty() {
        return;
    }
    push_gap(entries);
    entries.push(Entry::Heading(title, rows.len()));
    entries.extend(rows.iter().map(|(project, session)| Entry::Session {
        place: Place::Current,
        project: *project,
        session: *session,
    }));
}

/// Joins the servers' projects by directory, newest activity first. Archived
/// sessions and child agents are left out.
fn merge_projects<'a>(projects: impl Iterator<Item = &'a OverviewProject>) -> Vec<Project> {
    let mut merged: BTreeMap<ProjectKey, Vec<SessionRow>> = BTreeMap::new();
    for project in projects {
        let location = LocationKey::try_new(project.location.clone()).ok();
        let rows: Vec<SessionRow> = project
            .sessions
            .iter()
            .filter(|session| !session.archived && session.parent.is_none())
            .map(|session| session_row(session, location.as_ref()))
            .collect();
        if rows.is_empty() {
            continue;
        }
        let trimmed = project.location.trim_end_matches(['/', '\\']);
        let key = ProjectKey {
            remote: (project.locality == ServerLocality::Remote).then_some(project.server),
            location: safe_text(if trimmed.is_empty() {
                &project.location
            } else {
                trimmed
            }),
        };
        merged.entry(key).or_default().extend(rows);
    }
    let mut merged: Vec<Project> = merged
        .into_iter()
        .map(|(key, mut sessions)| {
            sessions.sort_by(|left, right| {
                right.updated_ms.cmp(&left.updated_ms).then_with(|| {
                    let id = |row: &SessionRow| row.selection.session().session().clone();
                    id(left).as_str().cmp(id(right).as_str())
                })
            });
            Project {
                name: last_parts(&key.location, 1),
                key,
                sessions,
            }
        })
        .collect();
    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    for project in &merged {
        *names.entry(project.name.clone()).or_default() += 1;
    }
    for project in &mut merged {
        if names[&project.name] > 1 {
            project.name = last_parts(&project.key.location, 2);
        }
    }
    merged.sort_by_key(|project| std::cmp::Reverse(project.sessions[0].updated_ms));
    merged
}

fn session_row(session: &OverviewSession, location: Option<&LocationKey>) -> SessionRow {
    SessionRow {
        selection: SessionSelection::new(session.key.server(), session.key.clone())
            .expect("overview session keys carry the owning server"),
        location: location.cloned(),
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

fn matches_search(project: &Project, row: &SessionRow, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    row.title.to_lowercase().contains(&query) || project.name.to_lowercase().contains(&query)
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

/// The word and dot colour for a session's state. An idle session has no
/// word: its age says enough.
fn session_state(row: &SessionRow) -> (Option<&'static str>, ratatui::style::Color) {
    if row.needs_input {
        (Some("needs input"), margarita_ui::theme::WARNING)
    } else if row.has_pending_input {
        (Some("input pending"), margarita_ui::theme::DIM)
    } else if row.working {
        (Some("working"), margarita_ui::theme::BACKGROUND_WORK)
    } else if row.freshness != OverviewFreshness::Live {
        (Some("offline"), margarita_ui::theme::DIM)
    } else {
        match row.last_execution {
            Some(ExecutionResult::Failed) => (Some("failed"), margarita_ui::theme::ERROR),
            Some(ExecutionResult::Interrupted) => (Some("interrupted"), margarita_ui::theme::DIM),
            _ => (None, margarita_ui::theme::DIM),
        }
    }
}

/// The last `count` components of a path in either spelling.
fn last_parts(location: &str, count: usize) -> String {
    let parts: Vec<&str> = location
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return location.to_owned();
    }
    parts[parts.len().saturating_sub(count)..].join("/")
}

/// A path cut from the left, since its end is what tells two apart.
fn shorten_path(location: &str, width: usize) -> String {
    if location.width() <= width {
        return location.to_owned();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 1;
    for grapheme in location.graphemes(true).rev() {
        used += grapheme.width();
        if used > width {
            break;
        }
        kept.push(grapheme);
    }
    kept.push("…");
    kept.reverse();
    kept.concat()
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
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    const NOW: i64 = 1_800_000_000_000;

    fn row(server: ServerId, name: &str, hours_ago: i64) -> SessionRow {
        let session = SessionKey::new(server, SessionId::try_new(name).expect("session"));
        SessionRow {
            selection: SessionSelection::new(server, session).expect("qualified session"),
            location: None,
            title: name.to_owned(),
            updated_ms: NOW - hours_ago * HOUR_MS,
            last_execution: None,
            locality: ServerLocality::Local,
            freshness: OverviewFreshness::Live,
            needs_input: false,
            has_pending_input: false,
            working: false,
        }
    }

    fn project(location: &str, sessions: Vec<SessionRow>) -> Project {
        let key = LocationKey::try_new(location).expect("location");
        Project {
            key: ProjectKey {
                remote: None,
                location: location.to_owned(),
            },
            name: last_parts(location, 1),
            sessions: sessions
                .into_iter()
                .map(|row| SessionRow {
                    location: Some(key.clone()),
                    ..row
                })
                .collect(),
        }
    }

    fn view(server: ServerId, projects: Vec<Project>) -> SessionOverviewView {
        let mut view = SessionOverviewView::new();
        view.set_projects(projects);
        view.note_server_now(server, NOW);
        view.repair_selection();
        view
    }

    /// Two busy projects, one long one, and one untouched for a month.
    fn busy(server: ServerId) -> SessionOverviewView {
        let mut asks = row(server, "asks", 5);
        asks.needs_input = true;
        let mut works = row(server, "works", 1);
        works.working = true;
        let mut broke = row(server, "broke-long-ago", 30);
        broke.last_execution = Some(ExecutionResult::Failed);
        let mut broke_now = row(server, "broke-just-now", 2);
        broke_now.last_execution = Some(ExecutionResult::Failed);
        view(
            server,
            vec![
                project("/w/one", vec![works, broke_now, asks, broke]),
                project(
                    "/w/long",
                    (0..60)
                        .map(|index| row(server, &format!("long-{index:02}"), 3 + index * 4))
                        .collect(),
                ),
                project("/w/ancient", vec![row(server, "relic", 24 * 40)]),
            ],
        )
    }

    fn paint(view: &mut SessionOverviewView, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("backend");
        terminal
            .draw(|frame| view.render(frame, frame.area(), Focus::Focused))
            .expect("render overview");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .filter_map(|x| buffer.cell((x, y)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn press(view: &mut SessionOverviewView, code: KeyCode) -> OverviewAction {
        view.handle_key(KeyEvent::from(code))
    }

    fn line_of(lines: &[String], text: &str) -> u16 {
        let index = lines.iter().position(|line| line.contains(text));
        u16::try_from(index.unwrap_or_else(|| panic!("no {text} in {lines:#?}"))).expect("row")
    }

    #[test]
    fn current_work_comes_first_and_projects_are_folded() {
        let mut view = busy(ServerId::new());
        let lines = paint(&mut view, 100, 30);
        let order: Vec<u16> = [
            "Needs you 1",
            "● asks",
            "Working 1",
            "● works",
            "Recent 6",
            "● broke-just-now",
            "● long-00",
            "Projects 3",
            "▸ one",
            "▸ long",
            "▸ 1 older projects",
        ]
        .iter()
        .map(|text| line_of(&lines, text))
        .collect();
        assert!(order.is_sorted(), "{order:?} {lines:#?}");
        let text = lines.join("\n");
        assert!(!text.contains("broke-long-ago"), "old failures: {text}");
        assert!(
            !text.contains("relic") && !text.contains("ancient"),
            "{text}"
        );
        assert!(text.contains("60 sessions · 3h"), "{text}");
    }

    #[test]
    fn a_lone_project_starts_open_without_repeating_its_sessions() {
        let server = ServerId::new();
        let sessions = (0..5)
            .map(|index| row(server, &format!("s{index}"), index))
            .collect();
        let mut view = view(server, vec![project("/w/only", sessions)]);
        let text = paint(&mut view, 80, 20).join("\n");
        assert!(!text.contains("Recent"), "{text}");
        assert_eq!(text.matches("● s3").count(), 1, "{text}");
    }

    #[test]
    fn the_wheel_moves_the_view_and_a_key_returns_to_the_selection() {
        let mut view = busy(ServerId::new());
        // The last column is the scrollbar, which moves on its own.
        let paint = |view: &mut SessionOverviewView, width, height| -> Vec<String> {
            let mut lines = paint(view, width, height);
            for line in &mut lines {
                *line = line.trim_end_matches(['█', '║']).trim_end().to_owned();
            }
            lines
        };
        let top = paint(&mut view, 80, 10);
        let selected = view.selected.clone();
        view.scroll(-3);
        let down = paint(&mut view, 80, 10);
        assert_eq!(down[2..7], top[5..10], "three lines down");
        assert_eq!(down[0], top[0], "the tabs stay in place");
        assert_eq!(view.selected, selected);
        // Data arriving while reading must not throw the reader back.
        view.set_projects(view.projects.clone());
        assert_eq!(paint(&mut view, 80, 10), down);
        view.scroll(-10_000);
        let end = paint(&mut view, 80, 10);
        assert!(end[9].contains("older projects"), "{end:#?}");
        view.scroll(3);
        assert_ne!(paint(&mut view, 80, 10), end, "one notch up moves at once");
        view.scroll(10_000);
        assert_eq!(paint(&mut view, 80, 10), top);
        view.scroll(-10_000);
        press(&mut view, KeyCode::Down);
        let lines = paint(&mut view, 80, 10);
        assert!(lines.iter().any(|line| line.contains('❯')), "{lines:#?}");
    }

    #[test]
    fn every_target_can_be_reached_and_is_visible_when_selected() {
        let mut view = busy(ServerId::new());
        for key in ["/w/one", "/w/long"] {
            view.shown.insert(
                ProjectKey {
                    remote: None,
                    location: key.to_owned(),
                },
                40,
            );
        }
        let targets = view.targets();
        for code in [KeyCode::Down, KeyCode::Up] {
            let mut seen = vec![view.selected.clone().expect("selected")];
            for _ in 1..targets.len() {
                press(&mut view, code);
                let lines = paint(&mut view, 60, 9);
                assert_eq!(
                    lines.iter().filter(|line| line.contains('❯')).count(),
                    1,
                    "{lines:#?}"
                );
                seen.push(view.selected.clone().expect("selected"));
            }
            if code == KeyCode::Up {
                seen.reverse();
            }
            assert_eq!(seen, targets);
        }
        press(&mut view, KeyCode::End);
        assert_eq!(view.selected.as_ref(), targets.last());
        press(&mut view, KeyCode::Home);
        assert_eq!(view.selected.as_ref(), targets.first());
    }

    #[test]
    fn clicks_act_on_the_row_that_was_painted() {
        let mut view = busy(ServerId::new());
        let lines = paint(&mut view, 90, 30);
        let y = line_of(&lines, "▸ long");
        assert_eq!(view.click(Position::new(20, y)), OverviewAction::Moved);
        let open = paint(&mut view, 90, 40);
        assert!(open.join("\n").contains("▾ long"), "{open:#?}");
        let y = line_of(&open, "… 48 more");
        view.click(Position::new(12, y));
        assert!(
            matches!(&view.selected, Some(Target::Session(Place::Project, chosen))
                if chosen.session().session().as_str() == "long-12"),
            "{:?}",
            view.selected
        );
        view.scroll(10_000);
        let lines = paint(&mut view, 90, 30);
        let y = line_of(&lines, "● works");
        assert!(matches!(
            view.click(Position::new(30, y)),
            OverviewAction::Open(selection) if selection.session().session().as_str() == "works"
        ));
        let heading = line_of(&lines, "Working 1");
        assert_eq!(
            view.click(Position::new(3, heading)),
            OverviewAction::Unhandled
        );
        let tab = u16::try_from(lines[0].find("Active").expect("tab")).expect("column");
        assert_eq!(view.click(Position::new(tab, 0)), OverviewAction::Moved);
        assert_eq!(view.filter, Filter::Active);
        let text = paint(&mut view, 90, 30).join("\n");
        assert!(
            text.contains("● works") && !text.contains("Projects"),
            "{text}"
        );
    }

    #[test]
    fn left_folds_a_project_and_the_top_row_leads_to_the_tabs() {
        let mut view = busy(ServerId::new());
        let session = view.projects[1].sessions[49].selection.session().clone();
        assert!(view.select_session(&session));
        assert_eq!(press(&mut view, KeyCode::Left), OverviewAction::Moved);
        assert!(matches!(&view.selected, Some(Target::Project(key)) if key.location == "/w/long"));
        assert_eq!(press(&mut view, KeyCode::Right), OverviewAction::Moved);
        press(&mut view, KeyCode::Home);
        press(&mut view, KeyCode::Up);
        assert!(view.tabs_focused);
        press(&mut view, KeyCode::Right);
        assert_eq!(view.filter, Filter::Local);
        press(&mut view, KeyCode::Down);
        assert!(!view.tabs_focused);
        assert!(matches!(
            press(&mut view, KeyCode::Enter),
            OverviewAction::Open(_)
        ));
    }

    #[test]
    fn selecting_any_session_lists_it() {
        let mut view = busy(ServerId::new());
        let all: Vec<SessionSelection> = view
            .projects
            .iter()
            .flat_map(|project| project.sessions.iter().map(|row| row.selection.clone()))
            .collect();
        for wanted in all {
            assert!(view.select_session(wanted.session()));
            assert!(
                matches!(&view.selected, Some(Target::Session(_, chosen)) if *chosen == wanted),
                "{wanted:?} became {:?}",
                view.selected
            );
        }
        assert!(!view.select_session(&SessionKey::new(
            ServerId::new(),
            SessionId::try_new("elsewhere").expect("session")
        )));
    }

    #[test]
    fn a_vanished_row_hands_the_selection_to_its_neighbour() {
        let mut view = busy(ServerId::new());
        press(&mut view, KeyCode::Down);
        press(&mut view, KeyCode::Down);
        let mut projects = view.projects.clone();
        projects[0]
            .sessions
            .retain(|row| row.title != "broke-just-now");
        let next = view.targets()[3].clone();
        view.set_projects(projects);
        assert_eq!(view.selected, Some(next));
    }

    #[test]
    fn search_matches_titles_and_project_names_and_keeps_a_selection() {
        let mut view = busy(ServerId::new());
        view.set_search("LONG-1");
        assert_eq!(view.targets().len(), 10);
        view.set_search("one");
        assert_eq!(view.targets().len(), 4, "every session of the project");
        assert!(view
            .targets()
            .contains(view.selected.as_ref().expect("selected")));
        view.set_search("nothing like this");
        assert!(view.selected.is_none());
        assert!(paint(&mut view, 80, 10)
            .join("\n")
            .contains("No sessions here"));
        view.set_search("");
        assert!(view.selected.is_some());
    }

    #[test]
    fn one_directory_is_one_project_and_new_sessions_keep_the_exact_server() {
        let (first, second, far) = (ServerId::new(), ServerId::new(), ServerId::new());
        let source = |server: ServerId, location: &str, locality, ms: i64| {
            let session = SessionKey::new(server, SessionId::try_new("ses_same").expect("session"));
            let project = identity::ProjectId::try_new("prj").expect("project");
            OverviewProject {
                server,
                project_id: project.clone(),
                location: location.to_owned(),
                sessions: vec![test_session(session, project, location, locality, ms)],
                freshness: OverviewFreshness::Live,
                locality,
            }
        };
        let sources = [
            source(first, "/srv/same", ServerLocality::Local, 3),
            source(second, "/srv/same/", ServerLocality::Local, 2),
            source(far, "/srv/same", ServerLocality::Remote, 1),
        ];
        let mut view = SessionOverviewView::new();
        view.set_projects(merge_projects(sources.iter()));
        assert_eq!(view.projects.len(), 2, "local servers share a directory");
        assert_eq!(view.projects[0].sessions.len(), 2);
        for source in &sources {
            assert!(view.select_session(&source.sessions[0].key));
            let (location, server) = view.selected_location().expect("location");
            assert_eq!(
                (location.as_str(), server),
                (source.location.as_str(), source.server)
            );
        }
    }

    fn test_session(
        key: SessionKey,
        project_id: identity::ProjectId,
        location: &str,
        locality: ServerLocality,
        updated_ms: i64,
    ) -> OverviewSession {
        OverviewSession {
            key,
            title: "same".to_owned(),
            project_id,
            location: location.to_owned(),
            parent: None,
            child_count: 0,
            busy_descendant_count: 0,
            activity: runtime::SessionActivity::Idle,
            last_execution: None,
            updated_ms,
            pending_input: Default::default(),
            queued: client_core::QueuedMessages::NotLoaded,
            running_jobs: None,
            archived: false,
            locality,
            freshness: OverviewFreshness::Live,
        }
    }

    #[test]
    fn narrow_lists_never_overflow_their_area() {
        let mut view = busy(ServerId::new());
        for width in [1, 2, 8, 20, 30, 45, 70, 120] {
            for height in [1, 2, 3, 12] {
                let lines = paint(&mut view, width, height);
                assert_eq!(lines.len(), usize::from(height));
            }
        }
    }

    #[test]
    fn ages_use_the_server_clock_and_refuse_without_one() {
        assert_eq!(age(1_000, Some(61_000)), "1m");
        assert_eq!(age(1_000, None), "—", "no server clock, no invented age");
        assert_eq!(age(1_000, Some(0)), "—");
        assert_eq!(age(120_000, Some(61_000)), "now", "a future stamp is now");
        let server = ServerId::new();
        let mut view = SessionOverviewView::new();
        view.note_server_now(server, 61_000);
        let now_ms = view.server_now_ms(server).expect("clock recorded");
        assert!((60_000..=62_000).contains(&now_ms), "{now_ms}");
        assert_eq!(view.server_now_ms(ServerId::new()), None);
    }
}
