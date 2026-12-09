//! Bounded prompt-history picker over the portable prompt history.

use client_core::PromptHistory;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::Clear;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::editor::Editor;

/// Which key the picker consumed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryAction {
    /// The key did not belong to the picker.
    Unhandled,
    /// The selection or query moved; nothing else happened.
    Moved,
    /// The chosen entry should replace the composer text.
    Accept,
    /// The picker should close.
    Cancel,
}

/// A bounded list of accepted prompts for one session.
pub struct HistoryView {
    entries: Vec<String>,
    history: PromptHistory,
    selected: usize,
    query: Editor,
    title: String,
}

impl HistoryView {
    /// Builds the picker from canonical user prompts, oldest first.
    #[must_use]
    pub fn new(entries: Vec<String>, title: String) -> Self {
        let entries: Vec<String> = entries
            .into_iter()
            .filter(|entry| !entry.trim().is_empty())
            .collect();
        let history = PromptHistory::new(entries.clone());
        let selected = entries.len().saturating_sub(1);
        Self {
            entries,
            history,
            selected,
            query: Editor::new(),
            title,
        }
    }

    /// Matching entries in history order.
    fn shown(&self) -> Vec<usize> {
        let query = self.query.text().to_lowercase();
        if query.is_empty() {
            return (0..self.entries.len()).collect();
        }
        let matched = self.history.search(&query);
        (0..self.entries.len())
            .filter(|index| matched.iter().any(|entry| entry == &self.entries[*index]))
            .collect()
    }

    /// The selected prompt, if any row is selected.
    #[must_use]
    pub fn selected(&self) -> Option<&str> {
        let shown = self.shown();
        let position = shown.iter().position(|index| *index == self.selected)?;
        self.entries.get(shown[position]).map(String::as_str)
    }

    /// Handles one key without sending anything.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> HistoryAction {
        if key.modifiers.intersects(
            crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
        ) {
            return HistoryAction::Unhandled;
        }
        let shown = self.shown();
        match key.code {
            crossterm::event::KeyCode::Up if !shown.is_empty() => {
                let position = shown
                    .iter()
                    .position(|index| *index == self.selected)
                    .unwrap_or(0);
                self.selected = shown[position.saturating_sub(1)];
                HistoryAction::Moved
            }
            crossterm::event::KeyCode::Down if !shown.is_empty() => {
                let position = shown
                    .iter()
                    .position(|index| *index == self.selected)
                    .unwrap_or(0);
                self.selected = shown[(position + 1).min(shown.len() - 1)];
                HistoryAction::Moved
            }
            crossterm::event::KeyCode::Enter if self.selected().is_some() => HistoryAction::Accept,
            crossterm::event::KeyCode::Enter => HistoryAction::Moved,
            crossterm::event::KeyCode::Esc => HistoryAction::Cancel,
            crossterm::event::KeyCode::Backspace => {
                self.query.backspace();
                self.reconcile();
                HistoryAction::Moved
            }
            crossterm::event::KeyCode::Delete => {
                self.query.delete();
                self.reconcile();
                HistoryAction::Moved
            }
            crossterm::event::KeyCode::Char(character) if !character.is_control() => {
                self.query.insert(character.encode_utf8(&mut [0; 4]));
                self.reconcile();
                HistoryAction::Moved
            }
            _ => HistoryAction::Unhandled,
        }
    }

    fn reconcile(&mut self) {
        if self.selected().is_none() {
            if let Some(first) = self.shown().first() {
                self.selected = *first;
            }
        }
    }

    /// Inserts pasted text into whatever is accepting text.
    pub fn insert_query(&mut self, text: &str) {
        let text = text.replace(['\n', '\r', '\t'], " ");
        if self.query.insert(&text) {
            self.reconcile();
        }
    }

    /// Paints a centered, bounded list. Nothing outside it is touched.
    pub fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.width < 8 || area.height < 4 {
            return;
        }
        let width = area.width.min(64);
        let height = area.height.min(14);
        let modal = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, modal);
        let block = Block::new()
            .borders(Borders::ALL)
            .title(format!(" History · {} ", self.title))
            .border_style(crate::theme::PERMISSION);
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
        if inner.height < 3 || inner.width == 0 {
            return;
        }
        frame.render_widget(
            Line::from(vec![
                Span::styled(" ❯ ", Style::default().fg(crate::theme::ACCENT)),
                Span::raw(crate::app::draw::safe_text(self.query.text())),
                Span::styled(
                    if self.query.text().is_empty() {
                        " type to filter"
                    } else {
                        ""
                    },
                    Style::default().fg(crate::theme::DIM),
                ),
            ]),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        let rows = inner.height.saturating_sub(2);
        let list_area = Rect::new(inner.x, inner.y.saturating_add(1), inner.width, rows);
        let shown = self.shown();
        if shown.is_empty() {
            frame.render_widget(
                Paragraph::new("No accepted prompt matches this filter."),
                list_area,
            );
        } else {
            let items: Vec<ListItem<'_>> = shown
                .iter()
                .map(|index| {
                    ListItem::new(Line::from(crate::app::draw::safe_text(
                        &self.entries[*index],
                    )))
                })
                .collect();
            let mut state = ListState::default();
            state.select(shown.iter().position(|index| *index == self.selected));
            frame.render_stateful_widget(
                List::new(items).highlight_symbol("› ").highlight_style(
                    Style::default()
                        .fg(crate::theme::INVERSE_TEXT)
                        .bg(crate::theme::PERMISSION),
                ),
                list_area,
                &mut state,
            );
        }
        frame.render_widget(
            Line::from(" Esc Close  ↑/↓ Move  Type Filter  Enter Use ").fg(crate::theme::DIM),
            Rect::new(
                inner.x,
                inner.y + inner.height.saturating_sub(1),
                inner.width,
                1,
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;

    use super::HistoryAction;
    use super::HistoryView;

    fn view() -> HistoryView {
        HistoryView::new(
            vec![
                "first question".to_owned(),
                "second question".to_owned(),
                "日本語の質問".to_owned(),
            ],
            "fixture".to_owned(),
        )
    }

    fn text(view: &mut HistoryView, text: &str) {
        for character in text.chars() {
            view.handle_key(KeyEvent::from(KeyCode::Char(character)));
        }
    }

    #[test]
    fn a_tiny_terminal_keeps_the_escape_hint_without_underflowing() {
        let view = self::view();
        for (width, height) in [(24, 8), (12, 5), (8, 4), (7, 3), (1, 1)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                    .expect("history backend");
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("render bounded history");
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).expect("backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("render history");
        let text: String = (0..8)
            .map(|row| {
                (0..24)
                    .filter_map(|column| terminal.backend().buffer().cell((column, row)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Esc"), "escape hint survives: {text}");
    }

    #[test]
    fn filters_case_insensitively_and_accepts_only_a_visible_row() {
        let mut view = self::view();
        assert_eq!(view.selected(), Some("日本語の質問"));
        text(&mut view, "SECOND");
        assert_eq!(view.selected(), Some("second question"));
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Enter)),
            HistoryAction::Accept
        );
        text(&mut view, "zzz");
        assert_eq!(view.selected(), None);
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Enter)),
            HistoryAction::Moved
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Esc)),
            HistoryAction::Cancel
        );
    }
}
