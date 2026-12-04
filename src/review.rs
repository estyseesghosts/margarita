//! The explicit target picker for a harness-native review.
//!
//! A review starts only after the reader chooses a supported target. The
//! picker keeps the choice local; the shared runtime captures and validates
//! the session target and never retargets it after the fact.

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use harness_api::NativeReviewTarget;
use ratatui::layout::Constraint;
use ratatui::layout::Layout;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::editor::Editor;

/// Whether the text is the bare `/review` command.
#[must_use]
pub fn is_command(text: &str) -> bool {
    text.trim() == "/review"
}

/// One review target choice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewChoice {
    /// The current working tree, including staged and untracked changes.
    Uncommitted,
    /// Changes from a named base branch.
    Base,
    /// Changes introduced by one commit.
    Commit,
}

/// What one key did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewAction {
    /// The key did not belong to the picker.
    Unhandled,
    /// The selection or its argument changed.
    Moved,
    /// The reader confirmed the selected target.
    Accept,
    /// The reader dismissed the picker.
    Cancel,
}

impl ReviewChoice {
    /// The row label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Uncommitted => "Uncommitted changes",
            Self::Base => "Changes from a base branch",
            Self::Commit => "Changes in one commit",
        }
    }

    /// Whether this choice needs the reader to type a name.
    #[must_use]
    pub const fn needs_argument(self) -> bool {
        matches!(self, Self::Base | Self::Commit)
    }

    /// The hint for the argument line.
    #[must_use]
    pub const fn argument_label(self) -> &'static str {
        match self {
            Self::Base => "Base branch",
            Self::Commit => "Commit",
            Self::Uncommitted => "",
        }
    }
}

/// Bounded target picker state.
pub struct ReviewPicker {
    choices: Vec<ReviewChoice>,
    selected: usize,
    argument: Editor,
}

impl ReviewPicker {
    /// Starts on the safest target: the current working tree.
    #[must_use]
    pub fn new() -> Self {
        Self {
            choices: vec![
                ReviewChoice::Uncommitted,
                ReviewChoice::Base,
                ReviewChoice::Commit,
            ],
            selected: 0,
            argument: Editor::new(),
        }
    }

    /// The selected choice.
    #[must_use]
    pub fn selected(&self) -> ReviewChoice {
        self.choices[self.selected]
    }

    /// The exact typed target, or why it cannot be started yet.
    pub fn target(&self) -> Result<NativeReviewTarget, String> {
        match self.selected() {
            ReviewChoice::Uncommitted => Ok(NativeReviewTarget::UncommittedChanges),
            ReviewChoice::Base => {
                let branch = self.argument.text().trim();
                if branch.is_empty() {
                    Err("Type a base branch before starting the review.".to_owned())
                } else {
                    Ok(NativeReviewTarget::BaseBranch(branch.to_owned()))
                }
            }
            ReviewChoice::Commit => {
                let commit = self.argument.text().trim();
                if commit.is_empty() {
                    Err("Type a commit before starting the review.".to_owned())
                } else {
                    Ok(NativeReviewTarget::Commit(commit.to_owned()))
                }
            }
        }
    }

    /// Applies one key.
    pub fn handle_key(&mut self, key: KeyEvent) -> ReviewAction {
        if key.code == KeyCode::Esc {
            return ReviewAction::Cancel;
        }
        match key.code {
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                ReviewAction::Moved
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.choices.len() - 1);
                ReviewAction::Moved
            }
            KeyCode::Enter => ReviewAction::Accept,
            KeyCode::Backspace if self.selected().needs_argument() => {
                if self.argument.backspace() {
                    ReviewAction::Moved
                } else {
                    ReviewAction::Unhandled
                }
            }
            KeyCode::Char(character)
                if self.selected().needs_argument()
                    && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.argument.insert(&character.to_string());
                ReviewAction::Moved
            }
            _ => ReviewAction::Unhandled,
        }
    }
}

impl Default for ReviewPicker {
    fn default() -> Self {
        Self::new()
    }
}

impl ReviewPicker {
    /// Renders the bounded picker.
    pub fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        let block = Block::new()
            .borders(Borders::ALL)
            .title(" Start a native review ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.is_empty() {
            return;
        }
        let [rows, argument] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(inner);
        let items: Vec<ListItem<'static>> = self
            .choices
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                let marker = if index == self.selected { "> " } else { "  " };
                ListItem::new(format!("{marker}{}", choice.label()))
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(self.selected));
        let list = List::new(items)
            .highlight_style(Style::default().fg(Color::LightCyan))
            .highlight_symbol("");
        frame.render_stateful_widget(list, rows, &mut state);
        let selected = self.selected();
        if selected.needs_argument() {
            let text = if self.argument.text().is_empty() {
                format!("{} (type a value)", selected.argument_label())
            } else {
                format!("{}: {}", selected.argument_label(), self.argument.text())
            };
            frame.render_widget(
                Paragraph::new(text).style(Style::default().fg(Color::DarkGray)),
                argument,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;
    use harness_api::NativeReviewTarget;

    use super::ReviewAction;
    use super::ReviewChoice;
    use super::ReviewPicker;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn the_default_target_is_the_working_tree() {
        let picker = ReviewPicker::new();
        assert_eq!(picker.selected(), ReviewChoice::Uncommitted);
        assert!(matches!(
            picker.target(),
            Ok(NativeReviewTarget::UncommittedChanges)
        ));
    }

    #[test]
    fn a_base_branch_needs_text_and_is_trimmed() {
        let mut picker = ReviewPicker::new();
        assert_eq!(picker.handle_key(key(KeyCode::Down)), ReviewAction::Moved);
        assert_eq!(picker.selected(), ReviewChoice::Base);
        assert!(picker.target().is_err(), "an empty branch is refused");
        for character in "  main  ".chars() {
            picker.handle_key(key(KeyCode::Char(character)));
        }
        assert_eq!(
            picker.target(),
            Ok(NativeReviewTarget::BaseBranch("main".to_owned()))
        );
    }

    #[test]
    fn escape_dismisses_and_enter_accepts() {
        let mut picker = ReviewPicker::new();
        assert_eq!(picker.handle_key(key(KeyCode::Esc)), ReviewAction::Cancel);
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), ReviewAction::Accept);
    }
}
