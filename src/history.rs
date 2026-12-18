//! Bounded prompt-history picker over the portable prompt history.

use client_core::PromptHistory;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;

use crate::editor::Editor;

/// Which key the picker consumed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HistoryAction {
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
pub(crate) struct HistoryView {
    entries: Vec<String>,
    history: PromptHistory,
    selected: usize,
    query: Editor,
    title: String,
}

impl HistoryView {
    /// Builds the picker from canonical user prompts, oldest first.
    #[must_use]
    pub(crate) fn new(entries: Vec<String>, title: String) -> Self {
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
        // Consume each search result once, so every shown row is backed
        // by its own match. Duplicate prompts each need their own
        // result; text membership alone would show (or hide) all of
        // them together regardless of how many actually matched.
        let matched = self.history.search(&query);
        let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for entry in &matched {
            *counts.entry(entry.as_str()).or_default() += 1;
        }
        (0..self.entries.len())
            .filter(
                |index| match counts.get_mut(self.entries[*index].as_str()) {
                    Some(count) if *count > 0 => {
                        *count -= 1;
                        true
                    }
                    _ => false,
                },
            )
            .collect()
    }

    /// The selected prompt, if any row is selected.
    #[must_use]
    pub(crate) fn selected(&self) -> Option<&str> {
        let shown = self.shown();
        let position = shown.iter().position(|index| *index == self.selected)?;
        self.entries.get(shown[position]).map(String::as_str)
    }

    /// Handles one key without sending anything.
    pub(crate) fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> HistoryAction {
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
    pub(crate) fn insert_query(&mut self, text: &str) {
        let text = text.replace(['\n', '\r', '\t'], " ");
        if self.query.insert(&text) {
            self.reconcile();
        }
    }

    /// Overlay body lines (C1-06): query, then rows.
    pub(crate) fn overlay_lines(&self) -> crate::app::overlay::LinesContent {
        let mut lines: Vec<Line<'static>> = Vec::new();
        let query = crate::app::draw::safe_text(self.query.text());
        if query.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("❯ ", Style::default().fg(margarita_ui::theme::accent())),
                Span::styled(
                    "type to filter",
                    Style::default().fg(margarita_ui::theme::DIM),
                ),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled("❯ ", Style::default().fg(margarita_ui::theme::accent())),
                Span::raw(query),
            ]));
        }
        let shown = self.shown();
        if shown.is_empty() {
            lines.push(Line::from("No accepted prompt matches this filter."));
        } else {
            let sel_pos = shown.iter().position(|i| *i == self.selected).unwrap_or(0);
            for (pos, i) in shown.iter().enumerate() {
                let label = crate::app::draw::safe_text(&self.entries[*i]);
                lines.push(margarita_ui::ui::list_row(
                    &margarita_ui::ui::Row {
                        label: &label,
                        detail: "",
                        selected: pos == sel_pos,
                        enabled: true,
                    },
                    unicode_width::UnicodeWidthStr::width(label.as_str()).max(1),
                    200,
                ));
            }
        }
        crate::app::overlay::LinesContent {
            title: "Prompt history".to_owned(),
            subtitle: Some(self.title.clone()),
            hints: vec![
                "↑/↓ to select".to_owned(),
                "enter to apply".to_owned(),
                "esc to cancel".to_owned(),
            ],
            lines,
            scroll: shown.iter().position(|i| *i == self.selected).unwrap_or(0) + 1,
        }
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
                .draw(|frame| {
                    crate::app::overlay::paint_overlay(frame, frame.area(), &view.overlay_lines())
                })
                .expect("render bounded history");
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).expect("backend");
        terminal
            .draw(|frame| {
                crate::app::overlay::paint_overlay(frame, frame.area(), &view.overlay_lines())
            })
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
        assert!(
            text.contains("↑/↓ to select"),
            "escape hint survives: {text}"
        );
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

    #[test]
    fn duplicate_prompts_match_per_entry() {
        let mut view = HistoryView::new(
            vec![
                "same prompt".to_owned(),
                "other prompt".to_owned(),
                "same prompt".to_owned(),
            ],
            "fixture".to_owned(),
        );
        text(&mut view, "same");
        assert_eq!(view.shown(), vec![0, 2]);
        assert_eq!(view.selected(), Some("same prompt"));

        let mut view = HistoryView::new(
            vec![
                "same prompt".to_owned(),
                "other prompt".to_owned(),
                "same prompt".to_owned(),
            ],
            "fixture".to_owned(),
        );
        text(&mut view, "other");
        assert_eq!(view.shown(), vec![1]);
        assert_eq!(view.selected(), Some("other prompt"));
    }
}
