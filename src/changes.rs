//! Responsive rendering and local review state for server-reported changes.

use client_core::DiffRange;
use client_core::DiffReview;
use client_core::DiffTicket;
use harness_api::FileDiff;
use harness_api::FileStatus;
use identity::MessageId;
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
use ratatui::Frame;
use runtime::DiffOutcome;

/// Latest-turn diff data and terminal-local file and hunk selection.
#[derive(Debug, Default)]
pub(crate) struct ChangesPanel {
    review: DiffReview,
    scope: Option<DiffRange>,
    files: Vec<FileDiff>,
    unavailable: Option<String>,
    loading: bool,
    body_height: usize,
    hunk_offset: usize,
    patch_file_index: Option<usize>,
    patch_line_count: usize,
    vcs: VcsView,
}

/// The location's repository reads shown above the file list.
///
/// Each read is kept apart: one failing never hides another, and an absent
/// read is nothing shown rather than a fabricated clean repository.
#[derive(Debug, Default)]
pub(crate) struct VcsView {
    pub(crate) branch: Option<Result<harness_api::VcsBranch, String>>,
    pub(crate) base: Option<Result<Option<harness_api::VcsBase>, String>>,
    pub(crate) status: Option<Result<Vec<harness_api::VcsStatus>, String>>,
}

impl ChangesPanel {
    /// Creates a closed panel with no selected scope.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Starts a fresh request for `session`, either from `from` to the latest
    /// state, or the server newest turn when `from` is `None`.
    pub(crate) fn begin_turn(
        &mut self,
        session: SessionKey,
        from: Option<MessageId>,
    ) -> DiffTicket {
        self.review.reset();
        let ticket = self.review.begin(session, from, None);
        self.scope = Some(ticket.range().clone());
        self.files.clear();
        self.unavailable = None;
        self.loading = true;
        self.body_height = 0;
        self.hunk_offset = 0;
        self.patch_file_index = None;
        self.patch_line_count = 0;
        ticket
    }

    /// The files in the current request's result. Test-only evidence.
    #[cfg(test)]
    pub(crate) fn files(&self) -> &[FileDiff] {
        &self.files
    }

    /// Applies a diff response only while its request ticket remains current.
    ///
    /// Returns `false` for a late response from a closed or superseded scope.
    pub(crate) fn apply_result(&mut self, ticket: &DiffTicket, outcome: &DiffOutcome) -> bool {
        if !self.review.is_current(ticket) || !self.review.finish(ticket) {
            return false;
        }

        self.loading = false;
        match outcome {
            DiffOutcome::Loaded { files } => {
                self.files = files.clone();
                self.unavailable = None;
                // A new diff for the same selected index must not reuse
                // the previous diff's cached patch line count.
                self.patch_file_index = None;
                self.patch_line_count = 0;
            }
            DiffOutcome::Unavailable { reason } => {
                self.files.clear();
                self.unavailable = Some(reason.clone());
                self.patch_file_index = None;
                self.patch_line_count = 0;
            }
        }
        self.review.clamp_selection(self.files.len());
        self.refresh_patch_line_count();
        self.clamp_hunk_offset();
        true
    }

    /// Applies one VCS read for the location the request was made in.
    pub(crate) fn apply_vcs(
        &mut self,
        request: &runtime::VcsReadRequest,
        result: Result<runtime::VcsReadOutcome, String>,
    ) {
        match (request, result) {
            (runtime::VcsReadRequest::Info, Ok(runtime::VcsReadOutcome::Info(info))) => {
                self.vcs.branch = Some(Ok(info.branch));
            }
            (runtime::VcsReadRequest::Info, Err(reason)) => {
                self.vcs.branch = Some(Err(reason));
            }
            (runtime::VcsReadRequest::Base, Ok(runtime::VcsReadOutcome::Base(base))) => {
                self.vcs.base = Some(Ok(base));
            }
            (runtime::VcsReadRequest::Base, Err(reason)) => {
                self.vcs.base = Some(Err(reason));
            }
            (runtime::VcsReadRequest::Status, Ok(runtime::VcsReadOutcome::Status(status))) => {
                self.vcs.status = Some(Ok(status));
            }
            (runtime::VcsReadRequest::Status, Err(reason)) => {
                self.vcs.status = Some(Err(reason));
            }
            // A reply of another kind is not this request's; drop it.
            _ => {}
        }
    }

    /// The one header line: branch, comparison base and working-tree state
    /// that were actually reported. Nothing when none were.
    fn vcs_line(&self) -> Option<Line<'static>> {
        let mut parts: Vec<String> = Vec::new();
        match &self.vcs.branch {
            Some(Ok(branch)) => {
                let current = branch.current.as_deref().unwrap_or("detached");
                parts.push(format!("branch {current}"));
                if let Some(default) = branch
                    .default
                    .as_deref()
                    .filter(|default| Some(*default) != branch.current.as_deref())
                {
                    parts.push(format!("default {default}"));
                }
            }
            Some(Err(reason)) => parts.push(format!("branch unavailable · {reason}")),
            None => {}
        }
        match &self.vcs.base {
            Some(Ok(Some(base))) => parts.push(format!("base {}", base.name)),
            Some(Ok(None)) => {}
            Some(Err(reason)) => parts.push(format!("base unavailable · {reason}")),
            None => {}
        }
        match &self.vcs.status {
            Some(Ok(status)) if status.is_empty() => parts.push("clean".to_owned()),
            Some(Ok(status)) => parts.push(format!("{} changed files", status.len())),
            Some(Err(reason)) => parts.push(format!("status unavailable · {reason}")),
            None => {}
        }
        (!parts.is_empty()).then(|| Line::from(parts.join(" · ")))
    }

    /// Moves the selected file by a relative number of rows.
    pub(crate) fn move_file(&mut self, delta: i32) {
        if self.files.is_empty() {
            return;
        }

        let selected = self.review.selected();
        let destination = if delta < 0 {
            selected.saturating_sub(usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX))
        } else {
            selected
                .saturating_add(usize::try_from(delta).unwrap_or(usize::MAX))
                .min(self.files.len().saturating_sub(1))
        };
        self.review.select_file(destination, self.files.len());
        self.hunk_offset = 0;
        self.refresh_patch_line_count();
    }

    /// Scrolls the selected patch by logical diff lines.
    pub(crate) fn scroll_hunks(&mut self, delta: i32) {
        if delta < 0 {
            self.hunk_offset = self
                .hunk_offset
                .saturating_sub(usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX));
        } else {
            self.hunk_offset = self
                .hunk_offset
                .saturating_add(usize::try_from(delta).unwrap_or(usize::MAX));
        }
        self.clamp_hunk_offset();
    }

    /// Closes the panel and invalidates any pending result ticket.
    pub(crate) fn close(&mut self) {
        self.review.reset();
        self.scope = None;
        self.files.clear();
        self.unavailable = None;
        self.loading = false;
        self.body_height = 0;
        self.hunk_offset = 0;
        self.patch_file_index = None;
        self.patch_line_count = 0;
        self.vcs = VcsView::default();
    }

    /// Renders a split file list and patch body, stacking them at narrow widths.
    pub(crate) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }

        let title = self.title();
        let outer = Block::default().title(title).borders(Borders::ALL);
        let inner = outer.inner(area);
        frame.render_widget(outer, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        // The repository facts sit above the list, one row, only when the
        // location actually reported them.
        let inner = if let Some(header) = self.vcs_line() {
            let regions = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(0)])
                .split(inner);
            frame.render_widget(
                Paragraph::new(header).style(Style::default().fg(margarita_ui::theme::DIM)),
                regions[0],
            );
            regions[1]
        } else {
            inner
        };
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        if let Some(message) = self.status_text() {
            frame.render_widget(
                Paragraph::new(message).style(Style::default().fg(margarita_ui::theme::DIM)),
                inner,
            );
            return;
        }

        let (files_area, patch_area) = if inner.width < 72 {
            let list_height = inner.height.clamp(1, 6);
            let regions = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(list_height), Constraint::Min(0)])
                .split(inner);
            (regions[0], regions[1])
        } else {
            let list_width = (inner.width / 3).clamp(20, 36);
            let regions = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(list_width), Constraint::Min(1)])
                .split(inner);
            (regions[0], regions[1])
        };

        self.render_file_list(frame, files_area);
        self.render_patch(frame, patch_area);
    }

    fn title(&self) -> &'static str {
        if self.scope.is_some() {
            "Changes · latest turn"
        } else {
            "Changes"
        }
    }

    fn status_text(&self) -> Option<String> {
        if self.loading {
            return Some("Loading server diff…".to_owned());
        }
        if let Some(reason) = &self.unavailable {
            return Some(format!("Diff unavailable · {}", sanitize(reason)));
        }
        if self.scope.is_none() {
            return Some("Choose a session to review its changes.".to_owned());
        }
        if self.files.is_empty() {
            return Some("No changes reported for this scope.".to_owned());
        }
        None
    }

    fn render_file_list(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let items = self.files.iter().map(file_list_item).collect::<Vec<_>>();
        let mut state = ListState::default();
        state.select(Some(self.review.selected()));
        let list = List::new(items)
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
            .highlight_symbol("› ");
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn render_patch(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let has_omission_notice = self
            .files
            .get(self.review.selected())
            .is_some_and(|file| file.more);
        let notice_height = if has_omission_notice { 1 } else { 0 };
        self.body_height = usize::from(area.height).saturating_sub(notice_height);
        self.refresh_patch_line_count();
        self.clamp_hunk_offset();
        let Some(file) = self.files.get(self.review.selected()) else {
            frame.render_widget(
                Paragraph::new("Select a changed file.")
                    .style(Style::default().fg(margarita_ui::theme::DIM)),
                area,
            );
            return;
        };

        let mut visible = Vec::new();
        if file.more && area.height > 0 {
            visible.push(Line::from(Span::styled(
                "Additional patch content omitted by server",
                Style::default().fg(margarita_ui::theme::WARNING),
            )));
        }
        if file.patch.is_empty() {
            visible.push(Line::from(Span::styled(
                "No patch text reported.",
                Style::default().fg(margarita_ui::theme::DIM),
            )));
        }
        visible.extend(patch_lines(
            &file.patch,
            self.hunk_offset,
            self.body_height,
            usize::from(area.width),
        ));
        frame.render_widget(Paragraph::new(visible), area);
    }

    fn refresh_patch_line_count(&mut self) {
        let selected = self.review.selected();
        if self.patch_file_index == Some(selected) {
            return;
        }
        self.patch_file_index = Some(selected);
        self.patch_line_count = self
            .files
            .get(selected)
            .map_or(0, |file| file.patch.lines().count());
    }

    fn clamp_hunk_offset(&mut self) {
        if self.files.get(self.review.selected()).is_none() {
            self.hunk_offset = 0;
            return;
        }
        self.refresh_patch_line_count();
        let max_offset = self.patch_line_count.saturating_sub(self.body_height);
        self.hunk_offset = self.hunk_offset.min(max_offset);
    }
}

fn file_list_item(file: &FileDiff) -> ListItem<'static> {
    let status = match file.status {
        FileStatus::Added => ("+", margarita_ui::theme::DIFF_ADDED_MARK),
        FileStatus::Deleted => ("−", margarita_ui::theme::DIFF_REMOVED_MARK),
        FileStatus::Modified => ("~", margarita_ui::theme::WARNING),
        FileStatus::Unknown => ("?", margarita_ui::theme::DIM),
    };
    let path = sanitize(&file.file);
    let counts = format!("+{} −{}", file.additions, file.deletions);
    ListItem::new(Line::from(vec![
        Span::styled(status.0, Style::default().fg(status.1)),
        Span::raw(" "),
        Span::raw(path),
        Span::styled(
            format!("  {counts}"),
            Style::default().fg(margarita_ui::theme::DIM),
        ),
    ]))
}

/// Paints raw server patch lines with the shared diff painter, numbering
/// from the `@@` hunk headers (real server patches). Later hunks open with a
/// single DIM `   ...` row; `---`/`+++` and the first `@@` are skipped.
fn patch_lines(patch: &str, skip: usize, take: usize, width: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut old_no: u32 = 0;
    let mut new_no: u32 = 0;
    let mut seen_header = false;
    let mut skipped = 0usize;
    let mut budget = take;
    for raw in patch.lines() {
        let safe = sanitize(raw);
        if let Some((old_start, new_start)) = parse_hunk_header(&safe) {
            old_no = old_start;
            new_no = new_start;
            if seen_header {
                if skipped < skip {
                    skipped += 1;
                    continue;
                }
                if budget == 0 {
                    break;
                }
                out.push(Line::from(Span::styled(
                    "   ...",
                    Style::default().fg(margarita_ui::theme::DIM),
                )));
                budget -= 1;
            }
            seen_header = true;
            continue;
        }
        if safe.starts_with("---") || safe.starts_with("+++") {
            continue;
        }
        let kind = margarita_ui::diff_view::kind_for_patch_line(&safe);
        let text = safe.strip_prefix(['+', '-', ' ']).unwrap_or(safe.as_str());
        let (old_line, new_line) = match kind {
            projection::DiffLineKind::Add => {
                let n = new_no;
                new_no = new_no.saturating_add(1);
                (None, Some(n))
            }
            projection::DiffLineKind::Remove => {
                let n = old_no;
                old_no = old_no.saturating_add(1);
                (Some(n), None)
            }
            _ => {
                let n = new_no;
                old_no = old_no.saturating_add(1);
                new_no = new_no.saturating_add(1);
                (Some(n), Some(n))
            }
        };
        if skipped < skip {
            skipped += 1;
            continue;
        }
        if budget == 0 {
            break;
        }
        let max_line = old_line.max(new_line).unwrap_or(0);
        let digits = if seen_header || max_line > 0 {
            max_line.to_string().len()
        } else {
            0
        };
        let row = margarita_ui::diff_view::DiffRow {
            kind,
            text,
            old_line,
            new_line,
            word_ranges: &[],
        };
        for line in margarita_ui::diff_view::paint(&row, digits, width) {
            if budget == 0 {
                break;
            }
            out.push(line);
            budget -= 1;
        }
    }
    out
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32)> {
    let inner = line.strip_prefix("@@")?;
    let inner = inner.strip_prefix('-')?;
    let (old_part, rest) = inner.split_once(' ')?;
    let old_start: u32 = old_part.split(',').next()?.trim().parse().ok()?;
    let rest = rest.strip_prefix('+')?;
    let new_part = rest.split([' ', '@']).next()?;
    let new_start: u32 = new_part.split(',').next()?.trim().parse().ok()?;
    Some((old_start, new_start))
}

fn sanitize(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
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
    use runtime::DiffOutcome;

    use harness_api::FileDiff;
    use harness_api::FileStatus;

    use super::patch_lines;
    use super::ChangesPanel;

    #[test]
    fn an_unavailable_reason_is_shown_and_a_superseded_reply_is_ignored() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_changes").expect("session"),
        );
        let mut panel = ChangesPanel::new();
        let first = panel.begin_turn(session.clone(), None);
        let second = panel.begin_turn(session, None);
        assert!(
            !panel.apply_result(
                &first,
                &DiffOutcome::Unavailable {
                    reason: "the server reconnected".to_owned()
                }
            ),
            "a reply from the superseded request changes nothing"
        );
        assert!(
            panel
                .status_text()
                .is_some_and(|text| text.contains("Loading")),
            "the replacement request stays pending"
        );
        assert!(panel.apply_result(
            &second,
            &DiffOutcome::Unavailable {
                reason: "the server reconnected".to_owned()
            }
        ));
        let status = panel.status_text().expect("unavailable status");
        assert!(
            status.contains("the server reconnected"),
            "the harness's own reason is shown: {status}"
        );
    }

    #[test]
    fn a_new_diff_at_the_same_index_replaces_the_cached_patch_line_count() {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_changes").expect("session"),
        );
        let file = |patch: &str| FileDiff {
            file: "a.rs".to_owned(),
            patch: patch.to_owned(),
            additions: 0,
            deletions: 0,
            status: FileStatus::Modified,
            more: false,
        };
        let mut panel = ChangesPanel::new();
        let first = panel.begin_turn(session.clone(), None);
        assert!(panel.apply_result(
            &first,
            &DiffOutcome::Loaded {
                files: vec![file("one\ntwo\nthree")]
            }
        ));
        assert_eq!(panel.patch_line_count, 3);
        let second = panel.review.begin(session, None, None);
        assert!(panel.apply_result(
            &second,
            &DiffOutcome::Loaded {
                files: vec![file(
                    "1
2
3
4
5
6
7
8"
                )]
            }
        ));
        assert_eq!(panel.patch_line_count, 8);
    }

    #[test]
    fn a_hostile_hunk_header_at_u32_max_does_not_overflow_line_numbers() {
        let patch = "@@ -4294967295 +4294967295 @@\n+one\n+two\n";
        let lines = patch_lines(patch, 0, 10, 80);
        let text: String = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("4294967295"), "{text}");
        assert!(
            !text.contains(" 0 one"),
            "second line must not wrap to 0: {text}"
        );
    }

    #[test]
    fn a_latest_turn_request_is_titled_as_the_latest_turn_whatever_its_boundary() {
        use identity::MessageId;
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_changes").expect("session"),
        );
        let mut panel = ChangesPanel::new();
        assert_eq!(panel.title(), "Changes");
        panel.begin_turn(session.clone(), None);
        assert_eq!(panel.title(), "Changes · latest turn");
        panel.begin_turn(
            session,
            Some(MessageId::try_new("msg_user").expect("message id")),
        );
        assert_eq!(
            panel.title(),
            "Changes · latest turn",
            "a /diff turn boundary is the latest turn, not a selected range"
        );
    }
}

#[cfg(test)]
mod vcs_tests {
    use super::ChangesPanel;
    use runtime::VcsReadOutcome;
    use runtime::VcsReadRequest;

    fn text(line: &ratatui::text::Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>()
            .join("")
    }

    fn info(current: Option<&str>, default: Option<&str>) -> harness_api::VcsInfo {
        harness_api::VcsInfo {
            provider: Some("git".to_owned()),
            branch: harness_api::VcsBranch {
                current: current.map(str::to_owned),
                default: default.map(str::to_owned),
                extra: std::collections::BTreeMap::new(),
            },
            extra: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn no_reads_means_no_header_line() {
        assert!(ChangesPanel::new().vcs_line().is_none());
    }

    #[test]
    fn each_read_lands_on_its_own_and_a_mismatched_reply_is_dropped() {
        let mut panel = ChangesPanel::new();
        panel.apply_vcs(
            &VcsReadRequest::Info,
            Ok(VcsReadOutcome::Info(info(Some("main"), Some("trunk")))),
        );
        assert_eq!(
            text(&panel.vcs_line().expect("line")),
            "branch main · default trunk"
        );
        // A Base outcome answering an Info request is not this request's.
        panel.apply_vcs(&VcsReadRequest::Info, Ok(VcsReadOutcome::Base(None)));
        assert_eq!(
            text(&panel.vcs_line().expect("line")),
            "branch main · default trunk"
        );
        panel.apply_vcs(
            &VcsReadRequest::Status,
            Ok(VcsReadOutcome::Status(Vec::new())),
        );
        assert_eq!(
            text(&panel.vcs_line().expect("line")),
            "branch main · default trunk · clean"
        );
    }

    #[test]
    fn a_detached_head_and_an_equal_default_are_not_guessed() {
        let mut panel = ChangesPanel::new();
        panel.apply_vcs(
            &VcsReadRequest::Info,
            Ok(VcsReadOutcome::Info(info(None, Some("main")))),
        );
        let line = text(&panel.vcs_line().expect("line"));
        assert!(line.contains("branch detached"), "{line}");
        assert!(line.contains("default main"), "{line}");

        let mut same = ChangesPanel::new();
        same.apply_vcs(
            &VcsReadRequest::Info,
            Ok(VcsReadOutcome::Info(info(Some("main"), Some("main")))),
        );
        assert_eq!(text(&same.vcs_line().expect("line")), "branch main");
    }

    #[test]
    fn a_failed_read_keeps_its_reason_and_other_reads_stay() {
        let mut panel = ChangesPanel::new();
        panel.apply_vcs(
            &VcsReadRequest::Info,
            Ok(VcsReadOutcome::Info(info(Some("main"), None))),
        );
        panel.apply_vcs(&VcsReadRequest::Status, Err("no status route".to_owned()));
        let line = text(&panel.vcs_line().expect("line"));
        assert!(line.contains("branch main"), "{line}");
        assert!(line.contains("status unavailable"), "{line}");
        assert!(line.contains("no status route"), "{line}");
    }

    #[test]
    fn a_reported_base_is_named_and_an_absent_one_adds_nothing() {
        let mut panel = ChangesPanel::new();
        panel.apply_vcs(&VcsReadRequest::Base, Ok(VcsReadOutcome::Base(None)));
        assert!(panel.vcs_line().is_none(), "an absent base is not a row");
        panel.apply_vcs(
            &VcsReadRequest::Base,
            Ok(VcsReadOutcome::Base(Some(harness_api::VcsBase {
                name: "main".to_owned(),
                reference: "refs/heads/main".to_owned(),
                source: harness_api::VcsBaseSource::Default,
                extra: std::collections::BTreeMap::new(),
            }))),
        );
        assert_eq!(text(&panel.vcs_line().expect("line")), "base main");
    }
}
