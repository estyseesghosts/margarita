//! The bounded rewind/revert boundary picker.
//!
//! Browsing and previewing only read. A staged rewind is created only by the
//! explicit stage key, and removing turns is only sent after a confirm key.

use client_core::Boundary;
use client_core::RewindPreview;
use client_core::RewindReview;
use identity::MessageId;
use identity::SessionKey;
use projection::ItemKind;
use projection::TranscriptItem;
use ratatui::style::Stylize;
use ratatui::text::Line;

/// Whether `/rewind` stages files or `/revert` drops conversation turns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RewindMode {
    /// Restore files to before the chosen turn, reversibly.
    Staged,
    /// Drop the chosen turn and every later one, leaving files untouched.
    RemoveTurns,
}

/// What a staged-mode rewind does to files: restore them to the
/// boundary, or fork the conversation there and leave files alone.
/// The choice is handed to the typed staged API as
/// harness_api::RewindOptions at stage time, so the preview gate,
/// the recorded stage, and the clear path are the same for both.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FilesChoice {
    /// Restore the checkpoint's files on commit.
    #[default]
    Restore,
    /// Fork the conversation at the boundary; files stay as they are.
    ConversationOnly,
}

/// One consumed key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RewindAction {
    /// The key did not belong to this popup.
    Unhandled,
    /// The selection moved; the app should refresh the diff preview.
    Moved,
    /// Stage the shown boundary after the preview.
    Stage,
    /// Make the staged rewind permanent.
    Commit,
    /// Retry a commit that stopped on changed files, with force.
    ForceRetry,
    /// Discard the staged rewind.
    Clear,
    /// Remove the selected and later turns after confirmation.
    Remove,
    /// Close without changing anything.
    Cancel,
    /// The files/conversation-only scope toggled.
    ScopeToggled,
}

/// The session's user turns plus the read-only file preview.
pub(crate) struct RewindView {
    review: RewindReview,
    mode: RewindMode,
    files_choice: FilesChoice,
    /// A stage dispatch is in flight. The scope toggle stays disarmed
    /// until it settles, so the choice cannot change under the stage.
    staging: bool,
    /// The files choice the confirmed stage was made under. A force
    /// retry uses this, never a later toggle.
    staged_choice: Option<FilesChoice>,
    staged: Option<MessageId>,
    /// Files a failed commit named as blocking, when the last commit
    /// stopped on a rewind conflict. Kept with the staged boundary so
    /// the reader can retry the same commit with force.
    conflict: Option<Vec<String>>,
    /// A commit is in flight: commit and force-retry keys stay
    /// disarmed until its completion settles, so one press cannot
    /// dispatch the same commit twice.
    committing: bool,
    /// A clear is in flight: the clear key stays disarmed until its
    /// completion settles, so one press cannot dispatch it twice.
    clearing: bool,
    /// A turn removal is in flight: the confirm keys stay disarmed
    /// until its completion settles, so one press cannot dispatch
    /// the same history revert twice.
    removing: bool,
    /// Whether this harness can honor a conversation-only stage. A
    /// staged-files harness cannot, so the picker must not offer the
    /// scope toggle there; offering it would be a dead-end control
    /// refused at Stage time.
    conversation_only_offered: bool,
    status: String,
}

impl RewindView {
    /// Builds the picker from canonical user messages, oldest first.
    #[must_use]
    pub(crate) fn new(review: RewindReview, mode: RewindMode) -> Self {
        Self {
            review,
            mode,
            files_choice: FilesChoice::Restore,
            staging: false,
            staged_choice: None,
            staged: None,
            conflict: None,
            committing: false,
            clearing: false,
            removing: false,
            conversation_only_offered: true,
            status: String::new(),
        }
    }

    /// Gathers rewind boundaries from loaded canonical user messages.
    #[must_use]
    pub(crate) fn from_items(
        session: &SessionKey,
        items: &[std::sync::Arc<TranscriptItem>],
        mode: RewindMode,
    ) -> Option<Self> {
        let mut boundaries: Vec<Boundary> = Vec::new();
        let mut seen: std::collections::HashSet<MessageId> = std::collections::HashSet::new();
        for item in items {
            if item.kind != ItemKind::UserText {
                continue;
            }
            let Some(message) = item.message_key() else {
                continue;
            };
            let message = message.message().clone();
            if !seen.insert(message.clone()) {
                continue;
            }
            boundaries.push(Boundary {
                session: session.clone(),
                message,
                text: item.body.chars().take(160).collect(),
                created_ms: item.created_ms.unwrap_or_default(),
            });
        }
        RewindReview::new(session.clone(), boundaries).map(|review| Self::new(review, mode))
    }

    /// The mode this popup was opened for.
    #[must_use]
    pub(crate) const fn mode(&self) -> RewindMode {
        self.mode
    }

    /// The reviewed session and boundaries.
    #[must_use]
    pub(crate) const fn review(&self) -> &RewindReview {
        &self.review
    }

    /// The review, for starting a preview and applying its result.
    pub(crate) fn review_mut(&mut self) -> &mut RewindReview {
        &mut self.review
    }

    /// The boundary that may be staged for the current selection, once
    /// its file preview was shown. Preparation re-checks this against
    /// the review, so a boundary captured here is only a candidate.
    #[must_use]
    pub(crate) fn stageable_boundary(&self) -> Option<MessageId> {
        if !self.review.preview_shown() {
            return None;
        }
        self.review
            .selected()
            .map(|boundary| boundary.message.clone())
    }

    /// The staged boundary, once the server accepted a stage.
    #[must_use]
    pub(crate) fn staged(&self) -> Option<&MessageId> {
        self.staged.as_ref()
    }

    /// Records an accepted or refused stage/commit/clear.
    pub(crate) fn set_status(&mut self, status: String, staged: Option<MessageId>) {
        self.status = status;
        let no_staged = staged.is_none();
        self.staged = staged;
        if no_staged {
            self.staged_choice = None;
        }
        self.conflict = None;
    }

    /// Records a locally refused action without disturbing the staged
    /// boundary or a recorded conflict.
    pub(crate) fn refuse_with_status(&mut self, status: String) {
        self.status = status;
    }

    /// Marks a stage dispatch in flight under the current files choice.
    pub(crate) fn begin_stage(&mut self) {
        self.staging = true;
        self.staged_choice = Some(self.files_choice);
    }

    /// Whether a stage dispatch is in flight.
    #[must_use]
    pub(crate) const fn staging(&self) -> bool {
        self.staging
    }

    /// The files choice the confirmed stage was made under, if any.
    #[must_use]
    pub(crate) const fn staged_choice(&self) -> Option<FilesChoice> {
        self.staged_choice
    }

    /// Records that the server confirmed the staged boundary.
    pub(crate) fn confirm_staged(&mut self, boundary: MessageId) {
        self.staged = Some(boundary);
        self.staging = false;
        if self.staged_choice.is_none() {
            self.staged_choice = Some(self.files_choice);
        }
        self.conflict = None;
    }

    /// Marks an in-flight stage settled without a confirmation.
    pub(crate) fn finish_stage(&mut self) {
        self.staging = false;
        if self.staged.is_none() {
            self.staged_choice = None;
        }
    }

    /// The files scope this picker will rewind with.
    #[must_use]
    pub(crate) const fn files_choice(&self) -> FilesChoice {
        self.files_choice
    }

    /// Whether this picker forks the conversation only.
    #[must_use]
    pub(crate) const fn conversation_only(&self) -> bool {
        matches!(self.files_choice, FilesChoice::ConversationOnly)
    }

    /// Files a failed commit named as blocking, when it stopped on a
    /// rewind conflict and can be retried with force.
    #[must_use]
    pub(crate) fn conflict(&self) -> Option<&[String]> {
        self.conflict.as_deref()
    }

    /// Records a commit that stopped on the named changed files. The
    /// stage is kept, so the same commit can be retried with force.
    pub(crate) fn record_conflict(&mut self, files: Vec<String>) {
        self.status = format!(
            "Rewind conflicts with changed files: {} \u{b7} f to retry with force",
            files.join(", ")
        );
        self.conflict = Some(files);
    }

    /// Whether a commit is in flight and its keys are disarmed.
    #[must_use]
    pub(crate) const fn committing(&self) -> bool {
        self.committing
    }

    /// Marks a dispatched commit in flight, until its completion
    /// settles through finish_commit.
    pub(crate) fn begin_commit(&mut self) {
        self.committing = true;
    }

    /// Marks the in-flight commit settled, success or failure.
    pub(crate) fn finish_commit(&mut self) {
        self.committing = false;
    }

    /// Whether a clear dispatch is in flight.
    #[must_use]
    pub(crate) const fn clearing(&self) -> bool {
        self.clearing
    }

    /// Marks a dispatched clear in flight, until its completion
    /// settles through finish_clear.
    pub(crate) fn begin_clear(&mut self) {
        self.clearing = true;
    }

    /// Marks the in-flight clear settled, success or failure.
    pub(crate) fn finish_clear(&mut self) {
        self.clearing = false;
    }

    /// Whether a turn-removal dispatch is in flight.
    #[must_use]
    pub(crate) const fn removing(&self) -> bool {
        self.removing
    }

    /// Marks a dispatched removal in flight, until its completion
    /// settles through finish_remove.
    pub(crate) fn begin_remove(&mut self) {
        self.removing = true;
    }

    /// Marks the in-flight removal settled, success or failure.
    pub(crate) fn finish_remove(&mut self) {
        self.removing = false;
    }

    /// Whether the conversation-only scope is offered on this picker.
    #[must_use]
    pub(crate) const fn conversation_only_offered(&self) -> bool {
        self.conversation_only_offered
    }

    /// Sets whether this harness can honor a conversation-only stage.
    /// Turning the offer off also drops a conversation-only choice, so
    /// a stage dispatch can never carry a scope the harness refuses.
    pub(crate) fn set_conversation_only_offered(&mut self, offered: bool) {
        self.conversation_only_offered = offered;
        if !offered {
            self.files_choice = FilesChoice::Restore;
        }
    }

    /// Settles an in-flight preview as unavailable, for a preview task
    /// that died without a completion. A stale ticket is ignored by
    /// the review, exactly as a late completion would be.
    pub(crate) fn fail_preview(&mut self, ticket: &client_core::DiffTicket, reason: String) {
        self.review.finish_preview(ticket, Err(reason));
    }

    /// Whether any dispatch is in flight. Every dispatch key is
    /// disarmed by every in-flight flag, so no key can race another
    /// dispatch whichever step started it.
    const fn any_in_flight(&self) -> bool {
        self.staging() || self.committing() || self.clearing() || self.removing()
    }

    /// Handles one key without changing anything on the server.
    pub(crate) fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> RewindAction {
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
            crossterm::event::KeyCode::Char('o' | 'O')
                if self.mode == RewindMode::Staged
                    && self.conversation_only_offered()
                    && self.staged.is_none()
                    && !self.any_in_flight() =>
            {
                self.files_choice = match self.files_choice {
                    FilesChoice::Restore => FilesChoice::ConversationOnly,
                    FilesChoice::ConversationOnly => FilesChoice::Restore,
                };
                self.conflict = None;
                RewindAction::ScopeToggled
            }
            crossterm::event::KeyCode::Char('s' | 'S')
                if self.mode == RewindMode::Staged && !self.any_in_flight() =>
            {
                RewindAction::Stage
            }
            crossterm::event::KeyCode::Char('f' | 'F')
                if self.mode == RewindMode::Staged
                    && self.conflict().is_some()
                    && !self.any_in_flight() =>
            {
                RewindAction::ForceRetry
            }
            crossterm::event::KeyCode::Char('c' | 'C')
                if self.mode == RewindMode::Staged
                    && !self.any_in_flight()
                    && self.staged.is_some()
                    && self.staged == self.review.selected().map(|item| item.message.clone()) =>
            {
                RewindAction::Commit
            }
            crossterm::event::KeyCode::Char('x' | 'X')
                if self.mode == RewindMode::Staged
                    && !self.any_in_flight()
                    && self.staged.is_some() =>
            {
                RewindAction::Clear
            }
            crossterm::event::KeyCode::Enter | crossterm::event::KeyCode::Char('y' | 'Y')
                if self.mode == RewindMode::RemoveTurns && !self.any_in_flight() =>
            {
                RewindAction::Remove
            }
            crossterm::event::KeyCode::Esc => RewindAction::Cancel,
            _ => RewindAction::Unhandled,
        }
    }

    /// Overlay body lines (C1-06): warning (remove-turns), rows, preview, status.
    pub(crate) fn overlay_lines(&self, width: u16) -> crate::app::overlay::LinesContent {
        let mut lines: Vec<Line<'static>> = Vec::new();
        if self.mode == RewindMode::RemoveTurns {
            lines.push(
                Line::from("History only — files on disk are not changed")
                    .fg(margarita_ui::theme::WARNING),
            );
        }
        let boundaries = self.review.boundaries();
        if boundaries.is_empty() {
            lines.push(Line::from("No earlier prompt is loaded."));
        } else {
            let labels: Vec<String> = boundaries
                .iter()
                .map(|b| {
                    let text = crate::app::draw::safe_text(&b.text.replace(['\n', '\r'], " "));
                    // created_ms 0 is the unknown-timestamp sentinel recorded
                    // by from_items; omit the stamp instead of printing it.
                    if b.created_ms == 0 {
                        text
                    } else {
                        format!("{} {text}", b.created_ms)
                    }
                })
                .collect();
            let label_width = labels
                .iter()
                .map(|l| unicode_width::UnicodeWidthStr::width(l.as_str()))
                .max()
                .unwrap_or(0)
                .max(1);
            for (index, label) in labels.iter().enumerate() {
                lines.push(margarita_ui::ui::list_row(
                    &margarita_ui::ui::Row {
                        label,
                        detail: "",
                        selected: index == self.review.selected_index(),
                        enabled: true,
                    },
                    label_width,
                    // The overlay body is inset two columns on each
                    // side; clip rows to what fits there.
                    usize::from(width.saturating_sub(4)),
                ));
            }
        }
        if self.mode == RewindMode::Staged && self.conversation_only() {
            lines.push(
                Line::from("Conversation only \u{2014} files on disk are not changed")
                    .fg(margarita_ui::theme::DIM),
            );
        }
        let preview = match self.review.preview() {
            RewindPreview::NotRequested => {
                if self.mode == RewindMode::RemoveTurns {
                    "Files: unchanged by a history-only revert"
                } else {
                    "Files: not previewed"
                }
            }
            RewindPreview::Loading => "Files: loading preview…",
            RewindPreview::Unavailable(_) => "Files: unavailable",
            RewindPreview::Files(_) => "Files: previewed",
        };
        let preview = match self.review.preview() {
            RewindPreview::Unavailable(reason) => format!(
                "Files: unavailable · {}",
                crate::app::draw::safe_text(reason)
            ),
            RewindPreview::Files(files) => format!("Files: {} changed", files.len()),
            _ => preview.to_owned(),
        };
        let preview = if self.conversation_only() {
            "Files: not restored (conversation only)".to_owned()
        } else {
            preview
        };
        lines.push(Line::from(preview).fg(margarita_ui::theme::DIM));
        let (status, hints) = if self.conflict.is_some() {
            (
                self.status.clone(),
                vec![
                    "f to retry with force".to_owned(),
                    "x to clear".to_owned(),
                    "esc to close".to_owned(),
                ],
            )
        } else if !self.status.is_empty() {
            (self.status.clone(), vec!["esc to close".to_owned()])
        } else if let Some(staged) = &self.staged {
            (
                format!("Staged at {staged} · c to commit · x to clear"),
                vec![
                    "c to commit".to_owned(),
                    "x to clear".to_owned(),
                    "esc to close".to_owned(),
                ],
            )
        } else {
            match self.mode {
                RewindMode::Staged => {
                    if self.conversation_only() {
                        (
                            "Fork the conversation at this turn".to_owned(),
                            vec![
                                "↑/↓ to select turn".to_owned(),
                                "s to fork the conversation here".to_owned(),
                                "o to restore files on rewind".to_owned(),
                                "esc to close".to_owned(),
                            ],
                        )
                    } else {
                        let mut hints = vec![
                            "↑/↓ to select turn".to_owned(),
                            "s to stage after preview".to_owned(),
                        ];
                        if self.conversation_only_offered() {
                            hints.push("o conversation only".to_owned());
                        }
                        hints.push("esc to close".to_owned());
                        ("Stage the boundary after preview".to_owned(), hints)
                    }
                }
                RewindMode::RemoveTurns => (
                    "Remove this and later turns".to_owned(),
                    vec![
                        "↑/↓ to select turn".to_owned(),
                        "enter to remove this and later turns".to_owned(),
                        "esc to close".to_owned(),
                    ],
                ),
            }
        };
        lines.push(Line::from(crate::app::draw::safe_text(&status)).fg(margarita_ui::theme::DIM));
        let warn = usize::from(self.mode == RewindMode::RemoveTurns);
        crate::app::overlay::LinesContent {
            title: match self.mode {
                RewindMode::Staged => "Rewind".to_owned(),
                RewindMode::RemoveTurns => "Revert".to_owned(),
            },
            subtitle: None,
            hints,
            lines,
            scroll: warn + self.review.selected_index(),
        }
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
            level: None,
            background: None,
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
            diffs: Vec::new(),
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
                .draw(|frame| {
                    crate::app::overlay::paint_overlay(
                        frame,
                        frame.area(),
                        &view.overlay_lines(width),
                    )
                })
                .expect("render bounded rewind");
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).expect("backend");
        terminal
            .draw(|frame| {
                crate::app::overlay::paint_overlay(frame, frame.area(), &view.overlay_lines(24))
            })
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
        assert!(
            text.contains("↑/↓ to select"),
            "escape hint survives: {text}"
        );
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
            .draw(|frame| {
                crate::app::overlay::paint_overlay(frame, frame.area(), &view.overlay_lines(72))
            })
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

    #[test]
    fn conversation_only_scope_toggles_before_staging() {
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
        assert!(!view.conversation_only());
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('o'))),
            RewindAction::ScopeToggled
        );
        assert!(view.conversation_only());
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            RewindAction::Stage,
            "conversation-only stages through the same staged path"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('o'))),
            RewindAction::ScopeToggled
        );
        assert!(!view.conversation_only());
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            RewindAction::Stage
        );
    }

    #[test]
    fn scope_toggle_stays_disarmed_while_staging_and_choice_is_recorded() {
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
            view.handle_key(KeyEvent::from(KeyCode::Char('o'))),
            RewindAction::ScopeToggled
        );
        assert!(view.conversation_only());
        view.begin_stage();
        assert!(view.staging());
        assert_eq!(
            view.staged_choice(),
            Some(super::FilesChoice::ConversationOnly)
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('o'))),
            RewindAction::Unhandled,
            "the scope cannot change under an in-flight stage"
        );
        assert!(view.conversation_only());
        let selected = view
            .review()
            .selected()
            .map(|boundary| boundary.message.clone())
            .expect("selected boundary");
        view.confirm_staged(selected);
        assert!(!view.staging());
        assert_eq!(
            view.staged_choice(),
            Some(super::FilesChoice::ConversationOnly),
            "the force retry must use the staged choice"
        );
    }

    #[test]
    fn a_failed_stage_rearms_the_scope_toggle() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_rewind").expect("session"),
        );
        let mut view = RewindView::from_items(&session, &[item("a", "first")], RewindMode::Staged)
            .expect("boundaries");
        view.begin_stage();
        view.finish_stage();
        assert!(!view.staging());
        assert_eq!(view.staged_choice(), None);
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('o'))),
            RewindAction::ScopeToggled
        );
    }

    #[test]
    fn force_retry_requires_a_recorded_conflict() {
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
            view.handle_key(KeyEvent::from(KeyCode::Char('f'))),
            RewindAction::Unhandled,
            "force retry is unavailable until a commit conflicts"
        );
        view.record_conflict(vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()]);
        assert!(
            view.conflict()
                .is_some_and(|files| files == ["src/a.rs", "src/b.rs"]),
            "the blocking files are kept with the stage"
        );
        assert!(
            view.overlay_lines(80)
                .hints
                .iter()
                .any(|hint| hint == "f to retry with force"),
            "the picker offers the force retry"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('f'))),
            RewindAction::ForceRetry
        );
    }

    #[test]
    fn commit_keys_stay_disarmed_while_a_commit_is_in_flight() {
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
        let selected = view
            .review()
            .selected()
            .map(|boundary| boundary.message.clone())
            .expect("newest boundary selected");
        view.confirm_staged(selected);
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('c'))),
            RewindAction::Commit
        );
        view.record_conflict(vec!["src/a.rs".to_owned()]);
        view.begin_commit();
        assert!(view.committing());
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('c'))),
            RewindAction::Unhandled,
            "commit does not redispatch while one is in flight"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('f'))),
            RewindAction::Unhandled,
            "force retry does not redispatch while one is in flight"
        );
        view.finish_commit();
        assert!(!view.committing());
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('f'))),
            RewindAction::ForceRetry,
            "settling the commit re-arms the retry"
        );
    }

    #[test]
    fn clear_stays_disarmed_while_a_commit_or_clear_is_in_flight() {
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
        let selected = view
            .review()
            .selected()
            .map(|boundary| boundary.message.clone())
            .expect("newest boundary selected");
        view.confirm_staged(selected);
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('x'))),
            RewindAction::Clear
        );
        view.begin_clear();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('x'))),
            RewindAction::Unhandled,
            "clear does not redispatch while one is in flight"
        );
        view.finish_clear();
        view.begin_commit();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('x'))),
            RewindAction::Unhandled,
            "clear cannot race an in-flight commit"
        );
        view.finish_commit();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('x'))),
            RewindAction::Clear,
            "settling both re-arms clear"
        );
    }

    #[test]
    fn stage_and_force_retry_stay_disarmed_during_clear_stage_and_remove() {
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
        let selected = view
            .review()
            .selected()
            .map(|boundary| boundary.message.clone())
            .expect("newest boundary selected");
        view.confirm_staged(selected);
        view.record_conflict(vec!["src/a.rs".to_owned()]);

        view.begin_clear();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            RewindAction::Unhandled,
            "stage cannot race an in-flight clear"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('f'))),
            RewindAction::Unhandled,
            "force retry cannot race an in-flight clear"
        );
        view.finish_clear();

        view.begin_stage();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('f'))),
            RewindAction::Unhandled,
            "force retry cannot race an in-flight stage"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            RewindAction::Unhandled,
            "stage does not redispatch while one is in flight"
        );
        view.finish_stage();

        view.begin_remove();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            RewindAction::Unhandled,
            "stage cannot race an in-flight removal"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('f'))),
            RewindAction::Unhandled,
            "force retry cannot race an in-flight removal"
        );
        view.finish_remove();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            RewindAction::Stage,
            "settling every dispatch re-arms stage"
        );
    }

    #[test]
    fn remove_turns_stays_disarmed_while_a_removal_is_in_flight() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_rewind").expect("session"),
        );
        let mut view = RewindView::from_items(
            &session,
            &[item("a", "first"), item("b", "second")],
            RewindMode::RemoveTurns,
        )
        .expect("boundaries");
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Enter)),
            RewindAction::Remove
        );
        view.begin_remove();
        assert!(view.removing());
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Enter)),
            RewindAction::Unhandled,
            "a second Enter cannot dispatch the same removal twice"
        );
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('y'))),
            RewindAction::Unhandled,
            "the confirm key stays disarmed while removing"
        );
        view.finish_remove();
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('y'))),
            RewindAction::Remove,
            "settling the removal re-arms the confirm keys"
        );
    }

    #[test]
    fn conversation_only_is_not_offered_when_the_harness_cannot_honor_it() {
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
        view.set_conversation_only_offered(false);
        assert!(!view.conversation_only_offered());
        assert_eq!(
            view.handle_key(KeyEvent::from(KeyCode::Char('o'))),
            RewindAction::Unhandled,
            "the scope toggle is not offered on a staged-files harness"
        );
        assert!(!view.conversation_only());
        assert!(
            !view
                .overlay_lines(80)
                .hints
                .iter()
                .any(|hint| hint.starts_with("o ")),
            "the picker does not advertise the unoffered scope"
        );
    }

    #[test]
    fn a_failed_preview_settles_as_unavailable_not_loading() {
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
        let ticket = view.review_mut().begin_preview().expect("preview ticket");
        view.fail_preview(&ticket, "preview task failed".to_owned());
        assert!(matches!(
            view.review().preview(),
            client_core::RewindPreview::Unavailable(_)
        ));
        assert!(!view.review().preview_shown());
    }
}
