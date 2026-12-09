//! The one bottom overlay slot (C1-05).
//!
//! Every menu and dialog opens here: a full-width pane at the bottom of
//! the screen that replaces the composer and footer and pushes the
//! transcript up. The pane has no border box; a `▔` rule in the
//! permission colour separates it from the transcript above.
//!
//! Shape (top to bottom): rule, title row, blank, body, blank, hints.
//! Total height is `5 + body_rows`. `conversation_layout` clamps it to
//! `height - 2`; when clamped the body gets what is left and each
//! content type scrolls with its own offset inside `render_body`.

use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Clear;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::ui;

/// What an open overlay needs from its content (one route's state).
pub(crate) trait OverlayContent {
    /// Title shown in bold `PERMISSION` on the row under the rule.
    fn title(&self) -> String;
    /// Optional dim text after the title, separated by two spaces.
    fn subtitle(&self) -> Option<String> {
        None
    }
    /// Rows the body wants at this width, before layout clamping.
    fn body_rows(&self, width: u16) -> u16;
    /// Paints the body into `area` (already inset by 2 columns).
    fn render_body(&self, frame: &mut Frame<'_>, area: Rect);
    /// Hint parts for the bottom byline, e.g.
    /// `["↑/↓ to select", "enter to confirm", "esc to close"]`.
    fn hints(&self) -> Vec<String>;
}

/// Rows above and below the body inside the overlay rect: rule, title,
/// blank, blank, hints.
pub(super) const OVERLAY_FIXED_ROWS: u16 = 5;

/// Total overlay height for a content asking for `body_rows` body rows.
pub(super) fn total_height(body_rows: u16) -> u16 {
    OVERLAY_FIXED_ROWS.saturating_add(body_rows)
}

/// Body rows left when the overlay rect was clamped by the layout.
fn clamped_body_rows(overlay: Rect) -> u16 {
    overlay.height.saturating_sub(OVERLAY_FIXED_ROWS)
}

/// Paints the overlay chrome around `content`'s body into `o`:
/// `Clear`, the `▔` rule, the title row, then the body inset by two
/// columns, then the hints byline on the last row. Nothing paints
/// outside `o`.
pub(crate) fn paint_overlay(frame: &mut Frame<'_>, o: Rect, content: &dyn OverlayContent) {
    if o.is_empty() {
        return;
    }
    frame.render_widget(Clear, o);
    // Rule row: full-width ▔ in PERMISSION.
    frame.render_widget(
        ui::rule(o.width, '▔', crate::theme::PERMISSION),
        Rect::new(o.x, o.y, o.width, 1),
    );
    if o.height < 2 {
        return;
    }
    // Title row: two spaces, bold PERMISSION title, optional dim subtitle.
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            content.title(),
            ratatui::style::Style::default()
                .fg(crate::theme::PERMISSION)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(subtitle) = content.subtitle().filter(|text| !text.is_empty()) {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            subtitle,
            ratatui::style::Style::default().fg(crate::theme::DIM),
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
        content.render_body(frame, body);
    }
    // Hints on the last row.
    if o.height >= 2 {
        let hints = content.hints();
        let refs: Vec<&str> = hints.iter().map(String::as_str).collect();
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

/// Helper for contents whose body is a plain list of lines: paints from
/// `scroll` for `area.height` rows. Callers clamp `scroll` themselves.
#[allow(dead_code)] // C1-06 contents reuse this
pub(super) fn paint_lines(
    frame: &mut Frame<'_>,
    area: Rect,
    lines: &[Line<'static>],
    scroll: usize,
) {
    let visible: Vec<Line<'static>> = lines
        .iter()
        .skip(scroll)
        .take(usize::from(area.height))
        .cloned()
        .collect();
    frame.render_widget(Paragraph::new(visible), area);
}

/// The Help route's content: B17's generated rows in two columns,
/// scrolled by the route's own offset (`App::help_scroll`).
#[allow(dead_code)] // retained for overlay unit tests; Help now uses LinesContent
pub(super) struct HelpContent {
    pub(super) rows: Vec<(String, String)>,
    pub(crate) scroll: usize,
}

impl OverlayContent for HelpContent {
    fn title(&self) -> String {
        "Help".to_owned()
    }

    fn body_rows(&self, _width: u16) -> u16 {
        u16::try_from(self.rows.len()).unwrap_or(u16::MAX)
    }

    fn render_body(&self, frame: &mut Frame<'_>, area: Rect) {
        // Clamp so the last row can reach the bottom of the body.
        let max_scroll = self
            .rows
            .len()
            .saturating_sub(usize::from(area.height.max(1)));
        let scroll = self.scroll.min(max_scroll);
        let width = self.rows.iter().fold(0usize, |max, (label, _)| {
            max.max(unicode_width::UnicodeWidthStr::width(label.as_str()))
        });
        let lines: Vec<Line<'static>> = self
            .rows
            .iter()
            .skip(scroll)
            .take(usize::from(area.height))
            .map(|(label, description)| Line::from(format!("{label:<width$}   {description}")))
            .collect();
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn hints(&self) -> Vec<String> {
        vec!["↑/↓ to scroll".to_owned(), "esc to close".to_owned()]
    }
}

/// Line-list content: title/subtitle/hints plus prebuilt body lines.
/// `scroll` is clamped in `render_body` so the last row can show.
pub(crate) struct LinesContent {
    pub(crate) title: String,
    pub(crate) subtitle: Option<String>,
    pub(crate) hints: Vec<String>,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) scroll: usize,
}

impl OverlayContent for LinesContent {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn subtitle(&self) -> Option<String> {
        self.subtitle.clone()
    }

    fn body_rows(&self, _width: u16) -> u16 {
        u16::try_from(self.lines.len()).unwrap_or(u16::MAX)
    }

    fn render_body(&self, frame: &mut Frame<'_>, area: Rect) {
        let max_scroll = self
            .lines
            .len()
            .saturating_sub(usize::from(area.height.max(1)));
        paint_lines(frame, area, &self.lines, self.scroll.min(max_scroll));
    }

    fn hints(&self) -> Vec<String> {
        self.hints.clone()
    }
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::paint_overlay;
    use super::HelpContent;
    use super::OverlayContent;

    fn row_text(buffer: &ratatui::buffer::Buffer, row: u16) -> String {
        (0..buffer.area.width)
            .filter_map(|column| buffer.cell((column, row)))
            .map(|cell| cell.symbol())
            .collect()
    }

    fn draw_help(width: u16, height: u16, scroll: usize) -> ratatui::buffer::Buffer {
        let rows: Vec<(String, String)> = (0..40)
            .map(|index| (format!("/cmd{index}"), format!("does thing {index}")))
            .collect();
        let content = HelpContent { rows, scroll };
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
            crate::theme::PERMISSION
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
        let _ = buffer;
    }

    #[test]
    fn help_content_reports_its_wants() {
        let content = HelpContent {
            rows: vec![("/x".to_owned(), "y".to_owned())],
            scroll: 0,
        };
        assert_eq!(content.title(), "Help");
        assert_eq!(content.subtitle(), None);
        assert_eq!(content.body_rows(80), 1);
        assert_eq!(content.hints(), ["↑/↓ to scroll", "esc to close"]);
    }
}
