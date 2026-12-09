//! Shared drawing primitives: text fitting, rules, bylines, list rows,
//! key-value rows, a centred scrolling window and a height ratchet.
//!
//! These draw lines only; callers place them. All widths are display
//! cells (`unicode_width`), never bytes, and a wide character is never
//! split.

use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use unicode_width::UnicodeWidthChar;
use unicode_width::UnicodeWidthStr;

fn char_width(character: char) -> usize {
    character.width().unwrap_or(0)
}

/// The prefix of `text` fitting in `cells`, by display cells.
fn take_cells(text: &str, cells: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for character in text.chars() {
        let width = char_width(character);
        if used + width > cells {
            break;
        }
        used += width;
        out.push(character);
    }
    out
}

/// The suffix of `text` fitting in `cells`, by display cells.
fn take_last_cells(text: &str, cells: usize) -> String {
    let mut reversed = String::new();
    let mut used = 0usize;
    for character in text.chars().rev() {
        let width = char_width(character);
        if used + width > cells {
            break;
        }
        used += width;
        reversed.push(character);
    }
    reversed.chars().rev().collect()
}

/// Cuts to `cells`, ending with `…` when cut.
#[must_use]
pub fn truncate_end(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        return text.to_owned();
    }
    if cells == 0 {
        return String::new();
    }
    if cells == 1 {
        return "…".to_owned();
    }
    format!("{}…", take_cells(text, cells - 1))
}

/// Keeps the end, starting with `…` when cut. For paths: the file name stays.
#[must_use]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub fn truncate_start(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        return text.to_owned();
    }
    if cells == 0 {
        return String::new();
    }
    if cells == 1 {
        return "…".to_owned();
    }
    format!("…{}", take_last_cells(text, cells - 1))
}

/// Keeps both ends with `…` in the middle.
#[must_use]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub fn truncate_middle(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        return text.to_owned();
    }
    if cells == 0 {
        return String::new();
    }
    if cells == 1 {
        return "…".to_owned();
    }
    let budget = cells - 1;
    let head = budget.div_ceil(2);
    let tail = budget - head;
    format!("{}…{}", take_cells(text, head), take_last_cells(text, tail))
}

/// A full-width line of one repeated character.
#[must_use]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub fn rule(width: u16, glyph: char, color: Color) -> Line<'static> {
    let cells = usize::from(width);
    let glyph_width = char_width(glyph);
    let repeated = if glyph_width == 0 {
        glyph.to_string().repeat(cells)
    } else {
        glyph
            .to_string()
            .repeat(cells.checked_div(glyph_width).unwrap_or(0))
    };
    Line::from(Span::styled(repeated, Style::default().fg(color)))
}

/// Joins the non-empty parts with " · ", all in DIM.
#[must_use]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub fn byline(parts: &[&str]) -> Line<'static> {
    let style = Style::default().fg(crate::theme::DIM);
    let mut spans = Vec::new();
    for part in parts.iter().filter(|part| !part.is_empty()) {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", style));
        }
        spans.push(Span::styled((*part).to_owned(), style));
    }
    Line::from(spans)
}

/// One selectable list row.
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub struct Row<'a> {
    /// The row's main text.
    pub label: &'a str,
    /// Secondary text after the label column.
    pub detail: &'a str,
    /// Whether this row is the current selection.
    pub selected: bool,
    /// Whether the row can be acted on; disabled rows are all DIM.
    pub enabled: bool,
}

/// `❯ label   detail` when selected, `  label   detail` otherwise.
/// The label column is `label_width` cells wide; the detail is DIM.
/// Selected: label in SELECTION and bold. Disabled: everything DIM.
#[must_use]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub fn list_row(row: &Row<'_>, label_width: usize, width: usize) -> Line<'static> {
    let prefix = if row.selected { "❯ " } else { "  " };
    let label = if row.label.width() > label_width {
        truncate_end(row.label, label_width)
    } else {
        format!(
            "{}{}",
            row.label,
            " ".repeat(label_width - row.label.width())
        )
    };
    let (prefix_style, label_style, detail_style) = if !row.enabled {
        let dim = Style::default().fg(crate::theme::DIM);
        (dim, dim, dim)
    } else if row.selected {
        let selected = Style::default()
            .fg(crate::theme::SELECTION)
            .add_modifier(Modifier::BOLD);
        (selected, selected, Style::default().fg(crate::theme::DIM))
    } else {
        (
            Style::default().fg(crate::theme::TEXT),
            Style::default().fg(crate::theme::TEXT),
            Style::default().fg(crate::theme::DIM),
        )
    };
    let mut spans = vec![
        Span::styled(prefix.to_owned(), prefix_style),
        Span::styled(label, label_style),
    ];
    if !row.detail.is_empty() {
        spans.push(Span::styled("   ".to_owned(), detail_style));
        spans.push(Span::styled(row.detail.to_owned(), detail_style));
    }
    Line::from(clip_spans(spans, width))
}

/// Clips styled spans to `width` display cells without splitting a wide
/// character.
fn clip_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for span in spans {
        if used >= width {
            break;
        }
        let mut text = String::new();
        for character in span.content.chars() {
            let cell = char_width(character);
            if used + cell > width {
                break;
            }
            used += cell;
            text.push(character);
        }
        if !text.is_empty() {
            out.push(Span::styled(text, span.style));
        }
    }
    out
}

/// First index to show so `selected` is centred in `rows`, clamped to the list.
#[must_use]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub fn centred_window(selected: usize, len: usize, rows: usize) -> usize {
    if len == 0 || rows == 0 || len <= rows {
        return 0;
    }
    selected
        .saturating_sub(rows / 2)
        .min(len.saturating_sub(rows))
}

/// Two columns: key in DIM padded to `key_width`, value in TEXT.
#[must_use]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub fn key_value(key: &str, value: &str, key_width: usize) -> Line<'static> {
    let key_column = if key.width() > key_width {
        truncate_end(key, key_width)
    } else {
        format!("{}{}", key, " ".repeat(key_width - key.width()))
    };
    Line::from(vec![
        Span::styled(key_column, Style::default().fg(crate::theme::DIM)),
        Span::styled(value.to_owned(), Style::default().fg(crate::theme::TEXT)),
    ])
}

/// A height that never shrinks while something is visible.
#[derive(Default)]
#[allow(dead_code)] // C1-05/C1-06 (or later C2/C3) consumer
pub struct Ratchet {
    max: u16,
}

#[allow(dead_code)] // consumed by later layout work
impl Ratchet {
    /// Returns max(height, every height seen since the last reset).
    pub fn hold(&mut self, height: u16) -> u16 {
        self.max = self.max.max(height);
        self.max
    }

    /// Forgets every held height.
    pub fn reset(&mut self) {
        self.max = 0;
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;
    use ratatui::style::Modifier;
    use unicode_width::UnicodeWidthStr;

    use super::byline;
    use super::centred_window;
    use super::key_value;
    use super::list_row;
    use super::rule;
    use super::truncate_end;
    use super::truncate_middle;
    use super::truncate_start;
    use super::Ratchet;
    use super::Row;

    fn text(line: &ratatui::text::Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn truncation_handles_zero_one_and_two_cells() {
        assert_eq!(truncate_end("abc", 0), "");
        assert_eq!(truncate_end("abc", 1), "…");
        assert_eq!(truncate_end("abc", 2), "a…");
        assert_eq!(truncate_end("abc", 3), "abc");
        assert_eq!(truncate_end("abc", 9), "abc");
        assert_eq!(truncate_start("abc", 0), "");
        assert_eq!(truncate_start("abc", 1), "…");
        assert_eq!(truncate_start("abc", 2), "…c");
        assert_eq!(truncate_middle("abcdef", 0), "");
        assert_eq!(truncate_middle("abcdef", 1), "…");
        assert_eq!(truncate_middle("abcdef", 4), "ab…f");
        assert_eq!(truncate_middle("abcdef", 6), "abcdef");
    }

    #[test]
    fn truncation_measures_wide_characters_in_cells() {
        // 界 is 2 cells; emoji ▸/😀 occupy 2 cells in unicode-width.
        assert_eq!(truncate_end("a界b", 3), "a…");
        assert_eq!(truncate_end("a界b", 4), "a界b");
        assert_eq!(truncate_start("a界b", 3), "…b");
        assert_eq!(truncate_start("a界b", 4), "a界b");
        assert_eq!(truncate_start("a界b", 5), "a界b");
        assert_eq!(truncate_start("x界b界", 4), "…b界");
        assert_eq!(truncate_middle("a界b界c", 5), "a…c");
        assert_eq!(truncate_end("😀x", 2), "…");
        assert_eq!(truncate_end("😀x", 3), "😀x");
        assert_eq!(truncate_middle("", 5), "");
        assert_eq!(truncate_end("", 0), "");
    }

    #[test]
    fn rule_repeats_the_glyph_to_the_width() {
        let line = rule(5, '▔', crate::theme::PERMISSION);
        assert_eq!(text(&line), "▔▔▔▔▔");
        assert_eq!(line.spans[0].style.fg, Some(crate::theme::PERMISSION));
        assert_eq!(text(&rule(0, '─', crate::theme::DIM)), "");
        assert_eq!(text(&rule(3, '─', crate::theme::DIM)), "───");
    }

    #[test]
    fn byline_joins_non_empty_parts_in_dim() {
        let line = byline(&["↑/↓ to select", "", "esc to close"]);
        assert_eq!(text(&line), "↑/↓ to select · esc to close");
        for span in &line.spans {
            assert_eq!(span.style.fg, Some(crate::theme::DIM), "{}", span.content);
        }
        assert_eq!(text(&byline(&[])), "");
        assert_eq!(text(&byline(&["", ""])), "");
        assert_eq!(text(&byline(&["enter to confirm"])), "enter to confirm");
    }

    #[test]
    fn list_row_prefixes_styles_and_clips() {
        let selected = Row {
            label: "model-a",
            detail: "provider",
            selected: true,
            enabled: true,
        };
        let line = list_row(&selected, 10, 40);
        assert_eq!(text(&line), "❯ model-a      provider");
        let label_span = &line.spans[1];
        assert_eq!(label_span.style.fg, Some(crate::theme::SELECTION));
        assert!(label_span.style.add_modifier.contains(Modifier::BOLD));

        let plain = Row {
            label: "model-b",
            detail: "",
            selected: false,
            enabled: true,
        };
        assert_eq!(text(&list_row(&plain, 10, 40)), "  model-b   ");

        let disabled = Row {
            label: "model-c",
            detail: "off",
            selected: true,
            enabled: false,
        };
        let line = list_row(&disabled, 10, 40);
        for span in &line.spans {
            assert_eq!(span.style.fg, Some(crate::theme::DIM), "{}", span.content);
        }

        // Clipping never exceeds the width and never splits a wide char.
        let wide = Row {
            label: "日本語ラベル",
            detail: "詳細です",
            selected: false,
            enabled: true,
        };
        let clipped = list_row(&wide, 8, 10);
        assert!(text(&clipped).width() <= 10, "{}", text(&clipped));
        assert_eq!(text(&list_row(&wide, 8, 0)), "");
        assert_eq!(text(&list_row(&wide, 8, 1)), " ");
    }

    #[test]
    fn centred_window_centres_and_clamps() {
        assert_eq!(centred_window(0, 0, 5), 0);
        assert_eq!(centred_window(3, 5, 5), 0);
        assert_eq!(centred_window(0, 20, 5), 0);
        assert_eq!(centred_window(10, 20, 5), 8);
        assert_eq!(centred_window(19, 20, 5), 15);
        assert_eq!(centred_window(7, 20, 0), 0);
        assert_eq!(centred_window(7, 20, 1), 7);
        assert_eq!(centred_window(7, 20, 4), 5);
    }

    #[test]
    fn key_value_pads_the_key_column() {
        let line = key_value("Model", "opus", 10);
        assert_eq!(text(&line), "Model     opus");
        assert_eq!(line.spans[0].style.fg, Some(crate::theme::DIM));
        assert_eq!(line.spans[1].style.fg, Some(crate::theme::TEXT));
        assert_eq!(text(&key_value("LongerKey", "v", 4)), "Lon…v");
        assert_eq!(text(&key_value("界", "v", 4)), "界  v");
    }

    #[test]
    fn ratchet_holds_until_reset() {
        let mut ratchet = Ratchet::default();
        assert_eq!(ratchet.hold(3), 3);
        assert_eq!(ratchet.hold(1), 3);
        assert_eq!(ratchet.hold(5), 5);
        assert_eq!(ratchet.hold(2), 5);
        ratchet.reset();
        assert_eq!(ratchet.hold(2), 2);
    }

    #[test]
    fn colour_type_is_the_role_type() {
        // Guard against accidental literal use sites creeping into tests:
        // rules take a Color, roles supply one.
        let _ = rule(1, '─', Color::Reset);
    }
}
