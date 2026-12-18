//! The explicit target picker for a harness-native review.
//!
//! A review starts only after the reader chooses a supported target. The
//! picker keeps the choice local; the shared runtime captures and validates
//! the session target and never retargets it after the fact.

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use harness_api::NativeReviewTarget;
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::editor::Editor;

/// Whether the text is the bare `/review` command.
#[must_use]
pub(crate) fn is_command(text: &str) -> bool {
    text.trim() == "/review"
}

/// One review target choice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReviewChoice {
    /// The current working tree, including staged and untracked changes.
    Uncommitted,
    /// Changes from a named base branch.
    Base,
    /// Changes introduced by one commit.
    Commit,
}

/// What one key did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReviewAction {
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
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Uncommitted => "Uncommitted changes",
            Self::Base => "Changes from a base branch",
            Self::Commit => "Changes in one commit",
        }
    }

    /// Whether this choice needs the reader to type a name.
    #[must_use]
    pub(crate) const fn needs_argument(self) -> bool {
        matches!(self, Self::Base | Self::Commit)
    }

    /// The hint for the argument line.
    #[must_use]
    pub(crate) const fn argument_label(self) -> &'static str {
        match self {
            Self::Base => "Base branch",
            Self::Commit => "Commit",
            Self::Uncommitted => "",
        }
    }
}

/// Bounded target picker state.
pub(crate) struct ReviewPicker {
    choices: Vec<ReviewChoice>,
    selected: usize,
    argument: Editor,
}

impl ReviewPicker {
    /// Starts on the safest target: the current working tree.
    #[must_use]
    pub(crate) fn new() -> Self {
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
    pub(crate) fn selected(&self) -> ReviewChoice {
        self.choices[self.selected]
    }

    /// The exact typed target, or why it cannot be started yet.
    pub(crate) fn target(&self) -> Result<NativeReviewTarget, String> {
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
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> ReviewAction {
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
    /// Overlay body lines (C1-06).
    pub(crate) fn overlay_lines(&self) -> crate::app::overlay::LinesContent {
        let mut lines: Vec<Line<'static>> = Vec::new();
        let label_width = self
            .choices
            .iter()
            .map(|c| unicode_width::UnicodeWidthStr::width(c.label()))
            .max()
            .unwrap_or(0)
            .max(1);
        for (index, choice) in self.choices.iter().enumerate() {
            lines.push(margarita_ui::ui::list_row(
                &margarita_ui::ui::Row {
                    label: choice.label(),
                    detail: "",
                    selected: index == self.selected,
                    enabled: true,
                },
                label_width,
                200,
            ));
        }
        let selected = self.selected();
        if selected.needs_argument() {
            let text = if self.argument.text().is_empty() {
                format!("{} (type a value)", selected.argument_label())
            } else {
                format!("{}: {}", selected.argument_label(), self.argument.text())
            };
            lines.push(Line::from(text).fg(margarita_ui::theme::DIM));
        }
        crate::app::overlay::LinesContent {
            title: "Review changes".to_owned(),
            subtitle: None,
            hints: vec![
                "↑/↓ to select".to_owned(),
                "type a target".to_owned(),
                "enter to start review".to_owned(),
                "esc to close".to_owned(),
            ],
            lines,
            scroll: self.selected,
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
