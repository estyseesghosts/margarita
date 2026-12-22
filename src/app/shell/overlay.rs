//! The one bottom overlay slot (C1-05).
//!
//! Every menu and dialog opens here: a full-width pane at the bottom of
//! the screen that replaces the composer and footer and pushes the
//! transcript up. The pane has no border box; a `▔` rule in the
//! permission colour separates it from the transcript above.
//!
//! Shape (top to bottom): rule, title row, blank, body, blank, hints.
//! Total height is `5 + body_rows`. `conversation_layout` clamps it to
//! `height - 2`; when clamped the body gets what is left and the body
//! scrolls with its own offset inside `paint_overlay`.

use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Clear;
use ratatui::Frame;

use margarita_ui::ui;

use crate::app::composer::Composer;
use crate::app::conversation::Conversation;
use crate::app::permissions::Permissions;
use crate::app::screen::Screen;

/// Line-list content: title/subtitle/hints plus prebuilt body lines.
/// `scroll` is clamped in `paint_overlay` so the last row can show.
pub(crate) struct LinesContent {
    pub(crate) title: String,
    pub(crate) subtitle: Option<String>,
    pub(crate) hints: Vec<String>,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) scroll: usize,
}

impl LinesContent {
    /// Rows the body wants, before layout clamping.
    #[must_use]
    pub(crate) fn body_rows(&self) -> u16 {
        u16::try_from(self.lines.len()).unwrap_or(u16::MAX)
    }
}

/// Rows above and below the body inside the overlay rect: rule, title,
/// blank, blank, hints.
pub(crate) const OVERLAY_FIXED_ROWS: u16 = 5;

/// Total overlay height for a content asking for `body_rows` body rows.
pub(super) fn total_height(body_rows: u16) -> u16 {
    OVERLAY_FIXED_ROWS.saturating_add(body_rows)
}

/// Body rows left when the overlay rect was clamped by the layout.
fn clamped_body_rows(overlay: Rect) -> u16 {
    overlay.height.saturating_sub(OVERLAY_FIXED_ROWS)
}

/// Paints the overlay chrome around `content` into `o`: `Clear`, the
/// `▔` rule, the title row, then the body inset by two columns, then
/// the hints byline on the last row. Nothing paints outside `o`.
pub(crate) fn paint_overlay(frame: &mut Frame<'_>, o: Rect, content: &LinesContent) {
    if o.is_empty() {
        return;
    }
    frame.render_widget(Clear, o);
    // Rule row: full-width ▔ in PERMISSION.
    frame.render_widget(
        ui::rule(o.width, '▔', margarita_ui::theme::PERMISSION),
        Rect::new(o.x, o.y, o.width, 1),
    );
    if o.height < 2 {
        return;
    }
    // Title row: two spaces, bold PERMISSION title, optional dim subtitle.
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            content.title.clone(),
            ratatui::style::Style::default()
                .fg(margarita_ui::theme::PERMISSION)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(subtitle) = content.subtitle.as_ref().filter(|text| !text.is_empty()) {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            subtitle.clone(),
            ratatui::style::Style::default().fg(margarita_ui::theme::DIM),
        ));
    }
    frame.render_widget(Line::from(spans), Rect::new(o.x, o.y + 1, o.width, 1));
    // Body rows (blank row above at o.y+2 stays blank).
    let body_h = clamped_body_rows(o);
    if body_h > 0 && o.height > 3 {
        let body = Rect::new(
            o.x.saturating_add(2),
            o.y + 3,
            o.width.saturating_sub(4),
            body_h,
        );
        // Clamp so the last row can reach the bottom of the body.
        let max_scroll = content
            .lines
            .len()
            .saturating_sub(usize::from(body_h.max(1)));
        paint_lines(frame, body, &content.lines, content.scroll.min(max_scroll));
    }
    // Hints on the last row.
    if o.height >= 2 {
        let refs: Vec<&str> = content.hints.iter().map(String::as_str).collect();
        let line = Line::from(vec![Span::raw("  ")])
            .spans
            .into_iter()
            .chain(ui::byline(&refs).spans)
            .collect::<Vec<_>>();
        frame.render_widget(
            Line::from(line),
            Rect::new(o.x, o.y + o.height - 1, o.width, 1),
        );
    }
}

/// Paints `lines` from `scroll` for `area.height` rows straight into
/// the frame buffer. Callers clamp `scroll` themselves. No intermediate
/// `Vec<Line>` clone of the visible window is built.
pub(super) fn paint_lines(
    frame: &mut Frame<'_>,
    area: Rect,
    lines: &[Line<'static>],
    scroll: usize,
) {
    if area.is_empty() {
        return;
    }
    let buffer = frame.buffer_mut();
    for row in 0..area.height {
        let Some(line) = lines.get(scroll.saturating_add(usize::from(row))) else {
            break;
        };
        let y = area.y.saturating_add(row);
        buffer.set_line(area.x, y, line, area.width);
    }
}

pub(crate) fn help_unavailable(
    conversation: &Conversation,
) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut commands: Vec<&'static str> = Vec::new();
    let mut keys: Vec<&'static str> = Vec::new();
    if conversation
        .feature_reason(harness_api::Feature::Inbox)
        .is_some()
        && conversation
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.queue.is_none())
    {
        commands.push("queue");
    }
    if conversation
        .feature_reason(harness_api::Feature::Rewind)
        .is_some()
        || !client_core::RewindRoute::from_model(conversation.rewind_model()).uses_backend_stage()
    {
        commands.push("rewind");
    }
    if conversation
        .feature_reason(harness_api::Feature::HistoryRevert)
        .is_some()
    {
        commands.push("revert");
    }
    if conversation
        .feature_reason(harness_api::Feature::Compaction)
        .is_some()
    {
        commands.push("compact");
    }
    if conversation
        .feature_reason(harness_api::Feature::Fork)
        .is_some()
    {
        commands.push("fork");
    }
    if conversation
        .feature_reason(harness_api::Feature::SessionEditing)
        .is_some()
    {
        commands.push("rename");
    }
    if conversation
        .feature_reason(harness_api::Feature::Diff)
        .is_some()
    {
        commands.push("diff");
        keys.push("F9");
    }
    if conversation
        .feature_reason(harness_api::Feature::AgentSelection)
        .is_some()
    {
        commands.push("agent");
        keys.push("F11");
        keys.push("Shift+Tab");
    }
    let model_selection = conversation
        .feature_reason(harness_api::Feature::ModelSelection)
        .is_some();
    if model_selection {
        commands.push("model");
        commands.push("effort");
        keys.push("Alt+P");
    }
    if conversation
        .feature_reason(harness_api::Feature::SideQuestions)
        .is_some()
    {
        commands.push("btw");
    }
    if conversation
        .feature_reason(harness_api::Feature::FileUndo)
        .is_some()
    {
        commands.push("undo");
        commands.push("redo");
    }
    if conversation
        .feature_reason(harness_api::Feature::ServiceReload)
        .is_some()
    {
        commands.push("reload");
    }
    if conversation
        .feature_reason(harness_api::Feature::ServiceRestart)
        .is_some()
    {
        commands.push("restart");
    }
    if conversation
        .feature_reason(harness_api::Feature::SessionImport)
        .is_some()
    {
        commands.push("import");
    }
    if conversation
        .feature_reason(harness_api::Feature::Skills)
        .is_some()
    {
        commands.push("skills");
    }
    if conversation
        .feature_reason(harness_api::Feature::UsageLimits)
        .is_some()
        && conversation
            .feature_reason(harness_api::Feature::SessionStats)
            .is_some()
    {
        commands.push("usage");
    }
    if conversation
        .feature_reason(harness_api::Feature::Jobs)
        .is_some()
    {
        keys.push("F12");
    }
    if model_selection || !current_model_has_variants(conversation) {
        keys.push("Alt+E");
    }
    if conversation
        .feature_reason(harness_api::Feature::BackgroundTools)
        .is_some()
    {
        keys.push("Shift+F12");
    }
    if conversation
        .feature_reason(harness_api::Feature::Interactions)
        .is_some()
    {
        keys.push("F4");
    }
    if conversation
        .feature_reason(harness_api::Feature::Shell)
        .is_some()
    {
        keys.push("!<command>");
    }
    let commands_offered = conversation
        .snapshot
        .as_ref()
        .zip(conversation.session.as_ref())
        .and_then(|(snapshot, session)| snapshot.catalog_for(session))
        .and_then(|catalog| catalog.commands.loaded());
    if !crate::help::permissions_cycle_offered(commands_offered) {
        keys.push("Ctrl+Shift+Tab");
    }
    (commands, keys)
}

pub(crate) fn current_model_has_variants(conversation: &Conversation) -> bool {
    let Some(snapshot) = conversation.snapshot.as_ref() else {
        return true;
    };
    let Some(session) = conversation.session.as_ref() else {
        return true;
    };
    let Some(summary) = snapshot
        .sessions
        .iter()
        .find(|summary| &summary.key == session)
    else {
        return true;
    };
    let Some(model) = summary.model.as_ref() else {
        return true;
    };
    let Some(catalog) = snapshot.catalog_for(session) else {
        return true;
    };
    let Some(models) = catalog.models.loaded() else {
        return true;
    };
    models
        .iter()
        .find(|candidate| {
            candidate.model_id() == model.id && candidate.provider_id == model.provider_id
        })
        .is_none_or(|candidate| !candidate.variants.is_empty())
}

pub(crate) fn overlay_body_rows(screen: &Screen) -> usize {
    usize::from(screen.overlay_area.height.saturating_sub(5)).max(1)
}

pub(crate) fn help_scroll_max(conversation: &Conversation, screen: &Screen) -> usize {
    let commands = conversation
        .snapshot
        .as_ref()
        .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
        .zip(conversation.session.as_ref())
        .and_then(|(snapshot, session)| snapshot.catalog_for(session))
        .and_then(|catalog| catalog.commands.loaded())
        .unwrap_or_default();
    let (hidden_commands, hidden_keys) = help_unavailable(conversation);
    let rows = crate::help::rows(
        commands,
        &crate::help::Unavailable {
            commands: &hidden_commands,
            keys: &hidden_keys,
        },
    );
    let width = if screen.overlay_area.width > 0 {
        screen.overlay_area.width
    } else {
        conversation.transcript_area.width
    };
    let lines = if width >= 80 {
        rows.len().div_ceil(3).max(1)
    } else {
        rows.len()
    };
    lines.saturating_sub(overlay_body_rows(screen))
}

pub(crate) fn status_scroll_max(
    conversation: &Conversation,
    composer: &Composer,
    permissions: &Permissions,
    screen: &Screen,
) -> usize {
    let Some(snapshot) = &conversation.snapshot else {
        return 0;
    };
    let Some(summary) = snapshot
        .sessions
        .iter()
        .find(|summary| Some(&summary.key) == conversation.session.as_ref())
    else {
        return 0;
    };
    let mut lines = 5
        + usize::from(summary.archived)
        + usize::from(!snapshot.children_of(&summary.key).is_empty())
        + usize::from(
            composer.pending_models.contains_key(&summary.key) || summary.pending_model.is_some(),
        )
        + usize::from(summary.pending_agent.is_some())
        + usize::from(
            permissions
                .policy
                .as_ref()
                .is_some_and(|policy| policy.session == summary.key),
        )
        + 2;
    lines += snapshot
        .catalog_for(&summary.key)
        .map_or(1, |catalog| catalog.mcp_servers.items.len() + 2)
        .max(1);
    if !snapshot.diagnostics.is_empty() {
        lines += 2 + snapshot.diagnostics.len();
    }
    lines.saturating_sub(overlay_body_rows(screen))
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::paint_overlay;
    use super::LinesContent;

    fn row_text(buffer: &ratatui::buffer::Buffer, row: u16) -> String {
        (0..buffer.area.width)
            .filter_map(|column| buffer.cell((column, row)))
            .map(|cell| cell.symbol())
            .collect()
    }

    fn help_content(scroll: usize) -> LinesContent {
        let rows: Vec<(String, String)> = (0..40)
            .map(|index| (format!("/cmd{index}"), format!("does thing {index}")))
            .collect();
        let width = rows.iter().fold(0usize, |max, (label, _)| {
            max.max(unicode_width::UnicodeWidthStr::width(label.as_str()))
        });
        let lines = rows
            .iter()
            .map(|(label, description)| {
                ratatui::text::Line::from(format!("{label:<width$}   {description}"))
            })
            .collect();
        LinesContent {
            title: "Help".to_owned(),
            subtitle: None,
            hints: vec!["↑/↓ to scroll".to_owned(), "esc to close".to_owned()],
            lines,
            scroll,
        }
    }

    fn draw_help(width: u16, height: u16, scroll: usize) -> ratatui::buffer::Buffer {
        let content = help_content(scroll);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("backend");
        terminal
            .draw(|frame| {
                let area = frame.area();
                paint_overlay(frame, area, &content);
            })
            .expect("draw overlay");
        terminal.backend().buffer().clone()
    }

    #[test]
    fn overlay_rule_title_body_and_hints_land_on_expected_rows() {
        let buffer = draw_help(80, 24, 0);
        // Full-area pane: rule row 0, title row 1, blank 2, body 3.., hints last.
        assert_eq!(row_text(&buffer, 0).trim_end(), "▔".repeat(80));
        assert_eq!(
            buffer.cell((0, 0)).expect("rule cell").fg,
            margarita_ui::theme::PERMISSION
        );
        assert!(
            row_text(&buffer, 1).contains("Help"),
            "{}",
            row_text(&buffer, 1)
        );
        assert!(
            row_text(&buffer, 3).contains("/cmd0"),
            "{}",
            row_text(&buffer, 3)
        );
        assert!(row_text(&buffer, 2).trim().is_empty(), "blank above body");
        assert_eq!(
            row_text(&buffer, 23).trim_end(),
            "  ↑/↓ to scroll · esc to close"
        );
        // Rule paints only row 0; row 4 continues the body.
        assert!(
            row_text(&buffer, 4).contains("/cmd1"),
            "{}",
            row_text(&buffer, 4)
        );
    }

    #[test]
    fn overlay_scroll_clamps_to_the_last_row_at_small_sizes() {
        let buffer = draw_help(40, 12, 999);
        assert_eq!(row_text(&buffer, 0).trim_end(), "▔".repeat(40));
        assert!(row_text(&buffer, 1).contains("Help"));
        // Body height is 12-5=7, so the last visible row is /cmd39.
        assert!(
            row_text(&buffer, 3).contains("/cmd33"),
            "{}",
            row_text(&buffer, 3)
        );
        assert!(
            row_text(&buffer, 9).contains("/cmd39"),
            "{}",
            row_text(&buffer, 9)
        );
        assert!(row_text(&buffer, 10).trim().is_empty(), "blank above hints");
        assert!(
            row_text(&buffer, 11).contains("esc to close"),
            "{}",
            row_text(&buffer, 11)
        );
        drop(buffer);
    }

    #[test]
    fn lines_content_reports_its_wants() {
        let content = help_content(0);
        assert_eq!(content.title, "Help");
        assert_eq!(content.subtitle, None);
        assert_eq!(content.body_rows(), 40);
        assert_eq!(content.hints, ["↑/↓ to scroll", "esc to close"]);
    }
}
