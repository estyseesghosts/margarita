//! The bounded rewind/revert boundary picker.
//!
//! Browsing and previewing only read. A staged rewind is created only by the
//! explicit stage key, and removing turns is only sent after a confirm key.

use client_core::Boundary;
use client_core::RewindPreview;
use client_core::RewindReview;
use client_core::StageConfirmation;
use identity::MessageId;
use identity::SessionKey;
use projection::ItemKind;
use projection::TranscriptItem;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::Clear;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

/// Whether `/rewind` stages files or `/revert` drops conversation turns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RewindMode {
    /// Restore files to before the chosen turn, reversibly.
    Staged,
    /// Drop the chosen turn and every later one, leaving files untouched.
    RemoveTurns,
}

/// One consumed key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RewindAction {
    /// The key did not belong to this popup.
    Unhandled,
    /// The selection moved; the app should refresh the diff preview.
    Moved,
    /// Stage the shown boundary after the preview.
    Stage,
    /// Make the staged rewind permanent.
    Commit,
    /// Discard the staged rewind.
    Clear,
    /// Remove the selected and later turns after confirmation.
    Remove,
    /// Close without changing anything.
    Cancel,
}

/// The session's user turns plus the read-only file preview.
pub struct RewindView {
    review: RewindReview,
    mode: RewindMode,
    staged: Option<MessageId>,
    status: String,
}

impl RewindView {
    /// Builds the picker from canonical user messages, oldest first.
    #[must_use]
    pub fn new(review: RewindReview, mode: RewindMode) -> Self {
        Self {
            review,
            mode,
            staged: None,
            status: String::new(),
        }
    }

    /// Gathers rewind boundaries from loaded canonical user messages.
    #[must_use]
    pub fn from_items(
        session: &SessionKey,
        items: &[std::sync::Arc<TranscriptItem>],
        mode: RewindMode,
    ) -> Option<Self> {
        let mut boundaries: Vec<Boundary> = Vec::new();
        for item in items {
            if item.kind != ItemKind::UserText {
                continue;
            }
            let Some(message) = item.message_key() else {
                continue;
            };
            let message = message.message().clone();
            if boundaries.iter().any(|known| known.message == message) {
                continue;
            }
            boundaries.push(Boundary {
                message,
                text: item.body.chars().take(160).collect(),
                created_ms: item.created_ms.unwrap_or_default(),
            });
        }
        RewindReview::new(session.clone(), boundaries).map(|review| Self::new(review, mode))
    }

    /// The mode this popup was opened for.
    #[must_use]
    pub const fn mode(&self) -> RewindMode {
        self.mode
    }

    /// The reviewed session and boundaries.
    #[must_use]
    pub const fn review(&self) -> &RewindReview {
        &self.review
    }

    /// The review, for starting a preview and applying its result.
    pub fn review_mut(&mut self) -> &mut RewindReview {
        &mut self.review
    }

    /// What to confirm for the current selection, once its diff was shown.
    #[must_use]
    pub fn confirmation(&self) -> Option<StageConfirmation> {
        self.review.confirm()
    }

    /// The staged boundary, once the server accepted a stage.
    #[must_use]
    pub fn staged(&self) -> Option<&MessageId> {
        self.staged.as_ref()
    }

    /// Records an accepted or refused stage/commit/clear.
    pub fn set_status(&mut self, status: String, staged: Option<MessageId>) {
        self.status = status;
        self.staged = staged;
    }

    /// Records that the server confirmed the staged boundary.
    pub fn confirm_staged(&mut self, boundary: MessageId) {
        self.staged = Some(boundary);
    }

    /// Handles one key without changing anything on the server.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> RewindAction {
        if key.modifiers.intersects(
            crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
        ) {
            return RewindAction::Unhandled;
        }
        match key.code {
            crossterm::event::KeyCode::Up => {
                let index = self.review.selected_index();
                self.review.select(index.saturating_sub(1));
                RewindAction::Moved
            }
            crossterm::event::KeyCode::Down => {
                self.review.select(self.review.selected_index() + 1);
                RewindAction::Moved
            }
            crossterm::event::KeyCode::Char('s' | 'S') if self.mode == RewindMode::Staged => {
                RewindAction::Stage
            }
            crossterm::event::KeyCode::Char('c' | 'C')
                if self.mode == RewindMode::Staged
                    && self.staged.is_some()
                    && self.staged == self.review.selected().map(|item| item.message.clone()) =>
            {
                RewindAction::Commit
            }
            crossterm::event::KeyCode::Char('x' | 'X')
                if self.mode == RewindMode::Staged && self.staged.is_some() =>
            {
                RewindAction::Clear
            }
            crossterm::event::KeyCode::Enter | crossterm::event::KeyCode::Char('y' | 'Y')
                if self.mode == RewindMode::RemoveTurns =>
            {
                RewindAction::Remove
            }
            crossterm::event::KeyCode::Esc => RewindAction::Cancel,
            _ => RewindAction::Unhandled,
        }
    }

    /// Paints the bounded picker without clearing the conversation outside it.
    pub fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.width < 8 || area.height < 4 {
            return;
        }
        let width = area.width.min(72);
        let height = area.height.min(16);
        let modal = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, modal);
        let title = match self.mode {
            RewindMode::Staged => " Rewind · staged files ",
            RewindMode::RemoveTurns => " Revert · remove turns ",
        };
        let block = Block::new()
            .borders(Borders::ALL)
            .title(title)
            .border_style(crate::theme::PERMISSION);
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
        if inner.height < 3 || inner.width == 0 {
            return;
        }
        let boundaries = self.review.boundaries();
        // Removing turns is a history-only operation. Say so before the
        // reader confirms, because it looks like a rewrite and does not undo
        // any file change.
        let warning_height = u16::from(self.mode == RewindMode::RemoveTurns && inner.height >= 5);
        if warning_height > 0 {
            frame.render_widget(
                Line::from(" History only — files on disk are not changed")
                    .fg(crate::theme::WARNING),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
        }
        let rows = inner
            .height
            .saturating_sub(3)
            .saturating_sub(warning_height);
        let list_area = Rect::new(inner.x, inner.y + warning_height, inner.width, rows);
        if boundaries.is_empty() {
            frame.render_widget(Paragraph::new("No earlier prompt is loaded."), list_area);
        } else {
            let items: Vec<ListItem<'_>> = boundaries
                .iter()
                .map(|boundary| {
                    ListItem::new(Line::from(format!(
                        " {} {}",
                        boundary.created_ms,
                        crate::app::draw::safe_text(&boundary.text.replace(['\n', '\r'], " "))
                    )))
                })
                .collect();
            let mut state = ListState::default();
            state.select(Some(self.review.selected_index()));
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
        let preview_line = Rect::new(inner.x, inner.y + warning_height + rows, inner.width, 1);
        let preview = match self.review.preview() {
            RewindPreview::NotRequested => {
                if self.mode == RewindMode::RemoveTurns {
                    " Files: unchanged by a history-only revert".to_owned()
                } else {
                    " Files: not previewed".to_owned()
                }
            }
            RewindPreview::Loading => " Files: loading preview…".to_owned(),
            RewindPreview::Unavailable(reason) => {
                format!(
                    " Files: unavailable · {}",
                    crate::app::draw::safe_text(reason)
                )
            }
            RewindPreview::Files(files) => format!(" Files: {} changed", files.len()),
        };
        frame.render_widget(Line::from(preview).fg(crate::theme::DIM), preview_line);
        let status_area = Rect::new(inner.x, inner.y + warning_height + rows + 1, inner.width, 1);
        let status = if !self.status.is_empty() {
            self.status.clone()
        } else if let Some(staged) = &self.staged {
            format!(" Staged at {staged} · C commit · X clear · Esc close")
        } else {
            match self.mode {
                RewindMode::Staged => " Esc Close  ↑/↓ Turn  S Stage after preview".to_owned(),
                RewindMode::RemoveTurns => {
                    " Esc Close  ↑/↓ Turn  Enter Remove this and later turns".to_owned()
                }
            }
        };
        frame.render_widget(
            Line::from(crate::app::draw::safe_text(&status)).fg(crate::theme::DIM),
            status_area,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use projection::TranscriptItem;

    use super::RewindAction;
    use super::RewindMode;
    use super::RewindView;

    fn item(name: &str, text: &str) -> Arc<TranscriptItem> {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_rewind").expect("session"),
        );
        let message = harness_api::MessageId::try_new(session.clone(), name).expect("message");
        Arc::new(TranscriptItem {
            id: projection::TranscriptItemId::from_encoded(name),
            item: harness_api::ItemId::try_new(session.clone(), None, name).expect("item"),
            session: session.clone(),
            message: Some(message),
            kind: projection::ItemKind::UserText,
            content_rev: 1,
            heading: String::new(),
            body: text.to_owned(),
            status: projection::ItemStatus::None,
            has_full_content: false,
            truncated: false,
            shell_id: None,
            model: None,
            children: Vec::new(),
            diff: None,
            created_ms: None,
            duration_ms: None,
            exit_code: None,
            shell_end: None,
            marker: None,
        })
    }

    #[test]
    fn a_tiny_terminal_keeps_the_escape_hint_without_underflowing() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_rewind").expect("session"),
        );
        let view = RewindView::from_items(
            &session,
            &[item("a", "first"), item("b", "second")],
            RewindMode::Staged,
        )
        .expect("boundaries");
        for (width, height) in [(24, 8), (12, 5), (8, 4), (7, 3), (1, 1)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                    .expect("rewind backend");
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("render bounded rewind");
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).expect("backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("render rewind");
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
    fn removing_turns_says_files_are_not_changed() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_rewind").expect("session"),
        );
        let view = RewindView::from_items(
            &session,
            &[item("a", "first"), item("b", "second")],
            RewindMode::RemoveTurns,
        )
        .expect("boundaries");
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(72, 16)).expect("backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("render turn removal");
        let text: String = (0..16)
            .map(|row| {
                (0..72)
                    .filter_map(|column| terminal.backend().buffer().cell((column, row)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("files on disk are not changed"),
            "the history-only warning is prominent: {text}"
        );
        assert!(
            text.contains("unchanged by a history-only revert"),
            "the file preview line repeats the scope: {text}"
        );
    }

    #[test]
    fn nothing_changes_until_the_explicit_stage_or_remove_key() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_rewind").expect("session"),
        );
        let mut view = RewindView::from_items(
            &session,
            &[item("a", "first"), item("b", "second")],
            RewindMode::Staged,
        )
        .expect("boundaries");
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            RewindAction::Stage
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('c'))),
            RewindAction::Unhandled,
            "commit is unavailable until a stage is confirmed"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Enter)),
            RewindAction::Unhandled,
            "Enter never changes files in the staged picker"
        );
        let remove =
            RewindView::from_items(&session, &[item("a", "first")], RewindMode::RemoveTurns)
                .expect("boundaries")
                .handle_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(remove, RewindAction::Remove);
    }
}
