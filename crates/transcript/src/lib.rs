//! Terminal rendering for Sandcat's semantic transcript rows.

mod blocks;
mod cache;
mod layout;
mod markdown;
mod paint;
mod scroll;
mod search;
pub use search::Direction;
mod selection;
#[cfg(test)]
mod test_support;
mod text;
mod todo;
mod view_model;

#[cfg(test)]
use cache::LayoutCacheKey;
use text::clip;
use text::display_width;
use text::fit_spans;
use text::grapheme_width;
use text::sanitize;
use text::wrap_spans;

mod transcript_view;
#[cfg(test)]
use cache::LayoutCache;
use transcript_view::Anchor;
use transcript_view::BackgroundNotice;
pub use transcript_view::FocusStep;
use transcript_view::FocusTarget;
use transcript_view::FramePlan;
use transcript_view::Hit;
use transcript_view::LayoutLine;
use transcript_view::LiveCache;
use transcript_view::LiveSlot;
use transcript_view::NoticeOutcome;
use transcript_view::PaintedLine;
#[cfg(feature = "test-support")]
pub use transcript_view::ScrollPosition;
use transcript_view::StreamPrefix;
pub use transcript_view::TranscriptView;
use transcript_view::ACCENT_LIGHT;
use transcript_view::BACKGROUND_HINT_AFTER;
use transcript_view::CHILD_PAGE_SIZE;
#[cfg(test)]
mod tests {
    use identity::BindingRevision;
    use identity::ConnectionEpoch;
    use identity::OperationTarget;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use std::sync::Arc;
    use std::time::Duration;
    use std::time::Instant;

    use projection::DiffLine;
    use projection::DiffLineKind;
    use projection::DiffPreview;
    use projection::ItemKind;
    use projection::ItemStatus;
    use projection::ToolChild;
    use projection::TranscriptItem;
    use projection::TranscriptItemId;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;
    use ratatui::Terminal;
    use runtime::ActiveConversation;

    use super::cache::LAYOUT_CACHE_ROWS;
    use super::layout::live_lines;
    use super::view_model::is_noisy_detailed_row;
    use super::LayoutCache;
    use super::LayoutCacheKey;
    use super::LayoutLine;
    use super::TranscriptView;

    fn session(name: &str) -> SessionKey {
        SessionKey::new(
            ServerId::new(),
            SessionId::try_new(name).expect("session id"),
        )
    }

    fn item(id: &str, body: &str) -> std::sync::Arc<TranscriptItem> {
        std::sync::Arc::new(TranscriptItem {
            level: None,
            background: None,
            id: TranscriptItemId::from_encoded(id),
            item: harness_api::ItemId::try_new(session("ses_a"), None, "row").expect("item"),
            session: session("ses_a"),
            message: None,
            kind: ItemKind::AssistantText,
            heading: String::new(),
            body: body.to_owned(),
            status: ItemStatus::None,
            content_rev: 1,
            truncated: false,
            has_full_content: false,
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

    fn conversation(key: SessionKey, rows: &[(&str, &str)]) -> ActiveConversation {
        ActiveConversation {
            target: OperationTarget::new(
                key.clone(),
                BindingRevision::INITIAL,
                ConnectionEpoch::INITIAL,
            ),
            key,
            items: rows
                .iter()
                .map(|(id, body)| item(id, body))
                .collect::<Vec<_>>()
                .into(),
            older_available: false,
            usage: Default::default(),
            responses: std::sync::Arc::default(),
            requires_reconciliation: false,
        }
    }

    fn conversation_items(
        key: SessionKey,
        items: Vec<std::sync::Arc<TranscriptItem>>,
    ) -> ActiveConversation {
        ActiveConversation {
            target: OperationTarget::new(
                key.clone(),
                BindingRevision::INITIAL,
                ConnectionEpoch::INITIAL,
            ),
            key,
            items: items.into(),
            older_available: false,
            usage: Default::default(),
            responses: std::sync::Arc::default(),
            requires_reconciliation: false,
        }
    }

    #[test]
    fn applying_a_snapshot_keeps_the_published_chunked_revision() {
        let key = session("ses_rows");
        let active = conversation_items(key, vec![item("a", "alpha"), item("b", "bravo")]);
        let published = active.items.clone();
        let mut view = TranscriptView::new();
        view.apply(Some(&active), presentation::CallDetail::Grouped, &[]);
        assert!(
            view.items.same(&published),
            "a snapshot must be cloned as one row revision, not flattened and rebuilt"
        );
    }

    fn child(id: &str, label: &str, status: ItemStatus) -> ToolChild {
        let name = label.split_whitespace().next().unwrap_or("tool").to_owned();
        ToolChild {
            description: None,
            command: None,
            delegate: None,
            mcp_server: None,
            id: TranscriptItemId::from_encoded(id),
            kind: crate::test_support::tool_kind_for_name(&name),
            name,
            label: label.to_owned(),
            status,
            body: String::new(),
            diffs: Vec::new(),
            todos: None,
            has_full_content: true,
            truncated: false,
        }
    }

    fn group_item(id: &str, children: Vec<ToolChild>) -> std::sync::Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(item(id, "")).expect("single owner");
        value.kind = ItemKind::ToolGroup;
        value.heading = "Work".to_owned();
        value.status = ItemStatus::Completed;
        value.children = children;
        Arc::new(value)
    }

    fn shell_item(
        id: &str,
        heading: &str,
        body: &str,
        status: ItemStatus,
    ) -> std::sync::Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(item(id, body)).expect("single owner");
        value.kind = ItemKind::Shell;
        value.heading = heading.to_owned();
        value.status = status;
        value.truncated = true;
        Arc::new(value)
    }

    fn line_text(line: &LayoutLine) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// Flattened per-line comparison data: start offset plus every
    /// span's text and style, so seam drift in style or offset cannot
    /// hide behind equal joined text.
    fn line_facts(lines: &[LayoutLine]) -> Vec<(usize, Vec<(String, ratatui::style::Style)>)> {
        lines
            .iter()
            .map(|line| {
                (
                    line.start,
                    line.spans
                        .iter()
                        .map(|span| (span.content.as_ref().to_owned(), span.style))
                        .collect(),
                )
            })
            .collect()
    }

    /// The whole-message assistant render, built directly from the
    /// Markdown + wrap pipeline the no-split branch uses, with the
    /// blank separator line and the +1 start shift content_lines adds.
    fn whole_message_lines(body: &str, width: usize) -> Vec<LayoutLine> {
        let source = super::sanitize(body);
        let prose = super::markdown::render(&source, width);
        let mut lines = vec![LayoutLine {
            spans: vec![ratatui::text::Span::raw(String::new())],
            start: 0,
            hit: None,
            live: None,
        }];
        lines.extend(super::layout::wrap_text(
            &prose.text,
            &prose.styles,
            width,
            Some("\u{25cf} "),
        ));
        for line in lines.iter_mut().skip(1) {
            line.start += 1;
        }
        lines
    }

    #[test]
    fn one_delegate_tree_with_a_failed_launch_reads_as_one_agent_block() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let launch = |id: &str, status: ItemStatus| {
            let mut launch = child(id, &format!("Delegate {id}"), status);
            launch.name = "task".to_owned();
            launch.kind = harness_api::ToolKind::Delegate;
            launch
        };
        let tree = group_item(
            "tree",
            vec![
                launch("a", ItemStatus::Completed),
                launch("b", ItemStatus::Failed),
                launch("c", ItemStatus::Completed),
            ],
        );
        let full = conversation_items(key, vec![tree]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("3 agents finished · 1 failed"), "{text}");
    }

    #[test]
    fn a_three_file_edit_is_one_tree_with_a_branch_per_file_in_report_order() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let mut edit = child("edit-many", "Edit a.rs", ItemStatus::Completed);
        edit.name = "edit".to_owned();
        edit.diffs = ["a.rs", "b.rs", "c.rs"]
            .into_iter()
            .map(|path| DiffPreview {
                path: Some(path.to_owned()),
                lines: vec![DiffLine {
                    kind: DiffLineKind::Add,
                    text: format!("+{path}"),
                    old_line: None,
                    new_line: Some(1),
                }],
                additions: 1,
                deletions: 0,
                hidden: 0,
                numbered: true,
            })
            .collect();
        let group = group_item("group-many", vec![edit]);
        let full = conversation_items(key, vec![group]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        let titles: Vec<&str> = text.lines().filter(|line| line.contains("─ ")).collect();
        assert_eq!(
            titles,
            [
                "     ├─ a.rs · +1 −0",
                "     ├─ b.rs · +1 −0",
                "     └─ c.rs · +1 −0"
            ],
            "{text}"
        );
        let added = text.find("+ b.rs").expect("second card paints its lines");
        assert!(
            added < text.find("+ c.rs").expect("third card paints"),
            "{text}"
        );
    }

    fn rendered(lines: &[LayoutLine]) -> String {
        lines.iter().map(line_text).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn compact_shows_edits_and_one_live_entry() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let mut edit = child("edit-a", "Edit a.rs", ItemStatus::Completed);
        edit.name = "edit".to_owned();
        edit.diffs = vec![DiffPreview {
            path: Some("a.rs".to_owned()),
            lines: (0..20)
                .map(|index| DiffLine {
                    kind: DiffLineKind::Add,
                    text: format!("+line {index}"),
                    old_line: None,
                    new_line: Some(u32::try_from(index + 1).expect("line number")),
                })
                .collect(),
            additions: 20,
            deletions: 0,
            hidden: 0,
            numbered: false,
        }];
        let mut failed = child("make", "Shell make", ItemStatus::Failed);
        failed.name = "bash".to_owned();
        failed.body = "error: no target".to_owned();
        let mut live = child("test", "Shell cargo test", ItemStatus::Running);
        live.name = "bash".to_owned();
        let group = group_item(
            "group",
            vec![
                child("read-a", "Read a.rs", ItemStatus::Completed),
                child("read-b", "Read b.rs", ItemStatus::Completed),
                edit,
                failed,
                live,
            ],
        );
        let full = conversation_items(key, vec![group]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        let expected = [
            "",
            "   Read 2 files",
            "",
            "● Update(a.rs)",
            "  ⎿  Added 20 lines, removed 0 lines",
        ];
        for (line, want) in text.lines().zip(expected) {
            assert_eq!(line.trim_end(), want, "{text}");
        }
        assert!(text.contains("+ line 15"), "{text}");
        assert!(
            !text.contains("+ line 16"),
            "compact diff budget is 16 painted rows"
        );
        assert!(
            text.contains("    … 4 more lines · Enter to expand"),
            "{text}"
        );
        assert!(
            text.contains(
                "● Shell(make)
  ⎿  error: no target"
            ),
            "{text}"
        );
        assert!(
            text.contains("● Running 1 shell command…\n  ⎿  $ cargo test"),
            "{text}"
        );
    }

    #[test]
    fn detailed_lists_every_call_with_its_result() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let mut read = child("read-a", "Read a.rs", ItemStatus::Completed);
        read.body = "line one
line two"
            .to_owned();
        let full = conversation_items(key, vec![group_item("group", vec![read])]);
        view.apply(Some(&full), presentation::CallDetail::Itemized, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains(
                "● Read(a.rs)
  ⎿  line one
     line two"
            ),
            "{text}"
        );
    }

    #[test]
    fn shells_follow_the_reference_layout() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let body = (1..=30)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        let shell = shell_item("shell", "cargo test", &body, ItemStatus::Completed);
        let full = conversation_items(key, vec![shell]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains(
                "! cargo test 
  ⎿  done
    line 01"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "    line 20
    … 10 more rows · Ctrl+O to read the rest"
            ),
            "{text}"
        );
    }

    #[test]
    fn detailed_shell_reads_canonical_body_and_reports_omitted_lines() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let body = (1..=80)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let shell = shell_item("shell", "cargo test", &body, ItemStatus::Completed);
        let full = conversation_items(key, vec![shell]);
        view.apply(Some(&full), presentation::CallDetail::Itemized, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("line 01"),
            "detailed reads the canonical body from its first line: {text}"
        );
        assert!(
            text.contains("line 60"),
            "the detailed budget shows sixty lines: {text}"
        );
        assert!(
            !text.contains("line 61"),
            "lines past the budget are omitted, not painted: {text}"
        );
        assert!(
            text.contains("… 20 more rows · inspect to read the rest"),
            "the omitted count is reported: {text}"
        );
    }

    #[test]
    fn click_toggles_the_group_under_the_pointer() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let group = group_item(
            "group",
            vec![child("read-a", "Read a.rs", ItemStatus::Completed)],
        );
        let full = conversation_items(key, vec![group]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, ratatui::layout::Rect::new(0, 0, 40, 6)))
            .expect("draw");
        // Row 0 is the block's leading blank row; row 1 is the summary.
        assert!(!view.toggle_at(0));
        assert!(view.toggle_at(1));
        assert!(rendered(&view.row_lines(0, 40)).contains("   ● Read(a.rs)"));
    }

    #[test]
    fn row_style_uses_the_index_for_a_user_row() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let mut items: Vec<_> = (0..5_000)
            .map(|index| item(&format!("a{index}"), "assistant text"))
            .collect();
        let mut user = item("last", "a user prompt");
        std::sync::Arc::get_mut(&mut user).expect("fresh item").kind = ItemKind::UserText;
        items.push(user);
        let full = conversation_items(key, items);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        // Paint once so the index is populated before the first row_style,
        // as the render path guarantees.
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).expect("terminal");
        terminal
            .draw(|frame| {
                view.render(frame, ratatui::layout::Rect::new(0, 0, 120, 36));
            })
            .expect("draw");
        let count = view.state.ids().len();
        let row = (0..count)
            .filter_map(|index| view.state.row(index))
            .find(|row| row.item.as_ref().is_some_and(|id| id.as_str() == "last"))
            .expect("user row");
        let style = view.row_style(row);
        assert_eq!(style.fg, Some(margarita_ui::theme::USER_FG));
        assert_eq!(style.bg, Some(margarita_ui::theme::USER_BG));
    }

    #[test]
    fn source_index_tracks_the_canonical_snapshot_without_stale_items() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key.clone(), vec![item("a1", "one"), item("a2", "two")]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        assert_eq!(
            view.source_index.len(),
            2,
            "both canonical items are indexed"
        );
        assert!(view
            .source_index
            .contains_key(&TranscriptItemId::from_encoded("a1")));

        let shorter = conversation_items(key, vec![item("a1", "one")]);
        view.apply(Some(&shorter), presentation::CallDetail::Grouped, &[]);
        assert_eq!(
            view.source_index.len(),
            1,
            "a replaced snapshot drops stale items"
        );
        assert!(!view
            .source_index
            .contains_key(&TranscriptItemId::from_encoded("a2")));

        view.reset();
        assert!(view.source_index.is_empty(), "navigation clears the index");
    }

    fn live_state(blocks: Vec<runtime::LiveBlock>) -> Arc<runtime::LiveState> {
        Arc::new(runtime::LiveState {
            turn: Some("t-1".to_owned()),
            blocks,
            ..runtime::LiveState::default()
        })
    }

    fn live_answer(text: &str) -> runtime::LiveBlock {
        runtime::LiveBlock {
            block_index: 0,
            kind: runtime::LiveBlockKind::Text(harness_api::TextKind::Answer),
            tool_name: None,
            text: text.to_owned(),
        }
    }

    fn running_facts() -> margarita_ui::throbber::Facts {
        margarita_ui::throbber::Facts {
            phase: margarita_ui::throbber::Phase::Running,
            started_at_ms: 0,
            completed_label: None,
            output_tokens: None,
            activity: None,
            seed: 1,
            reduced_motion: true,
            ascii: false,
            label_override: None,
            tone: margarita_ui::throbber::Tone::Accent,
            stall: 0,
        }
    }

    /// The turn in the reference recording, step by step: one entry shows the
    /// current call, stays up while the agent thinks, and ends as a summary.
    #[test]
    fn one_entry_follows_the_work_and_settles_into_a_summary() {
        let shell = |id: &str, about: &str, command: &str, status| {
            let mut call = child(id, &format!("Shell {command}"), status);
            call.name = "bash".to_owned();
            call.kind = harness_api::ToolKind::Shell;
            call.description = Some(about.to_owned());
            call.command = Some(command.to_owned());
            call
        };
        let thought = || {
            let mut thought =
                Arc::try_unwrap(item("thought", "secret musing")).expect("sole owner");
            thought.kind = ItemKind::Reasoning;
            Arc::new(thought)
        };
        let mut view = TranscriptView::new();
        view.set_activity(Some(running_facts()));
        let key = session("ses_a");
        let mut show = |items: Vec<Arc<TranscriptItem>>| {
            let full = conversation_items(key.clone(), items);
            view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
            let rows = view.state.ids().len();
            let text = (0..rows)
                .map(|index| rendered(&view.row_lines(index, 60)))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!text.contains("musing"), "{text}");
            text.lines()
                .map(str::trim_end)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let list = |status| shell("a", "Listing the directory", "ls -la\nwc -l *.md", status);
        let listing = [
            "● Listing the directory",
            "  ⎿  $ ls -la",
            "     wc -l *.md",
        ];
        assert_eq!(
            show(vec![group_item("one", vec![list(ItemStatus::Running)])]),
            listing
        );
        assert_eq!(
            show(vec![
                group_item("one", vec![list(ItemStatus::Completed)]),
                thought()
            ]),
            listing,
            "thinking after a call leaves the entry up"
        );
        let read = child("b", "Read ctr/gpu.md", ItemStatus::Running);
        assert_eq!(
            show(vec![
                group_item("one", vec![list(ItemStatus::Completed)]),
                thought(),
                group_item("two", vec![read]),
            ]),
            ["● Reading ctr/gpu.md", "  ⎿  ctr/gpu.md"],
            "the next call replaces it in place"
        );
        let settled = show(vec![
            group_item("one", vec![list(ItemStatus::Completed)]),
            thought(),
            group_item(
                "two",
                vec![child("b", "Read ctr/gpu.md", ItemStatus::Completed)],
            ),
            item("answer", "Done."),
        ]);
        assert_eq!(settled[0], "   Ran 1 shell command, read 1 file");
        assert_eq!(settled.len(), 2, "{settled:?}");
    }

    #[test]
    fn a_long_command_is_cut_and_never_overflows() {
        let mut call = child("a", "Shell x", ItemStatus::Running);
        call.name = "bash".to_owned();
        call.kind = harness_api::ToolKind::Shell;
        call.description = Some("Checking every single file in the tree".to_owned());
        call.command = Some("grep -rn pattern some/long/path; ".repeat(20));
        let full = conversation_items(session("ses_a"), vec![group_item("one", vec![call])]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        for width in 1..90 {
            let lines = view.row_lines(0, width);
            for line in lines.iter() {
                let text: String = line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                assert!(
                    crate::display_width(&text) <= usize::from(width),
                    "{width}: {text:?}"
                );
            }
            assert!(lines.len() <= 1 + 3 + 5, "{width}: {} lines", lines.len());
        }
        assert!(rendered(&view.row_lines(0, 60)).trim_end().ends_with('…'));
    }

    fn edit_call(id: &str, path: &str, added: u32) -> ToolChild {
        let mut call = child(id, &format!("Edit {path}"), ItemStatus::Completed);
        call.kind = harness_api::ToolKind::Edit;
        call.diffs = vec![DiffPreview {
            path: Some(path.to_owned()),
            lines: (1..=added)
                .map(|line| DiffLine {
                    kind: DiffLineKind::Add,
                    text: format!("+{path} line {line} with some text to wrap"),
                    old_line: None,
                    new_line: Some(line),
                })
                .collect(),
            additions: added as usize,
            deletions: 0,
            hidden: 0,
            numbered: true,
        }];
        call
    }

    #[test]
    fn edits_in_a_row_hang_from_one_tree_and_open_by_branch() {
        let calls = vec![edit_call("a", "a.rs", 40), edit_call("b", "b.rs", 2)];
        let full = conversation_items(session("ses_a"), vec![group_item("one", calls)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
        assert_eq!(lines[1], "● Edited 2 files", "{text}");
        assert_eq!(lines[2], "     ├─ a.rs · +40 −0", "{text}");
        assert!(lines[3].starts_with("     │  "), "{text}");
        assert!(text.contains("     │      … 24 more lines · Enter to expand"));
        assert!(text.contains("\n     └─ b.rs · +2 −0"), "{text}");
        assert!(!text.contains("a.rs line 40"), "{text}");

        let branch = TranscriptItemId::from_encoded("a");
        assert!(view.toggle_hit(super::Hit::Tool(branch.clone())));
        assert!(rendered(&view.row_lines(0, 80)).contains("a.rs line 40"));
        assert!(view.toggle_hit(super::Hit::Tool(branch.clone())));
        assert!(!rendered(&view.row_lines(0, 80)).contains("a.rs line 40"));
        assert!(view.toggle_hit(super::Hit::Group(branch)));
        assert!(rendered(&view.row_lines(0, 80)).contains("a.rs line 40"));
    }

    #[test]
    fn an_edit_tree_never_overflows_its_width() {
        let calls = vec![
            edit_call("a", "some/quite/long/path/to/a/source/file.rs", 3),
            edit_call("b", "b.rs", 2),
        ];
        let full = conversation_items(session("ses_a"), vec![group_item("one", calls)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        for width in 8..100 {
            let lines = view.row_lines(0, width);
            for (index, line) in lines.iter().enumerate() {
                let text = line_text(line);
                assert!(
                    crate::display_width(&text) <= usize::from(width),
                    "{width}: {text:?}"
                );
                assert!(
                    index == 0 || line.start > lines[index - 1].start,
                    "{width}: two lines share a place"
                );
            }
        }
    }

    #[test]
    fn live_reasoning_and_tool_input_wait_for_the_detailed_view() {
        let block = |kind, text: &str| runtime::LiveBlock {
            block_index: 1,
            kind,
            tool_name: None,
            text: text.to_owned(),
        };
        let state = live_state(vec![
            block(
                runtime::LiveBlockKind::Text(harness_api::TextKind::Reasoning),
                "musing",
            ),
            block(runtime::LiveBlockKind::ToolInput, "{\"command\""),
        ]);
        assert!(live_lines(&state, false, 60, 100).is_empty());
        assert!(!live_lines(&state, true, 60, 100).is_empty());
    }

    #[test]
    fn live_answer_and_reasoning_paint_in_distinct_styles() {
        let reasoning = runtime::LiveBlock {
            block_index: 1,
            kind: runtime::LiveBlockKind::Text(harness_api::TextKind::Reasoning),
            tool_name: None,
            text: "why it works".to_owned(),
        };
        let lines = live_lines(
            &live_state(vec![live_answer("the answer"), reasoning]),
            true,
            40,
            100,
        );
        let text: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert!(
            text.iter().any(|row| row.contains("the answer")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|row| row.contains("why it works")),
            "{text:?}"
        );
        let answer_fg = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("the answer"))
            .map(|span| span.style.fg);
        let reasoning_span = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("why it works"))
            .expect("reasoning span");
        assert_eq!(
            answer_fg,
            Some(Some(margarita_ui::theme::TEXT)),
            "answer paints in body text"
        );
        assert_eq!(
            reasoning_span.style.fg,
            Some(margarita_ui::theme::DIM),
            "reasoning paints dim"
        );
        assert!(
            reasoning_span.style.add_modifier.contains(Modifier::ITALIC),
            "reasoning paints italic"
        );
    }

    #[test]
    fn live_tool_tail_task_and_activity_paint_after_blocks() {
        let mut state = (*live_state(vec![live_answer("hi")])).clone();
        state.tool_tails.push(runtime::LiveToolTail {
            tool_call_id: "call_1".to_owned(),
            tail: "compiling\nlinking".to_owned(),
        });
        state.task_activities.push(runtime::LiveTaskActivity {
            task: "task-9".to_owned(),
            text: "running tests".to_owned(),
        });
        state.activity = Some("reading files".to_owned());
        let lines = live_lines(&state, true, 60, 100);
        let text: String = lines
            .iter()
            .flat_map(|line| line.spans.iter().map(|span| span.content.to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("compiling"), "{text}");
        assert!(text.contains("linking"), "{text}");
        assert!(
            text.contains("task-9") && text.contains("running tests"),
            "{text}"
        );
        assert!(text.contains("reading files"), "{text}");
    }

    #[test]
    fn live_command_output_text_diff_and_other_render_in_view_vocabulary() {
        let mut state = (*live_state(Vec::new())).clone();
        state.command_outputs.push(runtime::CommandOutputView {
            turn: None,
            kind: harness_api::CommandOutputKind::Text,
            title: "Permissions".to_owned(),
            body: "readonly mode".to_owned(),
            meta: harness_api::DataValue::Null,
        });
        state.command_outputs.push(runtime::CommandOutputView {
            turn: None,
            kind: harness_api::CommandOutputKind::Diff,
            title: "Turn 1".to_owned(),
            body: "@@ -1 +1 @@\n-old\n+new".to_owned(),
            meta: harness_api::DataValue::Null,
        });
        state.command_outputs.push(runtime::CommandOutputView {
            turn: None,
            kind: harness_api::CommandOutputKind::Other("html".to_owned()),
            title: "Page".to_owned(),
            body: "<p>hi</p>".to_owned(),
            meta: harness_api::DataValue::Null,
        });
        let lines = live_lines(&state, true, 60, 100);
        let text: String = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Permissions") && text.contains("readonly mode"),
            "{text}"
        );
        assert!(
            text.contains("Turn 1") && text.contains("+ new") && text.contains("- old"),
            "{text}"
        );
        assert!(
            text.contains("Page") && text.contains("html") && text.contains("<p>hi</p>"),
            "{text}"
        );
        let title = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("Permissions"))
            .expect("title span");
        assert_eq!(
            title.style.fg,
            Some(margarita_ui::theme::PERMISSION),
            "command title uses the overlay title colour"
        );
        assert!(
            title.style.add_modifier.contains(Modifier::BOLD),
            "command title is bold"
        );
    }

    #[test]
    fn live_surface_paints_transiently_and_clears_without_touching_rows() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key, vec![item("a1", "committed")]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let rows_before = view.state.ids().len();
        view.set_live(Some(live_state(vec![live_answer("streaming words")])));
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).expect("test backend");
        let paint = |view: &mut TranscriptView, terminal: &mut Terminal<TestBackend>| -> String {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|row| {
                    (0..buffer.area.width)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let shown = paint(&mut view, &mut terminal);
        assert!(shown.contains("streaming words"), "{shown}");
        assert_eq!(
            view.state.ids().len(),
            rows_before,
            "live text never becomes a row"
        );
        view.set_live(None);
        let cleared = paint(&mut view, &mut terminal);
        assert!(
            !cleared.contains("streaming words"),
            "turn end clears the live surface: {cleared}"
        );
        assert!(cleared.contains("committed"), "{cleared}");
    }
    #[test]
    fn live_lines_only_formats_the_viewport_tail() {
        let long: String = (0..500).map(|index| format!("line{index}\n")).collect();
        let text = format!("{long}tail end");
        let state = live_state(vec![live_answer(&text)]);
        let lines = live_lines(&state, true, 40, 3);
        assert!(
            lines.len() <= 3,
            "bounded by the wanted rows: {}",
            lines.len()
        );
        let joined: String = lines
            .iter()
            .flat_map(|line| line.spans.iter().map(|span| span.content.to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("tail end"), "{joined}");
        assert!(
            !joined.contains("line0"),
            "the head of the stream is not formatted: {joined}"
        );
        // A single huge logical line is byte-capped to the same budget.
        let one_line = "x".repeat(100_000);
        let state = live_state(vec![live_answer(&one_line)]);
        let lines = live_lines(&state, true, 40, 2);
        assert!(
            lines.len() <= 2,
            "one huge line still bounds to the viewport: {}",
            lines.len()
        );
    }

    #[test]
    fn repeated_paints_with_unchanged_live_state_reuse_the_cache() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key, vec![item("a1", "committed")]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.set_live(Some(live_state(vec![live_answer("streaming words")])));
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).expect("test backend");
        let paint = |view: &mut TranscriptView, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
        };
        paint(&mut view, &mut terminal);
        let first = view.live_cache_lines().expect("live lines cached");
        assert!(!first.is_empty(), "the live surface painted");
        // Spinner-shaped repaints find the same Arc state: no rebuild.
        paint(&mut view, &mut terminal);
        paint(&mut view, &mut terminal);
        let again = view.live_cache_lines().expect("live lines still cached");
        assert!(
            Arc::ptr_eq(&first, &again),
            "unchanged live state reuses the cached lines"
        );
        // A new live state Arc is a new stream position: rebuild once.
        view.set_live(Some(live_state(vec![live_answer("different words")])));
        paint(&mut view, &mut terminal);
        let rebuilt = view.live_cache_lines().expect("live lines rebuilt");
        assert!(
            !Arc::ptr_eq(&first, &rebuilt),
            "a changed live state does not reuse stale lines"
        );
        let buffer = terminal.backend().buffer();
        let shown: String = (0..buffer.area.height)
            .map(|row| {
                (0..buffer.area.width)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains("different words"), "{shown}");
        view.set_live(None);
        paint(&mut view, &mut terminal);
        assert!(
            view.live_cache_lines().is_none(),
            "turn end drops the cache with the state"
        );
    }
    #[test]
    fn a_compaction_or_error_owns_the_throbber_in_its_tone_without_a_row() {
        use margarita_ui::throbber::Tone;
        let key = session("ses_m7");
        let mut view = TranscriptView::new();
        let full = conversation_items(key, vec![item("a1", "latest output")]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let cases = [
            (
                "Compacting the context…",
                Tone::Compaction,
                margarita_ui::theme::GOAL,
            ),
            (
                "upstream returned 500",
                Tone::Error,
                margarita_ui::theme::ERROR,
            ),
            (
                "reading files",
                Tone::Accent,
                margarita_ui::theme::DEFAULT_ACCENT,
            ),
        ];
        for (label, tone, solid) in cases {
            view.set_activity(Some(margarita_ui::throbber::Facts {
                phase: margarita_ui::throbber::Phase::Running,
                started_at_ms: margarita_ui::throbber::now_ms().saturating_sub(3_000),
                completed_label: None,
                output_tokens: None,
                activity: None,
                seed: 1,
                reduced_motion: true,
                ascii: false,
                label_override: Some(label.to_owned()),
                tone,
                stall: 0,
            }));
            let mut terminal = Terminal::new(TestBackend::new(80, 6)).expect("test backend");
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw transcript");
            let buffer = terminal.backend().buffer();
            let mut hits = Vec::new();
            for row in 0..buffer.area.height {
                let text: String = (0..buffer.area.width)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect();
                if let Some(at) = text.find(label) {
                    hits.push((row, text[..at].chars().count()));
                }
            }
            assert_eq!(
                hits.len(),
                1,
                "{label}: one throbber row, no transcript row"
            );
            let (row, column) = hits[0];
            let fg = buffer.cell((column as u16, row)).expect("cell").fg;
            if tone == Tone::Accent {
                assert_ne!(fg, margarita_ui::theme::ERROR, "{label}: accent, not red");
                assert_ne!(fg, margarita_ui::theme::GOAL, "{label}: accent, not blue");
            } else {
                assert_eq!(fg, solid, "{label}: paints its tone");
            }
        }
    }

    fn compaction_item(heading: &str, body: &str) -> Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(item("compaction", body)).expect("single owner");
        value.kind = ItemKind::Compaction;
        value.heading = heading.to_owned();
        value.status = ItemStatus::Marker;
        Arc::new(value)
    }

    fn rendered_compaction(body: &str, width: u16) -> (Vec<LayoutLine>, String) {
        let key = session("ses_a");
        let full = conversation_items(key, vec![compaction_item("Context compacted", body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let lines: Vec<LayoutLine> = view.row_lines(0, width).iter().cloned().collect();
        let text = rendered(&lines);
        (lines, text)
    }

    #[test]
    fn compaction_row_paints_the_approved_line_once_in_its_gutter_and_tone() {
        let body = "Context compacted · 106k → 9k tokens · restored 5 files, 3 skills";
        for width in [120u16, 80, 60, 40] {
            let (lines, text) = rendered_compaction(body, width);
            let painted: Vec<&LayoutLine> = lines
                .iter()
                .filter(|line| !line_text(line).is_empty())
                .collect();
            let rows: Vec<String> = painted.iter().map(|line| line_text(line)).collect();
            assert_eq!(
                text.matches("Context compacted").count(),
                1,
                "heading and body appear once at width {width}: {rows:?}"
            );
            assert!(
                !text.contains("completed"),
                "the old word is gone at width {width}: {rows:?}"
            );
            assert!(
                rows[0].starts_with("  Context compacted"),
                "the two-space gutter stays at width {width}: {rows:?}"
            );
            for line in &rows {
                assert!(
                    super::display_width(line) <= usize::from(width),
                    "line fits at width {width}: {line:?}"
                );
                assert!(
                    !line.ends_with(' '),
                    "no trailing space at width {width}: {rows:?}"
                );
            }
            for line in rows.iter().skip(1) {
                assert!(
                    !line.starts_with(' '),
                    "no stray leading space on a continuation at width {width}: {rows:?}"
                );
            }
            let joined = rows.join(" ");
            assert_eq!(
                joined,
                format!("  {body}"),
                "wrapping keeps every word at width {width}"
            );
            for line in painted {
                for span in &line.spans {
                    if !span.content.is_empty() {
                        assert_eq!(
                            span.style.fg,
                            Some(margarita_ui::theme::DIM),
                            "the row keeps its dim tone at width {width}"
                        );
                    }
                }
            }
            if width >= 80 {
                assert_eq!(rows.len(), 1, "fits on one row at width {width}: {rows:?}");
            } else {
                assert!(rows.len() > 1, "wraps at width {width}: {rows:?}");
            }
        }
    }

    #[test]
    fn failed_and_interrupted_compaction_rows_paint_their_approved_lines() {
        let bodies = [
            "Context compaction failed · summary request timed out",
            "Context compaction interrupted · context unchanged",
        ];
        for body in bodies {
            for width in [80u16, 40] {
                let (_, text) = rendered_compaction(body, width);
                let rows: Vec<String> = text
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect();
                assert_eq!(
                    rows.join(" "),
                    format!("  {body}"),
                    "the approved line survives wrapping at width {width}: {rows:?}"
                );
                assert!(
                    !text.contains("Context compacted"),
                    "the generic heading is not repeated at width {width}: {rows:?}"
                );
            }
        }
    }

    #[test]
    fn running_turn_marker_is_painted_inside_the_transcript_viewport() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key, vec![item("a1", "latest output")]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let start = margarita_ui::throbber::now_ms().saturating_sub(3_000);
        view.set_activity(Some(margarita_ui::throbber::Facts {
            phase: margarita_ui::throbber::Phase::Running,
            started_at_ms: start,
            completed_label: None,
            output_tokens: None,
            activity: Some(margarita_ui::throbber::Activity::Shell),
            seed: 1,
            reduced_motion: true,
            ascii: false,
            label_override: None,
            tone: margarita_ui::throbber::Tone::Accent,
            stall: 0,
        }));
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).expect("test backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw transcript");
        let buffer = terminal.backend().buffer();
        let mut rows = Vec::new();
        for row in 0..buffer.area.height {
            let text: String = (0..buffer.area.width)
                .filter_map(|column| buffer.cell((column, row)))
                .map(|cell| cell.symbol().to_owned())
                .collect();
            rows.push(text.trim_end().to_owned());
        }
        assert!(
            rows.iter()
                .any(|row| row.contains("3s") && row.starts_with('◜')),
            "the running turn must be a transcript row with a glyph, verb and age: {rows:?}"
        );
    }

    #[test]
    fn waiting_prompts_sit_between_the_output_and_the_throbber() {
        let key = session("ses_a");
        let full = conversation_items(key, vec![item("a1", "latest output")]);
        for (height, shown) in [(20, 3), (12, 3), (8, 2), (6, 0)] {
            let mut view = TranscriptView::new();
            view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
            view.set_queued(
                ["next one", "next two", "next three"]
                    .map(ratatui::text::Line::from)
                    .into(),
            );
            view.set_activity(Some(margarita_ui::throbber::Facts {
                phase: margarita_ui::throbber::Phase::Running,
                started_at_ms: margarita_ui::throbber::now_ms(),
                completed_label: None,
                output_tokens: None,
                activity: None,
                seed: 1,
                reduced_motion: true,
                ascii: false,
                label_override: Some("busy".to_owned()),
                tone: margarita_ui::throbber::Tone::Accent,
                stall: 0,
            }));
            let mut terminal = Terminal::new(TestBackend::new(40, height)).expect("backend");
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("render");
            let rows: Vec<String> = (0..height)
                .map(|y| {
                    (0..40)
                        .filter_map(|x| terminal.backend().buffer().cell((x, y)))
                        .map(ratatui::buffer::Cell::symbol)
                        .collect()
                })
                .collect();
            let find = |text: &str| rows.iter().position(|row| row.contains(text));
            let output = find("latest output").expect("the reply stays visible");
            let throbber = find("busy").expect("the throbber stays visible");
            let queued: Vec<usize> = (0..rows.len())
                .filter(|row| rows[*row].contains("next "))
                .collect();
            assert_eq!(queued.len(), shown, "height {height}: {rows:#?}");
            assert!(
                queued.iter().all(|row| output < *row && *row < throbber),
                "height {height}: {rows:#?}"
            );
        }
    }

    #[test]
    fn running_marker_has_a_state_verb_and_scrolls_away_with_history() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let rows = vec![
            item("a1", "first answer"),
            item("a2", "second answer"),
            item("a3", "latest answer"),
        ];
        let full = conversation_items(key, rows);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let start = margarita_ui::throbber::now_ms().saturating_sub(13 * 60_000 + 3_000);
        view.set_activity(Some(margarita_ui::throbber::Facts {
            phase: margarita_ui::throbber::Phase::Running,
            started_at_ms: start,
            completed_label: None,
            output_tokens: None,
            activity: Some(margarita_ui::throbber::Activity::Shell),
            seed: 3,
            reduced_motion: true,
            ascii: false,
            label_override: None,
            tone: margarita_ui::throbber::Tone::Accent,
            stall: 0,
        }));
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).expect("test backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw tail");
        let buffer = terminal.backend().buffer();
        let painted = |row: u16| -> String {
            (0..80)
                .filter_map(|column| buffer.cell((column, row)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        let marker = (0..8)
            .map(painted)
            .find(|line| line.starts_with('◜'))
            .expect("an orbit glyph is painted in the transcript");
        assert!(marker.contains('…'), "a verb follows the glyph: {marker:?}");
        assert!(
            marker.contains("13m 3s"),
            "dim age follows the verb: {marker:?}"
        );
        let index = (0..8)
            .map(painted)
            .position(|line| line.starts_with('◜'))
            .expect("marker");
        assert!(index > 0, "there is a blank row above the marker");
        assert!(
            painted((index - 1) as u16).is_empty(),
            "the reference leaves one row of space above the indicator"
        );

        view.scroll(2, 80, 8);
        assert!(!view.follow_tail, "scrolling up leaves the live tail");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw history");
        let history = terminal.backend().buffer();
        let any_marker = (0..8).any(|row| {
            (0..80)
                .filter_map(|column| history.cell((column, row)))
                .any(|cell| cell.symbol() == "◜")
        });
        assert!(
            !any_marker,
            "the live marker must scroll away with the turn it monitors"
        );
    }

    #[test]
    fn the_passed_prompt_sticks_to_the_top_only_while_reading_history() {
        let key = session("ses_a");
        let mut items = vec![item("a0", "earlier answer")];
        let mut prompt = (*item("prompt", "what changed?")).clone();
        prompt.kind = ItemKind::UserText;
        items.push(Arc::new(prompt));
        for index in 0..30 {
            items.push(item(&format!("r{index}"), &format!("reply {index}")));
        }
        let full = conversation_items(key, items);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).expect("terminal");
        let top = |terminal: &Terminal<TestBackend>| -> String {
            let buffer = terminal.backend().buffer();
            (0..40)
                .filter_map(|column| buffer.cell((column, 0)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw tail");
        assert!(
            !top(&terminal).contains("what changed?"),
            "the tail lets it go"
        );

        view.scroll(10, 40, 8);
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw history");
        assert_eq!(top(&terminal), "❯ what changed?", "pinned once passed");

        view.scroll(1000, 40, 8);
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw top");
        assert!(
            !top(&terminal).contains("what changed?"),
            "nothing is pinned before the prompt is reached"
        );
    }

    #[test]
    fn scrolling_one_line_at_a_time_reaches_the_top_and_back_to_the_tail() {
        let key = session("ses_a");
        let rows: Vec<(String, String)> = (0..12)
            .map(|index| (format!("r{index}"), format!("reply {index}")))
            .collect();
        let borrowed: Vec<(&str, &str)> = rows
            .iter()
            .map(|(id, body)| (id.as_str(), body.as_str()))
            .collect();
        let full = conversation(key, &borrowed);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw");
        // 12 blocks of two lines: 24 lines, six visible.
        for _ in 0..30 {
            view.scroll(1, 40, 6);
        }
        let anchor = view.anchor.clone().expect("reading");
        assert_eq!(view.row_index(&anchor.id), Some(0), "the top is reachable");
        for _ in 0..30 {
            view.scroll(-1, 40, 6);
        }
        assert!(
            view.follow_tail,
            "scrolling down to the end follows the tail"
        );
    }

    #[test]
    fn a_wheel_step_from_the_tail_moves_the_view_by_that_step() {
        let key = session("ses_w");
        let rows: Vec<(String, String)> = (0..20)
            .map(|index| (format!("r{index}"), format!("reply {index}")))
            .collect();
        let borrowed: Vec<(&str, &str)> = rows
            .iter()
            .map(|(id, body)| (id.as_str(), body.as_str()))
            .collect();
        let mut view = TranscriptView::new();
        view.apply(
            Some(&conversation(key, &borrowed)),
            presentation::CallDetail::Itemized,
            &[],
        );
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        let mut screen = |view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..6)
                .map(|row| {
                    (0..40)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .filter(|line| !line.is_empty())
                .count()
        };
        let _full = screen(&mut view);
        view.scroll(3, 40, 6);
        // C2-08: scrolled up, the bottom row carries the pill (covering one
        // text row), so the count drops by the covered line, not to empty.
        assert!(!view.follows_tail());
        // The pill row itself is non-empty text, so the count can drop by the
        // covered line minus the pill line; it must stay a full screen.
        let shown = screen(&mut view);
        assert!(
            shown >= _full.saturating_sub(2),
            "shown {shown} vs full {_full}"
        );
        view.scroll(-3, 40, 6);
        assert!(view.follows_tail());
    }

    #[test]
    fn the_header_sits_above_the_first_row_and_new_rows_show_a_pill() {
        let key = session("ses_a");
        let rows: Vec<(String, String)> = (0..12)
            .map(|index| (format!("r{index}"), format!("reply {index}")))
            .collect();
        let borrowed: Vec<(&str, &str)> = rows
            .iter()
            .map(|(id, body)| (id.as_str(), body.as_str()))
            .collect();
        let full = conversation(key.clone(), &borrowed);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.set_header(Arc::from(vec![
            ratatui::text::Line::from("HEADER A"),
            ratatui::text::Line::from("HEADER B"),
        ]));
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        let screen = |terminal: &mut Terminal<TestBackend>, view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..6)
                .map(|row| {
                    (0..40)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert!(!screen(&mut terminal, &mut view).contains(&"HEADER A".to_owned()));
        for _ in 0..40 {
            view.scroll(1, 40, 6);
        }
        let top = screen(&mut terminal, &mut view);
        assert_eq!(top[0], "HEADER A", "{top:?}");
        assert_eq!(top[1], "HEADER B", "{top:?}");
        // Two new rows arrive while reading.
        let mut more = borrowed.clone();
        more.push(("r12", "reply 12"));
        more.push(("r13", "reply 13"));
        view.apply(
            Some(&conversation(key, &more)),
            presentation::CallDetail::Grouped,
            &[],
        );
        let reading = screen(&mut terminal, &mut view);
        // The pill overlays only the middle of the row, not the whole row.
        assert!(
            reading[5].contains("2 new messages (ctrl+End) ↓"),
            "{reading:?}"
        );
        assert!(view.pill_at(20, 5));
        view.jump_to_tail();
        let tail = screen(&mut terminal, &mut view);
        assert!(!tail[5].contains("new"), "{tail:?}");
        for _ in 0..40 {
            view.scroll(-1, 40, 6);
        }
        assert!(
            view.follow_tail,
            "scrolling back down through the header returns"
        );
    }

    #[test]
    fn pill_shows_jump_to_bottom_when_nothing_new_and_counts_only_messages() {
        let key = session("ses_a");
        let base = conversation_items(
            key.clone(),
            vec![
                item("a0", "answer"),
                group_item("g0", vec![child("c0", "Read a.rs", ItemStatus::Completed)]),
            ],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&base), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).expect("terminal");
        let bottom = |terminal: &mut Terminal<TestBackend>, view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..80)
                .filter_map(|column| buffer.cell((column, 5)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
        };
        assert!(
            !bottom(&mut terminal, &mut view).contains("Jump to bottom"),
            "tail: no pill"
        );
        // Enough history to scroll: prepend older messages, then scroll up.
        let mut items: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items.push(item("a0", "answer"));
        items.push(group_item(
            "g0",
            vec![child("c0", "Read a.rs", ItemStatus::Completed)],
        ));
        view.apply(
            Some(&conversation_items(key.clone(), items)),
            presentation::CallDetail::Grouped,
            &[],
        );
        view.scroll(2, 80, 6);
        assert!(
            bottom(&mut terminal, &mut view).contains("Jump to bottom (ctrl+End) ↓"),
            "nothing new yet"
        );
        assert!(view.pill_at(40, 5));
        // New tool rows alone do not count as messages: append another group.
        let mut items2: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items2.push(item("a0", "answer"));
        items2.push(group_item(
            "g0",
            vec![child("c0", "Read a.rs", ItemStatus::Completed)],
        ));
        items2.push(group_item(
            "g1",
            vec![child("c1", "Shell make", ItemStatus::Completed)],
        ));
        view.apply(
            Some(&conversation_items(key.clone(), items2)),
            presentation::CallDetail::Grouped,
            &[],
        );
        let after_tool = bottom(&mut terminal, &mut view);
        assert!(
            after_tool.contains("Jump to bottom"),
            "tool rows do not count: {after_tool}"
        );
        // Two new assistant messages count.
        let mut items3: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items3.push(item("a0", "answer"));
        items3.push(group_item(
            "g0",
            vec![child("c0", "Read a.rs", ItemStatus::Completed)],
        ));
        items3.push(group_item(
            "g1",
            vec![child("c1", "Shell make", ItemStatus::Completed)],
        ));
        items3.push(item("a1", "next answer"));
        items3.push(item("a2", "another answer"));
        view.apply(
            Some(&conversation_items(key, items3)),
            presentation::CallDetail::Grouped,
            &[],
        );
        assert!(bottom(&mut terminal, &mut view).contains("2 new messages (ctrl+End) ↓"));
        view.jump_to_tail();
        assert!(!bottom(&mut terminal, &mut view).contains("new messages"));
    }

    #[test]
    fn keyboard_focus_selects_and_discloses_groups() {
        let key = session("ses_a");
        let group = group_item(
            "group",
            vec![
                child("read-a", "Read a.rs", ItemStatus::Completed),
                child("read-b", "Read b.rs", ItemStatus::Completed),
            ],
        );
        let full = conversation_items(key, vec![group]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        let draw = |terminal: &mut Terminal<TestBackend>, view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..6)
                .map(|row| {
                    (0..40)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert!(!view.toggle_focused(), "nothing is selected yet");
        view.move_focus(super::FocusStep::Previous, 40, 6);
        let screen = draw(&mut terminal, &mut view);
        assert_eq!(screen[1], "▸  Read 2 files  (Enter)", "{screen:?}");
        assert!(view.toggle_focused());
        let screen = draw(&mut terminal, &mut view);
        assert!(
            screen.iter().any(|line| line.contains("   ● Read(a.rs)")),
            "{screen:?}"
        );
        view.clear_focus();
        let screen = draw(&mut terminal, &mut view);
        assert_eq!(screen[1], "   Read 2 files", "typing returns focus");
    }

    #[test]
    fn background_hint_waits_for_a_long_running_shell() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let shell = shell_item("shell", "cargo test", "first", ItemStatus::Running);
        let full = conversation_items(key, vec![shell]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let id = view.state.ids()[0].clone();
        view.running_since = Some((id, Instant::now()));
        assert!(!view.background_hint());
        view.running_since = Some((
            view.state.ids()[0].clone(),
            Instant::now()
                .checked_sub(Duration::from_secs(1))
                .expect("earlier"),
        ));
        assert!(!view.background_hint(), "before the 2 s threshold");
        view.running_since = Some((
            view.state.ids()[0].clone(),
            Instant::now()
                .checked_sub(Duration::from_secs(3))
                .expect("earlier"),
        ));
        assert!(view.background_hint());
    }

    #[test]
    fn transient_snapshot_keeps_the_reading_position() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(
            key.clone(),
            &[("a", "alpha"), ("b", "bravo"), ("c", "charlie")],
        );
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.scroll(1, 80, 8);
        assert!(!view.follows_tail());
        let anchor = view.anchor.clone();

        assert_eq!(
            view.apply(None, presentation::CallDetail::Grouped, &[]),
            presentation::ListPlan::None
        );
        assert_eq!(view.anchor, anchor);
        assert!(!view.follows_tail());

        let other = conversation(session("ses_b"), &[("x", "xray")]);
        view.apply(Some(&other), presentation::CallDetail::Grouped, &[]);
        assert_eq!(view.anchor, anchor);
        assert!(!view.follows_tail());
    }

    #[test]
    fn prepending_older_history_keeps_the_anchored_row() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let tail = conversation(
            key.clone(),
            &[
                ("c", "charlie"),
                ("d", "delta"),
                ("e", "echo"),
                ("f", "foxtrot"),
            ],
        );
        view.apply(Some(&tail), presentation::CallDetail::Grouped, &[]);
        view.scroll(2, 40, 4);
        assert!(!view.follows_tail());
        let anchored = view
            .anchor
            .as_ref()
            .and_then(|anchor| anchor.source.clone())
            .expect("a scrolled view has a source anchor");
        let full = conversation(
            key,
            &[
                ("a", "alpha"),
                ("b", "bravo"),
                ("c", "charlie"),
                ("d", "delta"),
                ("e", "echo"),
                ("f", "foxtrot"),
            ],
        );
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        assert!(
            !view.follows_tail(),
            "older history must not jump the reader to the tail"
        );
        assert_eq!(
            view.anchor
                .as_ref()
                .and_then(|anchor| anchor.source.clone()),
            Some(anchored),
            "the same row stays anchored after a prepend"
        );
    }

    #[test]
    fn removing_the_anchored_item_keeps_the_reader_in_history() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(
            key.clone(),
            &[("a", "alpha"), ("b", "bravo"), ("c", "charlie")],
        );
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.scroll(1, 80, 8);
        assert!(!view.follows_tail());

        let trimmed = conversation(key, &[("a", "alpha"), ("c", "charlie")]);
        view.apply(Some(&trimmed), presentation::CallDetail::Grouped, &[]);
        assert!(
            !view.follows_tail(),
            "losing a row must never jump the reader to the tail"
        );
        assert!(view.anchor.is_some());
    }

    #[test]
    fn losing_every_anchored_row_keeps_the_place_and_line_offset_not_the_top() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(
            key.clone(),
            &[
                ("a", "alpha"),
                ("b", "bravo"),
                ("c", "charlie"),
                ("d", "delta"),
                ("e", "echo"),
            ],
        );
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.anchor = view.anchor_at(3);
        view.anchor.as_mut().expect("anchored").byte_offset = 4;

        let replaced = conversation(key, &[("x", "xray"), ("y", "yankee")]);
        view.apply(Some(&replaced), presentation::CallDetail::Grouped, &[]);

        let anchor = view.anchor.clone().expect("still reading history");
        assert_eq!(
            view.row_index(&anchor.id),
            Some(1),
            "the anchor stays at its old position, clamped to the new bottom, not row 0"
        );
        assert_eq!(anchor.byte_offset, 4, "the line offset survives the move");
    }

    #[test]
    fn layout_cache_evicts_the_least_recently_used_entry() {
        let mut view = TranscriptView::new();
        view.apply(
            Some(&conversation(session("ses_a"), &[("a", "alpha")])),
            presentation::CallDetail::Grouped,
            &[],
        );
        let id = view.state.ids()[0].clone();
        let key = |width: u16| LayoutCacheKey {
            working: false,
            id: id.clone(),
            revision: 0,
            width,
            detailed: false,
            child_pages: Vec::new(),
            shell_size: None,
            background_hint: false,
            reduced_motion: false,
            tails_due: Vec::new(),
        };
        let empty = || -> Arc<[LayoutLine]> { Arc::from(Vec::<LayoutLine>::new()) };
        let mut cache = LayoutCache::default();
        for width in 0..u16::try_from(LAYOUT_CACHE_ROWS).expect("the row bound fits in u16") {
            cache.insert(key(width), empty());
        }

        assert!(cache.get(&key(0)).is_some(), "width 0 is now most recent");
        cache.insert(key(999), empty());

        assert!(
            cache.get(&key(1)).is_none(),
            "the oldest untouched entry is the one evicted"
        );
        assert!(cache.get(&key(0)).is_some(), "a hit keeps its entry");
        assert_eq!(cache.map.len(), LAYOUT_CACHE_ROWS);
        assert_eq!(cache.recency.len(), LAYOUT_CACHE_ROWS);
    }

    #[test]
    fn a_running_shell_is_tracked_when_the_snapshot_applies_without_a_paint() {
        let key = session("ses_a");
        let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
        shell_child.name = "bash".to_owned();
        shell_child.kind = harness_api::ToolKind::Shell;
        let full = conversation_items(key, vec![group_item("g", vec![shell_child])]);
        let mut view = TranscriptView::new();

        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);

        let row = view.state.ids()[0].clone();
        assert_eq!(
            view.running_since.as_ref().map(|(id, _)| id),
            Some(&row),
            "the live shell is known from the snapshot, before any frame is drawn"
        );
    }

    #[test]
    fn the_new_message_count_starts_when_the_reader_leaves_not_at_the_next_paint() {
        let key = session("ses_a");
        let mut items: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items.push(item("a0", "answer"));
        let mut view = TranscriptView::new();
        view.apply(
            Some(&conversation_items(key.clone(), items.clone())),
            presentation::CallDetail::Grouped,
            &[],
        );
        view.scroll(2, 80, 6);

        // The reader leaves the tail; two replies arrive before any frame.
        items.push(item("r12", "reply 12"));
        items.push(item("r13", "reply 13"));
        view.apply(
            Some(&conversation_items(key, items)),
            presentation::CallDetail::Grouped,
            &[],
        );

        let mut terminal = Terminal::new(TestBackend::new(80, 6)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let bottom: String = (0..80)
            .filter_map(|column| buffer.cell((column, 5)))
            .map(|cell| cell.symbol().to_owned())
            .collect();
        assert!(bottom.contains("2 new messages"), "{bottom}");
    }

    #[test]
    fn streaming_increments_match_rendering_the_whole_message_at_once() {
        let key = session("ses_stream");
        let mut view = TranscriptView::new();
        let body: String = (0..300)
            .map(|paragraph| format!("Paragraph {paragraph} has several ordinary words in it."))
            .collect::<Vec<_>>()
            .join("\n\n");
        assert!(body.len() > 2048, "fixture exercises the prefix cache");
        #[expect(
            unused_assignments,
            reason = "the initial None is overwritten inside the loop before any read of incremental"
        )]
        let mut incremental: Option<Arc<[LayoutLine]>> = None;
        let mut step = 0usize;
        while step < body.len() {
            let partial = &body[..step.min(body.len())];
            let mut streamed = item("stream", partial);
            // The fixture helper fixes content_rev at 1; a real stream
            // bumps it per delta, which is what invalidates the cache.
            Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
            let full = conversation_items(key.clone(), vec![streamed]);
            view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
            drop(view.row_lines(0, 80));
            step += 100;
        }
        let mut streamed_item = item("stream", &body);
        Arc::get_mut(&mut streamed_item)
            .expect("fresh item")
            .content_rev = u64::MAX;
        let full = conversation_items(key.clone(), vec![streamed_item]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        incremental = Some(view.row_lines(0, 80));
        let mut fresh = TranscriptView::new();
        let full = conversation(key, &[("stream", &body)]);
        fresh.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let once = fresh.row_lines(0, 80);
        // Full span text, styles and start offsets, not joined text
        // alone: a seam that drifted in style or offset must fail here,
        // against both the fresh split render and the whole-message one.
        let streamed = line_facts(&incremental.expect("streamed lines"));
        assert_eq!(streamed, line_facts(&once), "incremental vs fresh");
        assert_eq!(
            streamed,
            line_facts(&whole_message_lines(&body, 80)),
            "incremental vs whole-message render"
        );
    }

    #[test]
    fn a_fence_is_never_cut_by_the_stream_split() {
        let mut body = "intro\n\n".repeat(300);
        body.push_str("```rust\nfn main() {}\n\nmore code\n```\n\nafter\n");
        let split = TranscriptView::stream_split(&body, 2048).expect("a split exists");
        let before = &body[..split];
        // The fence opener is in the tail or the closer balances the prefix:
        // the prefix must not end inside the fence.
        let fences = before.matches("```").count();
        assert_eq!(fences % 2, 0, "split at {split} cuts inside a fence");
    }

    #[test]
    fn streaming_delta_renders_only_a_bounded_delta() {
        // Per-delta work is measured in source bytes handed to the
        // Markdown renderer, not wall time: once the stream prefix is
        // established, one more small delta must render only the delta
        // plus the bounded tail, never the whole message again.
        let key = session("ses_stream");
        let mut view = TranscriptView::new();
        let body: String = (0..400)
            .map(|paragraph| format!("Paragraph {paragraph} has several ordinary words in it."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut step = 0usize;
        while step < 8192 {
            let partial = &body[..step.min(body.len())];
            let mut streamed = item("stream", partial);
            Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
            let full = conversation_items(key.clone(), vec![streamed]);
            view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
            drop(view.row_lines(0, 80));
            step += 100;
        }
        assert!(
            view.stream_prefix.is_some(),
            "the stream prefix cache engages on a long reply"
        );
        super::markdown::reset_rendered_source_bytes();
        let partial = &body[..step.min(body.len())];
        let mut streamed = item("stream", partial);
        Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
        let full = conversation_items(key.clone(), vec![streamed]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        drop(view.row_lines(0, 80));
        let rendered = super::markdown::rendered_source_bytes();
        assert!(
            rendered < 4096,
            "one delta after an 8 KiB prefix rendered {rendered} source bytes"
        );
    }

    #[test]
    fn stream_split_fallback_bounds_the_tail_of_a_single_paragraph() {
        // No blank line anywhere: the paragraph split cannot engage, so
        // the fallback must pick a word boundary at least 2048 bytes in
        // that leaves a byte-bounded tail, never cutting a word.
        let body: String = (0..3000)
            .map(|index| format!("w{index}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            TranscriptView::stream_split(&body, 2048).is_none(),
            "fixture has no blank-line split"
        );
        let split =
            TranscriptView::stream_split_fallback(&body, 2048).expect("a fallback split exists");
        assert!(split >= 2048, "prefix reaches the minimum: {split}");
        let tail = body.len() - split;
        assert!(
            tail <= 4096 + 8,
            "tail stays byte-bounded: {tail} bytes for a {}-byte body",
            body.len()
        );
        assert_eq!(
            body.as_bytes()[split],
            b' ',
            "split sits on a word boundary"
        );
        assert!(
            !body[..split].ends_with(' '),
            "prefix does not end mid-separator"
        );
    }

    #[test]
    fn streaming_single_paragraph_renders_only_a_bounded_delta() {
        // A long single-paragraph reply (no blank lines) streams through
        // the fallback split: after the prefix is established, one more
        // small delta renders only the extension plus the bounded tail,
        // and the composed lines equal the whole-message render.
        let key = session("ses_stream_single");
        let mut view = TranscriptView::new();
        let body: String = (0..3000)
            .map(|index| format!("w{index}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(body.len() > 16_384, "fixture is a long reply");
        let mut step = 0usize;
        let measure_at = 16_384usize;
        let mut measured = None;
        while step < body.len() {
            let partial = &body[..step.min(body.len())];
            let mut streamed = item("stream", partial);
            Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
            let full = conversation_items(key.clone(), vec![streamed]);
            view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
            if step >= measure_at && measured.is_none() {
                super::markdown::reset_rendered_source_bytes();
                drop(view.row_lines(0, 80));
                measured = Some(super::markdown::rendered_source_bytes());
            } else {
                drop(view.row_lines(0, 80));
            }
            step += 100;
        }
        let rendered = measured.expect("a delta past 16 KiB was measured");
        assert!(
            rendered < 8192,
            "one delta after a 16 KiB single-paragraph prefix rendered              {rendered} source bytes"
        );
        {
            let cache = view.stream_prefix.as_ref();
            let prefix = cache.as_ref().expect("fallback prefix is cached");
            assert!(!prefix.paragraph, "the fallback split engaged");
            assert!(prefix.prefix_len >= 2048, "prefix reaches the minimum");
            assert!(
                body.len() - prefix.prefix_len <= 8192,
                "cached prefix leaves a byte-bounded tail"
            );
        }
        // The fully streamed reply paints exactly like the
        // whole-message render: the seam merges, it does not rewrap.
        let mut final_item = item("stream", &body);
        Arc::get_mut(&mut final_item)
            .expect("fresh item")
            .content_rev = u64::MAX - 1;
        let full = conversation_items(key, vec![final_item]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let lines = view.row_lines(0, 80);
        assert_eq!(
            line_facts(&lines),
            line_facts(&whole_message_lines(&body, 80)),
            "single-paragraph split render matches the whole-message render"
        );
    }

    #[test]
    fn a_long_finished_row_is_layout_cached_on_repaint() {
        // Past the old 16 KiB per-row gate a finished row was never
        // cached and re-sanitized/re-wrapped on every repaint; the
        // cache now bounds total bytes instead of refusing long rows.
        let key = session("ses_long_row");
        let body = "word ".repeat(6000);
        assert!(body.len() > 16_384, "fixture past the old per-row gate");
        let conv = conversation_items(key, vec![item("a0", &body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
        let first = view.row_lines(0, 80);
        assert!(!first.is_empty());
        assert!(
            !view.layout_cache.map.is_empty(),
            "a long finished row enters the layout cache"
        );
        assert!(
            view.layout_cache.bytes > 16_384,
            "the cached entry covers the long row"
        );
    }

    #[test]
    fn a_running_row_is_layout_cached_and_reused_across_frames() {
        // The pulse and the elapsed label are placeholders that paint fills,
        // so a running row's layout is the same on every frame.
        let key = session("ses_running_child");
        let running = child("c1", "Read a.rs", ItemStatus::Running);
        let group = group_item("g0", vec![running]);
        let conv = conversation_items(key, vec![group]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).expect("test backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("first frame");
        let hits_after_first = view.layout_cache.hits;
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("second frame");
        assert_eq!(
            view.layout_cache.hits,
            hits_after_first + 1,
            "the running row is served from the layout cache on frame two"
        );
    }

    #[test]
    fn painted_pulse_alternates_on_the_clock_and_holds_under_reduced_motion() {
        use margarita_ui::theme;

        use super::paint::dot_color;

        assert_eq!(
            dot_color(ItemStatus::Running, crate::paint::DotPulse::Pulsing, 0),
            theme::DIM
        );
        assert_eq!(
            dot_color(ItemStatus::Running, crate::paint::DotPulse::Pulsing, 600),
            theme::TEXT
        );
        assert_eq!(
            dot_color(ItemStatus::Running, crate::paint::DotPulse::Pulsing, 1200),
            theme::DIM
        );
        assert_eq!(
            dot_color(ItemStatus::Running, crate::paint::DotPulse::Steady, 600),
            theme::DIM
        );
        assert_eq!(
            dot_color(ItemStatus::Failed, crate::paint::DotPulse::Pulsing, 600),
            theme::ERROR
        );
    }

    #[test]
    fn shell_elapsed_updates_in_paint_while_the_cached_row_stays() {
        let key = session("ses_a");
        let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
        shell_child.name = "bash".to_owned();
        shell_child.kind = harness_api::ToolKind::Shell;
        let full = conversation_items(key, vec![group_item("g", vec![shell_child])]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let id = TranscriptItemId::from_encoded("sh1");
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).expect("test backend");
        let paint = |view: &mut TranscriptView, terminal: &mut Terminal<TestBackend>| -> String {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|row| {
                    (0..buffer.area.width)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        view.running_seen
            .insert(id.clone(), Instant::now() - Duration::from_secs(3));
        let early = paint(&mut view, &mut terminal);
        let hits = view.layout_cache.hits;
        // Same tail state, later clock: the layout is reused, the label is not.
        view.running_seen
            .insert(id, Instant::now() - Duration::from_secs(42));
        let late = paint(&mut view, &mut terminal);
        assert_eq!(view.layout_cache.hits, hits + 1, "the tail is still due");
        assert!(early.contains("Running…"), "{early}");
        assert!(late.contains("Running…"), "{late}");
        assert_ne!(early, late, "the elapsed label moves on paint");
    }

    #[test]
    fn switching_detail_rebuilds_wrapped_layout() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(key, &[("a", "alpha"), ("b", "bravo")]);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let compact = view.row_lines(0, 80);
        assert_eq!(compact.len(), 2, "one blank row precedes every block");
        assert!(view.row_lines(0, 3).len() > 2, "a narrow width rewraps");

        view.apply(Some(&full), presentation::CallDetail::Itemized, &[]);
        let detailed = view.row_lines(0, 80);
        assert_eq!(detailed.len(), 2, "Detailed keeps the same block spacing");
    }

    #[test]
    fn a_long_transcript_keeps_a_bounded_cache_and_its_anchor_across_resize() {
        let key = session("ses_long");
        let items: Vec<std::sync::Arc<TranscriptItem>> = (0..10_000)
            .map(|index| item(&format!("row{index:05}"), "short message"))
            .collect();
        let conversation = conversation_items(key, items);
        let mut view = TranscriptView::new();
        view.apply(Some(&conversation), presentation::CallDetail::Grouped, &[]);
        assert_eq!(view.state.ids().len(), 10_000);

        // Measuring a long window fills the cache only up to its bound.
        for index in 0..1_000 {
            assert!(!view.row_lines(index, 80).is_empty());
        }
        assert!(view.layout_cache.map.len() <= super::cache::LAYOUT_CACHE_ROWS);
        assert!(!view.layout_cache.map.is_empty());
        let cached = view.layout_cache.map.len();
        for index in 0..1_000 {
            drop(view.row_lines(index, 80));
        }
        assert_eq!(
            view.layout_cache.map.len(),
            cached,
            "re-measuring the same rows cannot grow the cache"
        );

        // A reading position keeps its row identity and byte offset at a new
        // width; the layout is re-measured, the semantic row is not reselected.
        view.anchor = view.anchor_at(5_000);
        view.follow_tail = false;
        let before = view.anchor.clone().expect("anchor");
        for width in [40, 80, 120, 40] {
            let current = view
                .current_anchor(width, 24)
                .expect("anchor survives resize");
            assert_eq!(current.id, before.id, "width {width}");
            assert_eq!(current.byte_offset, before.byte_offset, "width {width}");
        }
    }

    #[test]
    fn detailed_view_filters_protocol_scaffolding_only() {
        assert!(is_noisy_detailed_row(ItemKind::System));
        assert!(is_noisy_detailed_row(ItemKind::Skill));
        assert!(!is_noisy_detailed_row(ItemKind::Marker));
        assert!(!is_noisy_detailed_row(ItemKind::AssistantText));
        assert!(!is_noisy_detailed_row(ItemKind::Tool));
        // The predicate is not the behavior: a Marker must actually
        // paint through row_lines in Detailed, and System must not.
        let key = session("ses_marker");
        let mut marker_item = item("m0", "");
        {
            let m = Arc::get_mut(&mut marker_item).expect("fresh item");
            m.kind = ItemKind::Marker;
            m.heading = "Interrupted".to_owned();
            m.status = ItemStatus::Marker;
            m.marker = Some(projection::MarkerKind::Interrupted);
        }
        let mut view = TranscriptView::new();
        let conv = conversation_items(key.clone(), vec![marker_item]);
        view.apply(Some(&conv), presentation::CallDetail::Itemized, &[]);
        let lines = view.row_lines(0, 80);
        let text = rendered(&lines);
        assert!(
            text.contains("⎿"),
            "marker gutter paints in Detailed: {text:?}"
        );
        assert!(
            text.contains("Interrupted"),
            "marker heading paints in Detailed: {text:?}"
        );
        let mut system_item = item("s0", "protocol scaffolding");
        {
            let m = Arc::get_mut(&mut system_item).expect("fresh item");
            m.kind = ItemKind::System;
        }
        let mut view = TranscriptView::new();
        let conv = conversation_items(key, vec![system_item]);
        view.apply(Some(&conv), presentation::CallDetail::Itemized, &[]);
        assert!(
            view.row_lines(0, 80).is_empty(),
            "system rows stay filtered in Detailed"
        );
    }

    #[test]
    fn stream_split_tail_starts_follow_rendered_prefix_offsets() {
        // The blockquote prefix renders wider than its source, so a
        // source-byte split would rebase the tail before the last
        // prefix lines and the anchor search would go non-monotonic.
        let mut body = "> quoted words here\n".repeat(140);
        body.push_str("\ntailmarker words follow here");
        let key = session("ses_stream");
        let conv = conversation_items(key, vec![item("a0", &body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
        for _ in 0..2 {
            // Twice: the second pass takes the cached-prefix path.
            let lines = view.row_lines(0, 80);
            let starts: Vec<usize> = lines.iter().map(|line| line.start).collect();
            assert!(
                starts.windows(2).all(|pair| pair[0] <= pair[1]),
                "monotonic starts: {starts:?}"
            );
            let tail_index = lines
                .iter()
                .position(|line| line_text(line).contains("tailmarker"))
                .expect("tail paints");
            assert!(
                lines[..tail_index]
                    .iter()
                    .all(|line| line.start <= lines[tail_index].start),
                "tail rebased after prefix"
            );
            let _ = super::layout::line_index_at(&lines, lines[tail_index].start);
        }
        // Equality with the whole-message render, styles and starts
        // included, on both the first and the cached-prefix pass.
        let lines = view.row_lines(0, 80);
        assert_eq!(
            line_facts(&lines),
            line_facts(&whole_message_lines(&body, 80)),
            "split render matches the whole-message render"
        );
    }

    #[test]
    fn stream_split_keeps_the_paragraph_break_at_the_seam() {
        // Long enough to take the cached-prefix split: the paragraph
        // after the split must still be preceded by a blank layout
        // line, exactly as the whole-message render separates them.
        let mut body = String::new();
        for index in 0..80 {
            body.push_str(&format!(
                "paragraph {index} has several ordinary words in it\n\n"
            ));
        }
        body.push_str("tailmarker paragraph follows here");
        assert!(
            TranscriptView::stream_split(&body, 2048).is_some(),
            "fixture exercises the stream split"
        );
        let key = session("ses_stream");
        let conv = conversation_items(key, vec![item("a0", &body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
        for _ in 0..2 {
            // Twice: the second pass takes the cached-prefix path.
            let lines = view.row_lines(0, 80);
            let tail_index = lines
                .iter()
                .position(|line| line_text(line).contains("tailmarker"))
                .expect("tail paints");
            let before = line_text(&lines[tail_index - 1]);
            assert!(
                before.trim().is_empty(),
                "blank separator before the tail paragraph: {before:?}"
            );
            let starts: Vec<usize> = lines.iter().map(|line| line.start).collect();
            assert!(
                starts.windows(2).all(|pair| pair[0] <= pair[1]),
                "monotonic starts across the seam: {starts:?}"
            );
        }
        let lines = view.row_lines(0, 80);
        assert_eq!(
            line_facts(&lines),
            line_facts(&whole_message_lines(&body, 80)),
            "split render matches the whole-message render"
        );
    }

    #[test]
    fn live_tail_bytes_never_starts_mid_escape_or_mid_grapheme() {
        let esc_text = format!("abcd\u{1b}[38;5;196m{}", "x".repeat(20));
        let tail = super::layout::live_tail_bytes(&esc_text, 24);
        assert_eq!(tail, "x".repeat(20), "partial CSI dropped whole: {tail:?}");
        let combining = format!("aaaae\u{301}{}", "b".repeat(10));
        assert_eq!(
            super::layout::live_tail_bytes(&combining, 12),
            "b".repeat(10)
        );
        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let zwj = format!("aa{family}{}", "b".repeat(4));
        assert_eq!(super::layout::live_tail_bytes(&zwj, zwj.len() - 9), "bbbb");
    }

    #[test]
    fn a_short_final_assistant_reply_is_painted_without_a_large_delta() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let empty = conversation(key.clone(), &[("q", ""), ("a", "")]);
        view.apply(Some(&empty), presentation::CallDetail::Grouped, &[]);
        let brief = conversation(key, &[("q", ""), ("a", "ok")]);
        view.apply(Some(&brief), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).expect("short final backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw short final reply");
        let buffer = terminal.backend().buffer();
        let painted: String = (0..8)
            .map(|row| {
                (0..40)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            painted.contains("ok"),
            "a short final assistant reply must be visible: {painted}"
        );
    }

    #[test]
    fn user_prompt_strip_uses_chevron_and_full_width_background() {
        let key = session("ses_user");
        let mut prompt = item("prompt", "a user prompt");
        Arc::get_mut(&mut prompt).expect("fresh item").kind = ItemKind::UserText;
        let full = conversation_items(key, vec![prompt]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let lines = view.row_lines(0, 80);
        // Line 0 is the blank separator; line 1 is the prompt itself.
        assert!(
            line_text(&lines[1]).starts_with("❯ a user prompt"),
            "{lines:?}"
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        // The prompt row (first painted row after the blank separator at the
        // tail starts with blank, so the prompt is row 1) carries USER_BG in
        // every cell; the blank row above carries none.
        for column in 0..80 {
            let prompt_cell = buffer.cell((column, 1)).expect("cell");
            assert_eq!(
                prompt_cell.bg,
                margarita_ui::theme::USER_BG,
                "prompt cell {column} keeps the strip background"
            );
            let blank_cell = buffer.cell((column, 0)).expect("cell");
            assert_ne!(
                blank_cell.bg,
                margarita_ui::theme::USER_BG,
                "blank separator cell {column} stays unstyled"
            );
        }
        // Same strip at the narrow size.
        let narrow = view.row_lines(0, 40);
        assert!(line_text(&narrow[1]).starts_with("❯ a user prompt"));
    }

    #[test]
    fn a_twenty_thousand_character_prompt_paints_the_cut_marker() {
        let key = session("ses_long_prompt");
        let body: String = (0..2_000)
            .map(|index| format!("line {index} of the prompt\n"))
            .collect();
        assert!(body.chars().count() > 10_000);
        let mut prompt = item("prompt", &body);
        Arc::get_mut(&mut prompt).expect("fresh item").kind = ItemKind::UserText;
        let full = conversation_items(key, vec![prompt]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("… +"), "cut marker painted: {text:.200}");
        assert!(text.contains("lines …"), "cut marker painted");
        assert!(text.contains("line 0 of the prompt"), "head is kept");
        assert!(
            text.contains("line 1999 of the prompt"),
            "tail is kept: {}",
            &text[text.len().saturating_sub(200)..]
        );
        assert!(
            !text.contains("line 1000 of the prompt"),
            "the middle is cut"
        );
    }

    /// TestBackend dump helper for the C2 capture files (owner sign-off).
    #[test]
    #[ignore = "capture generation"]
    fn dump_c2_captures() {
        let key = session("ses_a");
        let mut prompt = item("p0", "please summarise the attached report");
        Arc::get_mut(&mut prompt).expect("fresh item").kind = ItemKind::UserText;
        let mut second = item("p1", "and keep it under one page");
        Arc::get_mut(&mut second).expect("fresh item").kind = ItemKind::UserText;
        let full = conversation_items(
            key.clone(),
            vec![prompt, item("a0", "Here is the summary."), second],
        );
        for (width, height) in [(80u16, 24u16), (120, 35)] {
            let mut view = TranscriptView::new();
            view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            println!("{width}x{height}");
            for row in 0..height {
                let text: String = (0..width)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                let bg: String = (0..width)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| match cell.bg {
                        margarita_ui::theme::USER_BG => 'U',
                        _ => '.',
                    })
                    .collect();
                println!("{row:02}|{text}| bg:{bg}");
            }
        }
        // C2-11 session header at 40 and 120 columns (via welcome::lines).
        for w in [40usize, 120] {
            let header = margarita_ui::welcome::lines(
                &margarita_ui::welcome::Facts {
                    greeting: "hey!",
                    directory: "/work/margarita",
                },
                w,
            );
            println!("header-{w}");
            for line in &header {
                println!("{}|", line.to_string().trim_end());
            }
        }
        // C2-10 subagent groups: 3 agents with a failure, and expansion.
        {
            let d = |id: &str, who: &str, status: ItemStatus| {
                let mut c = child(id, &format!("Delegate {who}"), status);
                c.name = "delegate".to_owned();
                c
            };
            let conv = conversation_items(
                key.clone(),
                vec![group_item(
                    "ag",
                    vec![
                        d("a1", "reviewer", ItemStatus::Running),
                        d("a2", "tester", ItemStatus::Completed),
                        d("a3", "fixer", ItemStatus::Failed),
                    ],
                )],
            );
            for (w, h) in [(80u16, 24u16), (120, 35)] {
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
                let mut term = Terminal::new(TestBackend::new(w, h)).expect("agents terminal");
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("agents-{w}x{h}");
                for row in 0..h {
                    let text: String = (0..w)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    println!("{row:02}|{text}|");
                }
                // Expansion paints individual tool rows under the header.
                v.expanded_groups
                    .insert(TranscriptItemId::from_encoded("a1"));
                let text = rendered(&v.row_lines(0, w));
                println!("agents-expanded-{w}");
                for line in text.lines().take(8) {
                    println!("{line}|");
                }
            }
        }
        // C2-09 running shell tail (aged past 2 s) and a shell entry.
        {
            let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
            shell_child.name = "bash".to_owned();
            shell_child.body = (1..=12)
                .map(|i| format!("out {i}"))
                .collect::<Vec<_>>()
                .join("\n");
            let conv = conversation_items(
                key.clone(),
                vec![
                    group_item("g9", vec![shell_child]),
                    shell_item("se1", "cargo build", "build ok", ItemStatus::Completed),
                ],
            );
            for (w, h) in [(80u16, 24u16), (120, 35)] {
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
                v.running_seen.insert(
                    TranscriptItemId::from_encoded("sh1"),
                    Instant::now() - Duration::from_secs(3),
                );
                let mut term = Terminal::new(TestBackend::new(w, h)).expect("shell terminal");
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("shells-{w}x{h}");
                for row in 0..h {
                    let text: String = (0..w)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    println!("{row:02}|{text}|");
                }
            }
        }
        // C2-08 pill: scrolled up with nothing new, then with 2 new messages.
        {
            let key2 = session("ses_a");
            let mut items: Vec<_> = (0..12)
                .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
                .collect();
            let conv = conversation_items(key2.clone(), items.clone());
            let mut v = TranscriptView::new();
            v.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
            let mut term = Terminal::new(TestBackend::new(80, 24)).expect("pill terminal");
            let dump = |term: &mut Terminal<TestBackend>, v: &mut TranscriptView, tag: &str| {
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("pill-{tag}-80x24");
                for row in 0..24u16 {
                    let text: String = (0..80)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    println!("{row:02}|{text}|");
                }
            };
            v.scroll(5, 80, 24);
            dump(&mut term, &mut v, "jump");
            items.push(item("n1", "fresh answer one"));
            items.push(item("n2", "fresh answer two"));
            v.apply(
                Some(&conversation_items(key2, items)),
                presentation::CallDetail::Grouped,
                &[],
            );
            dump(&mut term, &mut v, "new2");
        }
        // C2-07 live-turn line: running with tokens/stall, and the done line.
        for (label, facts) in [
            (
                "live",
                margarita_ui::throbber::Facts {
                    phase: margarita_ui::throbber::Phase::Running,
                    started_at_ms: margarita_ui::throbber::now_ms().saturating_sub(42_000),
                    completed_label: None,
                    output_tokens: Some(63_600),
                    activity: Some(margarita_ui::throbber::Activity::Shell),
                    seed: 3,
                    reduced_motion: true,
                    ascii: false,
                    label_override: None,
                    tone: margarita_ui::throbber::Tone::Accent,
                    stall: 0,
                },
            ),
            (
                "stalled",
                margarita_ui::throbber::Facts {
                    phase: margarita_ui::throbber::Phase::Running,
                    started_at_ms: margarita_ui::throbber::now_ms().saturating_sub(42_000),
                    completed_label: None,
                    output_tokens: Some(63_600),
                    activity: Some(margarita_ui::throbber::Activity::Shell),
                    seed: 3,
                    reduced_motion: true,
                    ascii: false,
                    label_override: None,
                    tone: margarita_ui::throbber::Tone::Accent,
                    stall: 1000,
                },
            ),
            (
                "done",
                margarita_ui::throbber::Facts {
                    phase: margarita_ui::throbber::Phase::Completed,
                    started_at_ms: margarita_ui::throbber::now_ms().saturating_sub(42_000),
                    completed_label: Some("Done in 42s · 2:40 PM".to_owned()),
                    output_tokens: None,
                    activity: None,
                    seed: 3,
                    reduced_motion: true,
                    ascii: false,
                    label_override: None,
                    tone: margarita_ui::throbber::Tone::Accent,
                    stall: 0,
                },
            ),
        ] {
            for (w, h) in [(80u16, 24u16), (120, 35)] {
                let conv = conversation_items(key.clone(), vec![item("a0", "latest output")]);
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), presentation::CallDetail::Grouped, &[]);
                v.set_activity(Some(facts.clone()));
                let mut term = Terminal::new(TestBackend::new(w, h)).expect("live terminal");
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("live-{label}-{w}x{h}");
                for row in 0..h {
                    let text: String = (0..w)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    if text.contains('◜') || text.contains('◌') || text.contains("Done in") {
                        let glyph_fg = (0..w)
                            .filter_map(|col| buf.cell((col, row)))
                            .next()
                            .map(|cell| cell.fg);
                        println!("{row:02}|{text}| glyph_fg={glyph_fg:?}");
                    }
                }
            }
        }
        // C2-06 two-hunk diff, numbered and wrapped, at 40/80/120.
        let make_diff = |numbered: bool| {
            let patch = [
                "@@ -10,3 +20,3 @@",
                "-the quick brown fox jumps",
                "+the quick red fox jumps over the lazy dog repeatedly and onwards",
                " unchanged line here",
                "@@ -30,2 +40,2 @@",
                "-second hunk old",
                "+second hunk new",
            ];
            let mut additions = 0usize;
            let mut deletions = 0usize;
            let mut lines = Vec::new();
            let (mut old_no, mut new_no) = (10u32, 20u32);
            for raw in patch {
                let kind = match raw.chars().next() {
                    Some('+') if !raw.starts_with("+++") => DiffLineKind::Add,
                    Some('-') if !raw.starts_with("---") => DiffLineKind::Remove,
                    Some('@') => DiffLineKind::Header,
                    _ => DiffLineKind::Context,
                };
                let (old_line, new_line) = if numbered {
                    match kind {
                        DiffLineKind::Add => {
                            let n = new_no;
                            new_no += 1;
                            (None, Some(n))
                        }
                        DiffLineKind::Remove => {
                            let n = old_no;
                            old_no += 1;
                            (Some(n), None)
                        }
                        DiffLineKind::Context => {
                            let n = new_no;
                            old_no += 1;
                            new_no += 1;
                            (Some(n), Some(n))
                        }
                        DiffLineKind::Header => (None, None),
                    }
                } else {
                    (None, None)
                };
                match kind {
                    DiffLineKind::Add => additions += 1,
                    DiffLineKind::Remove => deletions += 1,
                    _ => {}
                }
                lines.push(DiffLine {
                    kind,
                    text: raw.to_owned(),
                    old_line,
                    new_line,
                });
            }
            DiffPreview {
                path: Some("src/a.rs".to_owned()),
                lines,
                additions,
                deletions,
                hidden: 0,
                numbered,
            }
        };
        for numbered in [true, false] {
            for w in [40u16, 80, 120] {
                let mut e = child("e0", "Edit src/a.rs", ItemStatus::Completed);
                e.name = "edit".to_owned();
                e.diffs = vec![make_diff(numbered)];
                let conv = conversation_items(key.clone(), vec![group_item("g6", vec![e])]);
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), presentation::CallDetail::Itemized, &[]);
                let term_lines = v.row_lines(0, w);
                println!("diff-{w} numbered={numbered}");
                for line in term_lines.iter() {
                    let text = line_text(line);
                    if !text.trim().is_empty() {
                        println!("{text}|");
                    }
                }
            }
        }
        // C2-05 summaries: running group in present tense, done group past.
        for (w, h) in [(80u16, 24u16), (120, 35)] {
            let mut v = TranscriptView::new();
            let live = conversation_items(
                key.clone(),
                vec![group_item(
                    "sum",
                    vec![
                        child("s1", "Shell make", ItemStatus::Running),
                        child("s2", "Shell test", ItemStatus::Running),
                        child("s3", "Read a.rs", ItemStatus::Completed),
                    ],
                )],
            );
            v.apply(Some(&live), presentation::CallDetail::Grouped, &[]);
            let mut term = Terminal::new(TestBackend::new(w, h)).expect("summary terminal");
            term.draw(|f| v.render(f, f.area())).expect("draw");
            let buf = term.backend().buffer();
            println!("summary-{w}x{h}");
            for row in 0..h {
                let text: String = (0..w)
                    .filter_map(|col| buf.cell((col, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                println!("{row:02}|{text}|");
            }
        }
        // C2-04 result previews: 3-line compact budget, gutter and marker.
        let mk = |id: &str, label: &str, status: ItemStatus, n: usize| {
            let mut c = child(id, label, status);
            c.body = (1..=n)
                .map(|i| format!("out {i}"))
                .collect::<Vec<_>>()
                .join("\n");
            c
        };
        let mut marker_item = item("m0", "");
        {
            let m = Arc::get_mut(&mut marker_item).expect("fresh item");
            m.kind = ItemKind::Marker;
            m.heading = "Interrupted".to_owned();
            m.status = ItemStatus::Marker;
            m.marker = Some(projection::MarkerKind::Interrupted);
        }
        let results = conversation_items(
            key.clone(),
            vec![
                group_item("r1", vec![mk("x1", "Read a.rs", ItemStatus::Completed, 8)]),
                marker_item,
            ],
        );
        for (w, h) in [(80u16, 24u16), (120, 35)] {
            let mut v = TranscriptView::new();
            v.apply(Some(&results), presentation::CallDetail::Itemized, &[]);
            let mut term = Terminal::new(TestBackend::new(w, h)).expect("results terminal");
            term.draw(|f| v.render(f, f.area())).expect("draw");
            let buf = term.backend().buffer();
            println!("results-{w}x{h}");
            for row in 0..h {
                let text: String = (0..w)
                    .filter_map(|col| buf.cell((col, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                println!("{row:02}|{text}|");
            }
        }
        // C2-03 tool rows at 80x24 and 120x35, completed/failed/running.
        let show = |id: &str, label: &str, status: ItemStatus, body: &str| {
            let mut c = child(id, label, status);
            c.body = body.to_owned();
            c
        };
        let tools = conversation_items(
            key.clone(),
            vec![group_item(
                "tools",
                vec![
                    show("t1", "Read src/a.rs", ItemStatus::Completed, "fn main() {}"),
                    show(
                        "t2",
                        "Shell cargo test",
                        ItemStatus::Failed,
                        "error: 3 tests failed",
                    ),
                    show("t3", "Shell cargo build", ItemStatus::Running, ""),
                ],
            )],
        );
        for (w, h) in [(80u16, 24u16), (120, 35)] {
            let mut v = TranscriptView::new();
            v.apply(Some(&tools), presentation::CallDetail::Itemized, &[]);
            let mut term = Terminal::new(TestBackend::new(w, h)).expect("tools terminal");
            term.draw(|f| v.render(f, f.area())).expect("draw");
            let buf = term.backend().buffer();
            println!("tools-{w}x{h}");
            for row in 0..h {
                let text: String = (0..w)
                    .filter_map(|col| buf.cell((col, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                println!("{row:02}|{text}|");
            }
        }
        // C2-02 markdown details through the real prose path.
        let md = item(
            "a1",
            "# Top heading\n\nWait ~5 minutes, see [docs](https://example.invalid) and run `make it`.\n\n> quoted line\n\n---\n\n```\nfenced block\n```",
        );
        let mut md_view = TranscriptView::new();
        md_view.apply(
            Some(&conversation_items(key.clone(), vec![md])),
            presentation::CallDetail::Grouped,
            &[],
        );
        let mut md_terminal = Terminal::new(TestBackend::new(80, 24)).expect("md terminal");
        md_terminal
            .draw(|frame| md_view.render(frame, frame.area()))
            .expect("md draw");
        let md_buffer = md_terminal.backend().buffer();
        println!("markdown-80x24");
        for row in 0..24u16 {
            let text: String = (0..80)
                .filter_map(|column| md_buffer.cell((column, row)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned();
            println!("{row:02}|{text}|");
        }
        // The long-prompt cut line, from the laid-out row at 80 columns.
        let body: String = (0..2_000)
            .map(|i| format!("line {i} of the prompt\n"))
            .collect();
        let mut long = item("p2", &body);
        Arc::get_mut(&mut long).expect("fresh item").kind = ItemKind::UserText;
        let mut long_view = {
            let mut v = TranscriptView::new();
            v.apply(
                Some(&conversation_items(key, vec![long])),
                presentation::CallDetail::Grouped,
                &[],
            );
            v
        };
        for line in long_view.row_lines(0, 80).iter() {
            let text = line_text(line);
            if text.contains("lines …") {
                println!("cut|{text}|");
            }
        }
    }

    #[test]
    fn running_shell_child_shows_tail_status_and_hint_after_two_seconds() {
        let key = session("ses_a");
        let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
        shell_child.name = "bash".to_owned();
        shell_child.kind = harness_api::ToolKind::Shell;
        shell_child.body = (1..=12)
            .map(|i| format!("out {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let full = conversation_items(key.clone(), vec![group_item("g", vec![shell_child])]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        // Freshly seen: only the command line.
        let fresh = rendered(&view.row_lines(0, 80));
        assert!(fresh.contains("⎿  $ cargo test"), "{fresh}");
        assert!(!fresh.contains("out 12"), "before 2 s no tail: {fresh}");
        // Backdate the observed start past the threshold.
        let started = Instant::now() - Duration::from_secs(3);
        view.running_seen
            .insert(TranscriptItemId::from_encoded("sh1"), started);
        let aged = rendered(&view.row_lines(0, 80));
        assert!(aged.contains("      out 8"), "{aged}");
        assert!(aged.contains("      out 12"), "{aged}");
        assert!(!aged.contains("      out 7"), "only the last five: {aged}");
        assert!(aged.contains("+12 lines ·"), "{aged}");
        assert!(aged.contains("(ctrl+b to run in background)"), "{aged}");
    }

    #[test]
    fn running_shell_child_with_empty_body_shows_running_elapsed() {
        let key = session("ses_a");
        let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
        shell_child.name = "bash".to_owned();
        shell_child.kind = harness_api::ToolKind::Shell;
        let full = conversation_items(key, vec![group_item("g", vec![shell_child])]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.running_seen.insert(
            TranscriptItemId::from_encoded("sh1"),
            Instant::now() - Duration::from_secs(3),
        );
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("Running…"), "{text}");
        assert!(text.contains("(ctrl+b to run in background)"), "{text}");
    }

    #[test]
    fn shell_entry_title_carries_shell_colours_and_size_formats() {
        assert_eq!(super::blocks::format_size(512), "512 B");
        assert_eq!(super::blocks::format_size(2048), "2.0 KB");
        assert_eq!(super::blocks::format_size(2 * 1024 * 1024), "2.0 MB");
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let shell = shell_item("shell", "cargo test", "done output", ItemStatus::Completed);
        let full = conversation_items(key, vec![shell]);
        view.shell_sizes.insert("sh-x".to_owned(), 2048);
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let lines = view.row_lines(0, 80);
        let title = &lines[1];
        assert_eq!(title.spans[0].content, "!");
        assert_eq!(title.spans[0].style.fg, Some(margarita_ui::theme::SHELL));
        assert_eq!(title.spans[2].style.fg, Some(margarita_ui::theme::TEXT));
        assert_eq!(title.spans[2].style.bg, Some(margarita_ui::theme::SHELL_BG));
    }

    fn delegate(id: &str, label: &str, status: ItemStatus) -> ToolChild {
        let mut c = child(id, label, status);
        c.name = "delegate".to_owned();
        c
    }

    #[test]
    fn three_agents_render_header_tree_and_failure_count() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Running),
                    delegate("a2", "Delegate tester", ItemStatus::Completed),
                    delegate("a3", "Delegate fixer", ItemStatus::Failed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("● 3 background agents launched…"), "{text}");
        assert!(text.contains("├─ Agent reviewer · running"), "{text}");
        assert!(text.contains("├─ Agent tester · finished"), "{text}");
        assert!(text.contains("└─ Agent fixer · failed"), "{text}");
        assert!(text.contains("· 1 failed"), "{text}");
    }

    #[test]
    fn finished_agents_header_counts_failures() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Completed),
                    delegate("a2", "Delegate tester", ItemStatus::Failed),
                    delegate("a3", "Delegate fixer", ItemStatus::Completed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("3 agents finished · 1 failed"), "{text}");
    }

    fn system_item(id: &str, body: &str) -> std::sync::Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(item(id, body)).expect("single owner");
        value.kind = ItemKind::System;
        value.marker = Some(projection::MarkerKind::BackgroundResult);
        Arc::new(value)
    }

    #[test]
    fn five_agents_mixed_paint_one_row_each_and_no_bodies() {
        let key = session("ses_a");
        let mut tester = delegate("a2", "Delegate tester", ItemStatus::Completed);
        tester.body = "agent body text".to_owned();
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Running),
                    tester,
                    delegate("a3", "Delegate fixer", ItemStatus::Failed),
                    delegate("a4", "Delegate scout", ItemStatus::Completed),
                    delegate("a5", "Delegate writer", ItemStatus::Running),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let lines = view.row_lines(0, 80);
        let text = rendered(&lines);
        assert!(text.contains("5 background agents launched"), "{text}");
        assert!(text.contains("· 1 failed"), "{text}");
        assert!(text.contains("├─ Agent reviewer · running"), "{text}");
        assert!(text.contains("├─ Agent tester · finished"), "{text}");
        assert!(text.contains("├─ Agent fixer · failed"), "{text}");
        assert!(text.contains("├─ Agent scout · finished"), "{text}");
        assert!(text.contains("└─ Agent writer · running"), "{text}");
        assert!(!text.contains("agent body text"), "no bodies: {text}");
        // The failed agent's marker is red; its text stays normal color.
        let failed = lines
            .iter()
            .find(|line| line_text(line).contains("Agent fixer"))
            .expect("failed agent row");
        assert_eq!(
            failed.spans[0].style.fg,
            Some(margarita_ui::theme::ERROR),
            "{text}"
        );
        assert_eq!(
            failed.spans[1].style.fg,
            Some(margarita_ui::theme::TEXT),
            "{text}"
        );
    }

    #[test]
    fn five_agents_all_finished_say_finished_on_every_row() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Completed),
                    delegate("a2", "Delegate tester", ItemStatus::Completed),
                    delegate("a3", "Delegate fixer", ItemStatus::Completed),
                    delegate("a4", "Delegate scout", ItemStatus::Completed),
                    delegate("a5", "Delegate writer", ItemStatus::Completed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("5 agents finished"), "{text}");
        assert!(!text.contains("launched"), "{text}");
        let finished_rows = text
            .lines()
            .filter(|line| line.contains("· finished"))
            .count();
        assert_eq!(finished_rows, 5, "{text}");
    }

    fn rendered_system(body: &str, width: u16, detailed: bool) -> (Vec<LayoutLine>, String) {
        let key = session("ses_a");
        let full = conversation_items(key, vec![system_item("s1", body)]);
        let mut view = TranscriptView::new();
        view.apply(
            Some(&full),
            if detailed {
                presentation::CallDetail::Itemized
            } else {
                presentation::CallDetail::Grouped
            },
            &[],
        );
        let lines: Vec<LayoutLine> = view.row_lines(0, width).iter().cloned().collect();
        let text = rendered(&lines);
        (lines, text)
    }

    /// A marked background-notice row that carries a typed payload.
    fn background_system(
        body: &str,
        outcome: harness_api::BackgroundOutcome,
    ) -> Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(system_item("s1", body)).expect("single owner");
        value.background = Some(harness_api::BackgroundResult {
            agent: "error-handler".to_owned(),
            session: Some("ses_child".to_owned()),
            outcome,
            summary: Some(body.to_owned()),
        });
        Arc::new(value)
    }

    fn rendered_background(
        body: &str,
        outcome: harness_api::BackgroundOutcome,
        width: u16,
        detailed: bool,
    ) -> (Vec<LayoutLine>, String) {
        let key = session("ses_a");
        let full = conversation_items(key, vec![background_system(body, outcome)]);
        let mut view = TranscriptView::new();
        view.apply(
            Some(&full),
            if detailed {
                presentation::CallDetail::Itemized
            } else {
                presentation::CallDetail::Grouped
            },
            &[],
        );
        let lines: Vec<LayoutLine> = view.row_lines(0, width).iter().cloned().collect();
        let text = rendered(&lines);
        (lines, text)
    }

    #[test]
    fn error_handler_succeeded_renders_as_success() {
        let body = "Background agent error-handler (ses_child) finished (end_turn). Patched it.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Succeeded, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::SUCCESS));
        assert_eq!(bullet.spans[1].style.fg, Some(margarita_ui::theme::TEXT));
    }

    #[test]
    fn failure_notice_paints_a_red_bullet_with_white_text() {
        let body = "Background agent error-handler (ses_child) failed. error: boom";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Failed, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::ERROR));
        assert_eq!(
            bullet.spans[1].style.fg,
            Some(margarita_ui::theme::TEXT),
            "title text never takes the error color: {text}"
        );
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("error: boom"))
            .expect("prose line");
        assert_eq!(
            prose.spans[0].style.fg,
            Some(margarita_ui::theme::TEXT),
            "failed prose stays white, never DIM: {text}"
        );
    }

    #[test]
    fn unknown_outcome_renders_a_dim_finished_bullet() {
        let body = "Background agent error-handler (ses_child) finished (forked).";
        let outcome = harness_api::BackgroundOutcome::unknown("outcome", "forked");
        let (lines, text) = rendered_background(body, outcome, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::DIM));
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("(forked)"))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));

        // A marked row without a typed payload paints the same dim bullet.
        let (lines, text) = rendered_system(body, 120, true);
        assert!(text.contains("● Agent finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::DIM));
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("(forked)"))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn running_notice_is_dim_and_not_finished() {
        let body = "Background agent error-handler (ses_child) running. partial answer";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Running, 120, true);
        assert!(text.contains("● Agent error-handler running"), "{text}");
        assert!(!text.contains("error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler running"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn cancelled_notice_paints_a_red_bullet() {
        let body = "Background agent error-handler (ses_child) cancelled.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Cancelled, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::ERROR));
    }

    #[test]
    fn background_notice_paints_in_compact_mode() {
        let body =
            "Background agent error-handler (ses_child) finished (end_turn). Read its answer.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Succeeded, 160, false);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::SUCCESS));
        assert_eq!(bullet.spans[1].style.fg, Some(margarita_ui::theme::TEXT));
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("Read its answer."))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn success_notice_stays_green_when_the_answer_mentions_an_error() {
        let body = "Background agent error-handler (ses_child) finished (end_turn). Fixed the parser error and shipped it.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Succeeded, 160, true);
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(
            bullet.spans[0].style.fg,
            Some(margarita_ui::theme::SUCCESS),
            "prose keywords never redden a successful notice: {text}"
        );
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("parser error"))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn ordinary_user_prose_is_unchanged() {
        let key = session("ses_a");
        let mut value = Arc::try_unwrap(item("u1", "hello there")).expect("single owner");
        value.kind = ItemKind::UserText;
        let full = conversation_items(key, vec![Arc::new(value)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("❯ hello there"), "{text}");
        assert!(!text.contains("Agent finished"), "{text}");
    }

    #[test]
    fn single_delegate_stays_a_tool_row_with_done_line() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![delegate("a1", "Delegate reviewer", ItemStatus::Completed)],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("● Delegate(reviewer)"), "{text}");
        assert!(text.contains("  ⎿  Done"), "{text}");
    }

    #[test]
    fn agents_expand_on_toggle_into_tool_rows() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Completed),
                    delegate("a2", "Delegate tester", ItemStatus::Completed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("a1"));
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("● Delegate(reviewer)"), "{text}");
        assert!(text.contains("● Delegate(tester)"), "{text}");
    }

    fn expanded_reads_view(count: usize, running: Option<usize>) -> TranscriptView {
        let key = session("ses_a");
        let children: Vec<ToolChild> = (0..count)
            .map(|index| {
                let status = if Some(index) == running {
                    ItemStatus::Running
                } else {
                    ItemStatus::Completed
                };
                let mut entry = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    status,
                );
                entry.name = "read".to_owned();
                entry
            })
            .collect();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        view
    }

    #[test]
    fn page_children_wraps_and_repaints_the_selected_page() {
        let key = session("ses_a");
        let children: Vec<ToolChild> = (0..27)
            .map(|index| {
                let mut child = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    ItemStatus::Completed,
                );
                child.name = "read".to_owned();
                child
            })
            .collect();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));

        let first = rendered(&view.row_lines(0, 80));
        assert!(
            first.contains("showing 10 of 27 nested calls · page 1/3 · [/] page"),
            "{first}"
        );
        assert!(first.contains("file-00"), "{first}");
        assert!(!first.contains("file-10"), "{first}");

        assert!(view.page_children(1));
        let second = rendered(&view.row_lines(0, 80));
        assert!(second.contains("page 2/3"), "{second}");
        assert!(second.contains("file-10"), "{second}");
        assert!(!second.contains("file-00"), "{second}");

        assert!(view.page_children(1));
        let third = rendered(&view.row_lines(0, 80));
        assert!(
            third.contains("showing 7 of 27 nested calls · page 3/3"),
            "{third}"
        );

        // Paging wraps in both directions and repaints the new page.
        assert!(view.page_children(1));
        let wrapped = rendered(&view.row_lines(0, 80));
        assert!(wrapped.contains("page 1/3"), "{wrapped}");
        assert!(view.page_children(-1));
        let back = rendered(&view.row_lines(0, 80));
        assert!(back.contains("page 3/3"), "{back}");
    }

    #[test]
    fn page_children_is_a_noop_on_a_single_page() {
        let key = session("ses_a");
        let children: Vec<ToolChild> = (0..3)
            .map(|index| {
                let mut child = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    ItemStatus::Completed,
                );
                child.name = "read".to_owned();
                child
            })
            .collect();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        assert!(!view.page_children(1));
        let text = rendered(&view.row_lines(0, 80));
        // Nothing omitted on a single page: no footer at all.
        assert!(!text.contains("showing"), "{text}");
        assert!(!text.contains("[/]"), "{text}");
    }

    #[test]
    fn page_children_moves_from_the_displayed_running_page() {
        // Regression: the painter defaulted to the running page (2) while
        // the pager assumed page 0, so `]` stored 1 (no move) and `[`
        // stored 2 (moved forward). Keys must move from what is shown.
        let mut view = expanded_reads_view(27, Some(12));
        let default = rendered(&view.row_lines(0, 80));
        assert!(default.contains("page 2/3"), "{default}");
        assert!(default.contains("file-12"), "{default}");
        assert!(!default.contains("file-00"), "{default}");

        assert!(view.page_children(1));
        let third = rendered(&view.row_lines(0, 80));
        assert!(third.contains("page 3/3"), "{third}");
        assert!(third.contains("file-20"), "{third}");
        assert!(!third.contains("file-12"), "{third}");

        assert!(view.page_children(-1));
        let back = rendered(&view.row_lines(0, 80));
        assert!(back.contains("page 2/3"), "{back}");
        assert!(back.contains("file-12"), "{back}");
    }

    #[test]
    fn explicit_page_zero_is_distinct_from_the_running_default() {
        let mut view = expanded_reads_view(27, Some(12));
        let row_id = view.state.row(0).expect("row").id.clone();
        let group_id = TranscriptItemId::from_encoded("c00");

        // The layout cache key must not conflate the implicit default
        // with an explicit page 0.
        let default_key = super::LayoutCacheKey {
            working: false,
            id: row_id.clone(),
            revision: 1,
            width: 80,
            detailed: false,
            child_pages: vec![(group_id.clone(), None)],
            shell_size: None,
            background_hint: false,
            reduced_motion: false,
            tails_due: Vec::new(),
        };
        let explicit_zero_key = super::LayoutCacheKey {
            working: false,
            child_pages: vec![(group_id.clone(), Some(0))],
            ..default_key.clone()
        };
        assert_ne!(default_key, explicit_zero_key);

        let default = rendered(&view.row_lines(0, 80));
        assert!(default.contains("page 2/3"), "{default}");

        view.child_pages.insert(group_id.clone(), 0);
        let first = rendered(&view.row_lines(0, 80));
        assert!(first.contains("page 1/3"), "{first}");
        assert!(first.contains("file-00"), "{first}");
        assert!(!first.contains("file-12"), "{first}");

        view.child_pages.remove(&group_id);
        let again = rendered(&view.row_lines(0, 80));
        assert!(again.contains("page 2/3"), "{again}");
    }

    #[test]
    fn failed_child_paints_standalone_on_every_group_page() {
        // the row builder keeps Failed children out of the folded group and
        // the fold splits the read run around it (21 reads before, 5
        // after), so the failure paints as its own row between the two
        // segments no matter which page of the first segment is shown.
        let key = session("ses_a");
        let mut children: Vec<ToolChild> = (0..27)
            .map(|index| {
                let mut entry = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    ItemStatus::Completed,
                );
                entry.name = "read".to_owned();
                entry
            })
            .collect();
        children[21].status = ItemStatus::Failed;
        children[21].body = "boom at 21".to_owned();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));

        let first = rendered(&view.row_lines(0, 80));
        assert!(first.contains("Read 21 files"), "{first}");
        assert!(first.contains("Read 5 files"), "{first}");
        assert!(first.contains("boom at 21"), "{first}");

        assert!(view.page_children(1));
        assert!(view.page_children(1));
        let last = rendered(&view.row_lines(0, 80));
        assert!(
            last.contains("showing 1 of 21 nested calls · page 3/3"),
            "{last}"
        );
        // The trailing 5-read segment stays collapsed (its first call was
        // never expanded), but the standalone failure still shows.
        assert!(last.contains("Read 5 files"), "{last}");
        assert!(last.contains("boom at 21"), "{last}");
    }

    fn read_range(prefix: &str, start: usize, count: usize) -> Vec<ToolChild> {
        (start..start + count)
            .map(|index| {
                let mut entry = child(
                    &format!("{prefix}{index:02}"),
                    &format!("Read file-{prefix}{index:02}.rs"),
                    ItemStatus::Completed,
                );
                entry.name = "read".to_owned();
                entry
            })
            .collect()
    }

    fn failed_bash(id: &str) -> ToolChild {
        let mut entry = child(id, "Shell boom", ItemStatus::Failed);
        entry.name = "bash".to_owned();
        entry.body = "boom".to_owned();
        entry
    }

    #[test]
    fn two_segments_on_one_row_page_independently() {
        let key = session("ses_a");
        let mut children = read_range("c", 0, 25);
        children.push(failed_bash("c25"));
        children.extend(read_range("c", 26, 15));
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c26"));

        // The anchor row's first expanded group is segment 1 (25 calls).
        assert!(view.page_children(1));
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("showing 10 of 25 nested calls · page 2/3"),
            "{text}"
        );
        assert!(text.contains("file-c10.rs"), "{text}");
        assert!(!text.contains("file-c00.rs"), "{text}");
        // Segment 2 (15 calls) keeps its own page and footer.
        assert!(
            text.contains("showing 10 of 15 nested calls · page 1/2"),
            "{text}"
        );
        assert!(text.contains("file-c26.rs"), "{text}");
        assert!(!text.contains("file-c36.rs"), "{text}");
    }

    #[test]
    fn page_children_noops_without_an_expanded_group_or_in_detailed() {
        let mut view = expanded_reads_view(27, None);
        view.expanded_groups.clear();
        assert!(!view.page_children(1));
        assert!(!view.page_children(-1));

        let mut detailed = expanded_reads_view(27, None);
        detailed.detailed = true;
        assert!(!detailed.page_children(1));
    }

    #[test]
    fn paging_targets_first_expanded_after_the_anchor() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![
                group_item("ga", read_range("a", 0, 27)),
                item("sep1", "break"),
                group_item("gb", read_range("b", 0, 27)),
                item("sep2", "break"),
                group_item("gc", read_range("c", 0, 27)),
            ],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("b00"));
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        view.anchor = view.anchor_at(0);

        assert!(view.page_children(1));
        let middle = rendered(&view.row_lines(2, 80));
        assert!(middle.contains("page 2/3"), "{middle}");
        assert!(middle.contains("file-b10.rs"), "{middle}");
        let last = rendered(&view.row_lines(4, 80));
        assert!(last.contains("page 1/3"), "{last}");
        assert!(last.contains("file-c00.rs"), "{last}");

        // With the anchor on the last row, paging falls back to the last
        // expanded group overall (here still the middle row's group is
        // the only other candidate after row 2 is collapsed).
        view.expanded_groups
            .remove(&TranscriptItemId::from_encoded("c00"));
        view.anchor = view.anchor_at(4);
        assert!(view.page_children(1));
        let middle = rendered(&view.row_lines(2, 80));
        assert!(middle.contains("page 3/3"), "{middle}");
    }

    #[test]
    fn opening_a_second_group_closes_the_first() {
        let key = session("ses_a");
        let mut children = read_range("a", 0, 3);
        children.push(failed_bash("f1"));
        children.extend(read_range("b", 0, 3));
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        // An id that no longer names a group must not linger either.
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("ghost"));
        for id in ["a00", "b00"] {
            let id = TranscriptItemId::from_encoded(id);
            assert!(view.toggle_hit(super::Hit::Group(id.clone())));
            assert_eq!(view.expanded_groups.iter().collect::<Vec<_>>(), [&id]);
        }
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("file-b00.rs"), "{text}");
        assert!(!text.contains("file-a00.rs"), "{text}");
    }

    #[test]
    fn keys_move_from_the_expanded_segments_displayed_page() {
        // 25 reads, a failure, then 25 reads with the Running call last:
        // the row-level default would be the final page, but the expanded
        // first segment displays page 1 and keys move from there.
        let build = || {
            let key = session("ses_a");
            let mut children = read_range("c", 0, 25);
            children.push(failed_bash("c25"));
            let mut second = read_range("c", 26, 25);
            second[24].status = ItemStatus::Running;
            children.extend(second);
            let full = conversation_items(key, vec![group_item("g", children)]);
            let mut view = TranscriptView::new();
            view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
            view.expanded_groups
                .insert(TranscriptItemId::from_encoded("c00"));
            view
        };

        let mut view = build();
        let first = rendered(&view.row_lines(0, 80));
        assert!(
            first.contains("showing 10 of 25 nested calls · page 1/3"),
            "{first}"
        );
        assert!(view.page_children(1));
        let second = rendered(&view.row_lines(0, 80));
        assert!(second.contains("page 2/3"), "{second}");
        assert!(second.contains("file-c10.rs"), "{second}");

        let mut backwards = build();
        assert!(backwards.page_children(-1));
        let wrapped = rendered(&backwards.row_lines(0, 80));
        assert!(wrapped.contains("page 3/3"), "{wrapped}");
        assert!(wrapped.contains("file-c20.rs"), "{wrapped}");
    }

    #[test]
    fn stale_page_for_a_shrunk_group_is_clamped() {
        let mut view = expanded_reads_view(27, None);
        let group_id = TranscriptItemId::from_encoded("c00");
        view.child_pages.insert(group_id.clone(), 99);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("showing 7 of 27 nested calls · page 3/3"),
            "{text}"
        );
        assert!(text.contains("file-20"), "{text}");
        assert!(!text.contains("file-00"), "{text}");

        // Paging also starts from the clamped displayed page.
        assert!(view.page_children(1));
        assert_eq!(view.child_pages.get(&group_id), Some(&0));
        let first = rendered(&view.row_lines(0, 80));
        assert!(first.contains("page 1/3"), "{first}");
    }

    #[test]
    fn paging_skips_single_page_groups_to_reach_a_multipage_group() {
        let key = session("ses_a");
        let mut children = read_range("a", 0, 3);
        children.push(failed_bash("f1"));
        children.extend(read_range("e", 0, 15));
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("a00"));
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("e00"));

        assert!(view.page_children(1));
        assert_eq!(
            view.child_pages.get(&TranscriptItemId::from_encoded("e00")),
            Some(&1)
        );
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("showing 5 of 15 nested calls · page 2/2"),
            "{text}"
        );
        assert!(text.contains("file-e10.rs"), "{text}");
        assert!(text.contains("file-a00.rs"), "{text}");
    }

    #[test]
    fn nested_execute_fixture_pages_its_hundred_reads() {
        let fixture = crate::test_support::Fixture::all()
            .into_iter()
            .find(|fixture| fixture.id() == "nested-execute-late-failure")
            .expect("fixture");
        let conversation = fixture.conversation();
        let mut view = TranscriptView::new();
        view.apply(Some(&conversation), presentation::CallDetail::Grouped, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("fixture-00000-c000"));
        let text = rendered(&view.row_lines(0, 120));
        assert!(
            text.contains("showing 10 of 100 nested calls · page 1/10 · [/] page"),
            "{text}"
        );
        // The failed call is not part of the folded read group; it paints
        // as a standalone row after the group on every page.
        assert!(text.contains("late failure"), "{text}");
    }

    #[test]
    fn inline_diff_uses_full_width_add_remove_backgrounds() {
        let add = margarita_ui::diff_view::DiffRow {
            kind: DiffLineKind::Add,
            text: "added",
            old_line: None,
            new_line: Some(1),
            word_ranges: &[],
        };
        let lines = margarita_ui::diff_view::paint(&add, 1, 20);
        assert!(lines[0].spans.iter().all(|span| span.style.bg
            == Some(margarita_ui::theme::DIFF_ADDED_BG)
            || span
                .content
                .chars()
                .all(|c| c == ' ' && span.style.bg == Some(margarita_ui::theme::DIFF_ADDED_BG))));
        let remove = margarita_ui::diff_view::DiffRow {
            kind: DiffLineKind::Remove,
            text: "gone",
            old_line: Some(1),
            new_line: None,
            word_ranges: &[],
        };
        let lines = margarita_ui::diff_view::paint(&remove, 1, 20);
        assert_eq!(
            lines[0].spans.first().expect("mark span").style.bg,
            Some(margarita_ui::theme::DIFF_REMOVED_BG)
        );
        let context = margarita_ui::diff_view::DiffRow {
            kind: DiffLineKind::Context,
            text: "same",
            old_line: Some(1),
            new_line: Some(1),
            word_ranges: &[],
        };
        let lines = margarita_ui::diff_view::paint(&context, 1, 20);
        assert!(lines[0]
            .spans
            .iter()
            .all(|span| span.style.bg.is_none()
                || span.style.bg == Some(ratatui::style::Color::Reset)));
    }

    #[test]
    fn interrupted_marker_paints_with_result_gutter_in_compact() {
        let key = session("ses_a");
        let mut marker = item("m0", "");
        {
            let m = Arc::get_mut(&mut marker).expect("fresh item");
            m.kind = ItemKind::Marker;
            m.heading = "Interrupted".to_owned();
            m.status = ItemStatus::Marker;
            m.marker = Some(projection::MarkerKind::Interrupted);
        }
        let full = conversation_items(key, vec![item("a0", "working"), marker]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let mut found = false;
        for row in 0..view.state.ids().len() {
            let text = rendered(&view.row_lines(row, 80));
            if text.contains("Interrupted") {
                assert!(text.contains("  ⎿  Interrupted"), "{text}");
                found = true;
            }
        }
        assert!(found, "the marker row reaches Compact");
    }
    #[test]
    fn clip_never_splits_grapheme_clusters() {
        let family = "👨‍👩‍👧‍👦";
        let clipped = super::clip(&format!("ab{family}cd"), 4);
        assert!(super::display_width(&clipped) <= 4, "{clipped:?}");
        // The 2-cell cluster cannot fit after "ab" in a 4-cell budget
        // that reserves one cell for the ellipsis, so it drops whole
        // and the ellipsis survives: never a split cluster, never a
        // vacuous pass from clipping everything away.
        assert_eq!(clipped, "ab\u{2026}", "whole cluster dropped: {clipped:?}");
        let combined = "e\u{301}clair";
        let clipped = super::clip(combined, 3);
        assert_eq!(clipped, "e\u{301}c…", "{clipped:?}");
        assert_eq!(super::display_width(&clipped), 3);
    }

    #[test]
    fn clip_expands_tabs_to_next_multiple_of_four() {
        assert_eq!(super::clip("a\tb", 12), "a   b");
        assert_eq!(super::clip("abcd\tb", 12), "abcd    b");
        assert_eq!(super::clip("\tb", 12), "    b");
    }

    #[test]
    fn sanitize_normalizes_crlf_and_lone_cr() {
        assert_eq!(super::sanitize("one\r\ntwo\r\nthree"), "one\ntwo\nthree");
        assert_eq!(super::sanitize("one\rtwo"), "one\ntwo");
        assert_eq!(super::sanitize("trailing\r\n"), "trailing\n");
        assert!(
            !super::sanitize("a\r\nb").contains('\u{240d}'),
            "no control-picture glyph for carriage returns"
        );
    }

    #[test]
    fn sanitize_consumes_whole_ansi_sequences() {
        assert_eq!(super::sanitize("a\u{1b}[38;5;196mb\u{1b}[0mc"), "a␛b␛c");
        assert_eq!(super::sanitize("x\u{1b}]8;;http://e\u{7}y"), "x␛y");
        assert_eq!(super::sanitize("x\u{1b}(By"), "x␛y");
        assert_eq!(super::sanitize("plain"), "plain");
    }

    #[test]
    fn wrap_breaks_at_word_boundaries_for_every_marker() {
        let text = "alpha beta gamma delta epsilon";
        for marker in [Some("❯ "), Some("● "), Some("  "), None] {
            let lines = super::layout::wrap_text(text, &[], 14, marker);
            let joined: Vec<String> = lines.iter().map(line_text).collect();
            for line in &joined {
                assert!(
                    super::display_width(line.trim_end()) <= 14,
                    "marker {marker:?} line fits: {line:?} in {joined:?}"
                );
            }
            // No word is split across lines.
            for word in ["alpha", "beta", "gamma", "delta", "epsilon"] {
                assert!(
                    joined.iter().any(|line| line.contains(word)),
                    "word {word} whole under marker {marker:?}: {joined:?}"
                );
            }
        }
    }

    #[test]
    fn wrap_composes_nested_styles() {
        let text = "plain bolditalic tail";
        let bold = ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::BOLD);
        let italic = ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::ITALIC);
        let styles = vec![(6..16, bold), (10..16, italic)];
        let lines = super::layout::wrap_text(text, &styles, 40, None);
        let span = lines[0]
            .spans
            .iter()
            .find(|span| span.content.contains("italic"))
            .expect("italic span");
        assert!(span
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD));
        assert!(span
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::ITALIC));
    }

    #[test]
    fn blockquote_and_list_continuations_keep_their_prefix() {
        let rendered_md = super::markdown::render(
            "> quoted alpha beta gamma delta epsilon zeta\n\n- first item alpha beta gamma delta epsilon",
            20,
        );
        let lines =
            super::layout::wrap_text(&rendered_md.text, &rendered_md.styles, 20, Some("● "));
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        let quote_lines: Vec<&String> = texts.iter().filter(|line| line.contains("│")).collect();
        assert!(
            quote_lines.len() >= 2,
            "blockquote wraps to more than one line: {texts:?}"
        );
        assert!(
            texts
                .iter()
                .filter(|line| line.contains("gamma")
                    || line.contains("delta")
                    || line.contains("epsilon"))
                .any(|line| line.contains("│")),
            "wrapped quote continuation keeps the gutter: {texts:?}"
        );
    }

    #[test]
    fn focused_hint_is_omitted_when_it_cannot_fit() {
        let key = session("ses_focus_hint");
        let calls: Vec<ToolChild> = (0..6)
            .map(|index| {
                child(
                    &format!("c{index}"),
                    "Shell verylongcommand",
                    ItemStatus::Completed,
                )
            })
            .collect();
        let group = group_item("ghint", calls);
        let full = conversation_items(key, vec![group]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), presentation::CallDetail::Grouped, &[]);
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw wide");
        // The group summary is the first hit line under the blank separator.
        assert!(view.toggle_at(1), "summary line toggles focus");
        let mut narrow = Terminal::new(TestBackend::new(18, 8)).expect("narrow terminal");
        narrow
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw narrow");
        let buffer = narrow.backend().buffer();
        let rows: Vec<String> = (0..8)
            .map(|row| {
                (0..18)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
            })
            .collect();
        assert!(
            rows.iter().all(|row| !row.contains("Enter")),
            "hint omitted at narrow width: {rows:?}"
        );
        assert!(
            rows.iter()
                .all(|row| super::display_width(row.trim_end()) <= 18),
            "rows fit the narrow width: {rows:?}"
        );
    }
}
