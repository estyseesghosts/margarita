//! Shared drawing primitives: text fitting, rules, bylines, list rows,
//! key-value rows and a centred scrolling window.
//!
//! These draw lines only; callers place them. All widths are display
//! cells (`unicode_width`), never bytes, and a wide character is never
//! split.

use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;
use unicode_width::UnicodeWidthStr;

fn grapheme_width(grapheme: &str) -> usize {
    UnicodeWidthStr::width(grapheme)
}

/// The prefix of `text` fitting in `cells`, by display cells.
fn take_cells(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for grapheme in text.graphemes(true) {
        let width = grapheme_width(grapheme);
        if used + width > cells {
            break;
        }
        used += width;
        out.push_str(grapheme);
    }
    out
}

/// The suffix of `text` fitting in `cells`, by display cells.
fn take_last_cells(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        return text.to_owned();
    }
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    let mut suffix: Vec<&str> = Vec::new();
    let mut used = 0usize;
    for grapheme in graphemes.iter().rev() {
        let width = grapheme_width(grapheme);
        if used + width > cells {
            break;
        }
        used += width;
        suffix.push(grapheme);
    }
    suffix.iter().rev().copied().collect()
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

/// A full-width line of one repeated character.
#[must_use]
pub fn rule(width: u16, glyph: char, color: Color) -> Line<'static> {
    let cells = usize::from(width);
    let glyph_width = glyph.width().unwrap_or(0);
    // A zero-width (or unknown-width) glyph paints nothing: repeating
    // it could only build a long invisible string. A wide glyph
    // repeats floor(cells / glyph_width) times, never split, so the
    // line is at most `cells` wide and may end a cell short.
    let repeated = if cells == 0 || glyph_width == 0 {
        String::new()
    } else {
        glyph.to_string().repeat(cells / glyph_width)
    };
    Line::from(Span::styled(repeated, Style::default().fg(color)))
}

/// Joins the non-empty parts with " · ", all in DIM.
#[must_use]
pub fn byline(parts: &[&str]) -> Line<'static> {
    let style = Style::default().fg(margarita_ui::theme::DIM);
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
        let dim = Style::default().fg(margarita_ui::theme::DIM);
        (dim, dim, dim)
    } else if row.selected {
        let selected = Style::default()
            .fg(margarita_ui::theme::SELECTION)
            .add_modifier(Modifier::BOLD);
        (
            selected,
            selected,
            Style::default().fg(margarita_ui::theme::DIM),
        )
    } else {
        (
            Style::default().fg(margarita_ui::theme::TEXT),
            Style::default().fg(margarita_ui::theme::TEXT),
            Style::default().fg(margarita_ui::theme::DIM),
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
    // Fast path: everything already fits, so the spans pass through
    // untouched instead of being rebuilt character by character.
    let total: usize = spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum();
    if total <= width {
        return spans;
    }
    let mut out = Vec::new();
    let mut used = 0usize;
    for span in spans {
        if used >= width {
            break;
        }
        // Fast path per span: a span that fits whole keeps its
        // original string instead of a rebuilt copy.
        let span_width = UnicodeWidthStr::width(span.content.as_ref());
        if used + span_width <= width {
            used += span_width;
            if !span.content.is_empty() {
                out.push(span);
            }
            continue;
        }
        let mut text = String::new();
        for grapheme in span.content.as_ref().graphemes(true) {
            let cell = grapheme_width(grapheme);
            if used + cell > width {
                break;
            }
            used += cell;
            text.push_str(grapheme);
        }
        if !text.is_empty() {
            out.push(Span::styled(text, span.style));
        }
    }
    out
}

/// First index to show so `selected` is centred in `rows`, clamped to the list.
#[must_use]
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
pub fn key_value(key: &str, value: &str, key_width: usize) -> Line<'static> {
    let key_column = if key.width() > key_width {
        truncate_end(key, key_width)
    } else {
        format!("{}{}", key, " ".repeat(key_width - key.width()))
    };
    Line::from(vec![
        Span::styled(key_column, Style::default().fg(margarita_ui::theme::DIM)),
        Span::styled(
            value.to_owned(),
            Style::default().fg(margarita_ui::theme::TEXT),
        ),
    ])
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
    use super::truncate_start;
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
        assert_eq!(truncate_end("😀x", 2), "…");
        assert_eq!(truncate_end("😀x", 3), "😀x");
        assert_eq!(truncate_end("", 0), "");
    }

    #[test]
    fn truncation_never_splits_a_grapheme_cluster() {
        let family = "👨‍👩‍👧‍👦";
        assert_eq!(truncate_end(family, 2), family);
        // One 2-cell grapheme plus ASCII: budgets inside the sequence
        // keep the whole family or drop it, never an orphaned joiner.
        assert_eq!(
            truncate_end(&format!("{family}xy"), 3),
            format!("{family}…")
        );
        assert_eq!(
            truncate_end(&format!("{family}xyz"), 4),
            format!("{family}x…")
        );
        assert_eq!(
            truncate_start(&format!("xy{family}"), 3),
            format!("…{family}")
        );
        // Combining marks stay with their base.
        assert_eq!(truncate_end("e\u{301}xy", 2), "e\u{301}…");
        assert_eq!(truncate_start("xye\u{301}", 2), "…e\u{301}");
        // The styled-span clip path goes through the same helpers.
        let row = Row {
            label: &format!("{family}{family}"),
            detail: "",
            selected: false,
            enabled: true,
        };
        let clipped = list_row(&row, 3, 20);
        assert_eq!(text(&clipped), format!("  {family}…"), "{}", text(&clipped));
    }

    #[test]
    fn rule_repeats_the_glyph_to_the_width() {
        let line = rule(5, '▔', margarita_ui::theme::PERMISSION);
        assert_eq!(text(&line), "▔▔▔▔▔");
        assert_eq!(
            line.spans[0].style.fg,
            Some(margarita_ui::theme::PERMISSION)
        );
        assert_eq!(text(&rule(0, '─', margarita_ui::theme::DIM)), "");
        assert_eq!(text(&rule(3, '─', margarita_ui::theme::DIM)), "───");
        // Wide glyphs are never split: floor(5/2) copies, 4 cells.
        let wide = rule(5, '界', margarita_ui::theme::DIM);
        assert_eq!(text(&wide), "界界");
        assert_eq!(text(&wide).width(), 4);
        assert_eq!(text(&rule(1, '界', margarita_ui::theme::DIM)), "");
        // Zero-width glyphs paint nothing instead of a long invisible string.
        assert_eq!(text(&rule(5, '\u{200b}', margarita_ui::theme::DIM)), "");
    }

    #[test]
    fn byline_joins_non_empty_parts_in_dim() {
        let line = byline(&["↑/↓ to select", "", "esc to close"]);
        assert_eq!(text(&line), "↑/↓ to select · esc to close");
        for span in &line.spans {
            assert_eq!(
                span.style.fg,
                Some(margarita_ui::theme::DIM),
                "{}",
                span.content
            );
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
        assert_eq!(label_span.style.fg, Some(margarita_ui::theme::SELECTION));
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
            assert_eq!(
                span.style.fg,
                Some(margarita_ui::theme::DIM),
                "{}",
                span.content
            );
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
        assert_eq!(line.spans[0].style.fg, Some(margarita_ui::theme::DIM));
        assert_eq!(line.spans[1].style.fg, Some(margarita_ui::theme::TEXT));
        assert_eq!(text(&key_value("LongerKey", "v", 4)), "Lon…v");
        assert_eq!(text(&key_value("界", "v", 4)), "界  v");
    }

    #[test]
    fn colour_type_is_the_role_type() {
        // Guard against accidental literal use sites creeping into tests:
        // rules take a Color, roles supply one. The produced span must
        // actually carry the colour it was handed.
        let line = rule(1, '─', Color::Reset);
        assert_eq!(text(&line), "─");
        assert_eq!(line.spans.len(), 1);
        assert_eq!(line.spans[0].style.fg, Some(Color::Reset));
    }
}
