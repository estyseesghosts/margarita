//! The one bounded diff-cell painter shared by the transcript and Changes.
//!
//! Both surfaces paint server-reported patch text. Keeping clip, padding and
//! palette here means a long source line is never reflowed and an add/remove
//! background always reaches exactly the allocated row rectangle.

use projection::DiffLineKind;
use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthChar;
use unicode_width::UnicodeWidthStr;

/// Classifies a raw patch line by its unified-diff role. The Changes reviewer
/// receives raw server text, so it needs the same classification the projected
/// `DiffLine` already carries for inline transcript previews.
#[must_use]
pub(crate) fn kind_for_patch_line(line: &str) -> DiffLineKind {
    match line.chars().next() {
        Some('+') => DiffLineKind::Add,
        Some('-') => DiffLineKind::Remove,
        Some('@') => DiffLineKind::Header,
        _ => DiffLineKind::Context,
    }
}

#[cfg(test)]
mod tests {
    use projection::DiffLineKind;

    use super::kind_for_patch_line;

    #[test]
    fn patch_lines_classify_by_their_diff_role() {
        assert_eq!(kind_for_patch_line("+added"), DiffLineKind::Add);
        assert_eq!(kind_for_patch_line("-removed"), DiffLineKind::Remove);
        assert_eq!(kind_for_patch_line("@@ -1 +1 @@"), DiffLineKind::Header);
        assert_eq!(kind_for_patch_line(" context"), DiffLineKind::Context);
    }

    fn row_text(line: &ratatui::text::Line<'static>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn unnumbered_paint_has_two_space_gutter_and_no_numbers() {
        let row = super::DiffRow {
            kind: DiffLineKind::Add,
            text: "hello",
            old_line: None,
            new_line: Some(7),
            word_ranges: &[],
        };
        let lines = super::paint(&row, 0, 20);
        assert_eq!(lines.len(), 1);
        let text = row_text(&lines[0]);
        assert!(text.starts_with("  + hello"), "{text}");
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(text.as_str()),
            20,
            "padded to width"
        );
        assert_eq!(
            lines[0]
                .spans
                .iter()
                .find(|span| span.content.contains('+'))
                .expect("marker")
                .style
                .bg,
            Some(crate::theme::DIFF_ADDED_BG)
        );
    }

    #[test]
    fn numbered_paint_shows_new_number_for_adds_old_for_removes() {
        let add = super::DiffRow {
            kind: DiffLineKind::Add,
            text: "n",
            old_line: None,
            new_line: Some(42),
            word_ranges: &[],
        };
        let text = row_text(&super::paint(&add, 2, 20)[0]);
        assert!(text.starts_with("42  + n"), "{text}");
        let rem = super::DiffRow {
            kind: DiffLineKind::Remove,
            text: "o",
            old_line: Some(9),
            new_line: None,
            word_ranges: &[],
        };
        let text = row_text(&super::paint(&rem, 2, 20)[0]);
        assert!(text.starts_with(" 9  - o"), "{text}");
    }

    #[test]
    fn wrapping_repeats_the_marker_and_blanks_the_number_at_forty() {
        let long = "x".repeat(60);
        let row = super::DiffRow {
            kind: DiffLineKind::Add,
            text: &long,
            old_line: None,
            new_line: Some(3),
            word_ranges: &[],
        };
        let lines = super::paint(&row, 1, 40);
        assert_eq!(lines.len(), 2);
        let first = row_text(&lines[0]);
        let second = row_text(&lines[1]);
        assert!(first.starts_with("3  + x"), "{first}");
        assert!(
            second.starts_with("   + x"),
            "continuation repeats marker, blank number: {second}"
        );
        for line in &lines {
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(row_text(line).as_str()),
                40
            );
        }
    }

    #[test]
    fn word_ranges_get_the_word_background() {
        let ranges: [std::ops::Range<usize>; 2] = [5..7, 7..9];
        let row = super::DiffRow {
            kind: DiffLineKind::Remove,
            text: "keep drop rest",
            old_line: Some(1),
            new_line: None,
            word_ranges: &ranges,
        };
        let lines = super::paint(&row, 1, 30);
        let highlighted = lines[0]
            .spans
            .iter()
            .find(|span| span.style.bg == Some(crate::theme::DIFF_REMOVED_WORD))
            .expect("drop span");
        assert!(highlighted.content.contains("dr") || highlighted.content.contains("op"));
    }
}

use std::ops::Range;

/// One diff line to paint, without its leading `+`/`-`/space marker.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DiffRow<'a> {
    pub kind: DiffLineKind,
    pub text: &'a str,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub word_ranges: &'a [Range<usize>],
}

fn row_styles(kind: DiffLineKind) -> (Style, Style, Style) {
    // (mark/number, text base, word-range background-only overlay)
    let (mark, bg, word) = match kind {
        DiffLineKind::Add => (
            crate::theme::DIFF_ADDED_MARK,
            crate::theme::DIFF_ADDED_BG,
            crate::theme::DIFF_ADDED_WORD,
        ),
        DiffLineKind::Remove => (
            crate::theme::DIFF_REMOVED_MARK,
            crate::theme::DIFF_REMOVED_BG,
            crate::theme::DIFF_REMOVED_WORD,
        ),
        DiffLineKind::Header => (
            crate::theme::PERMISSION,
            ratatui::style::Color::Reset,
            crate::theme::DIM,
        ),
        DiffLineKind::Context => (
            crate::theme::DIM,
            ratatui::style::Color::Reset,
            crate::theme::DIM,
        ),
    };
    let mark_style = Style::default().fg(mark);
    let mark_style = if kind == DiffLineKind::Context || kind == DiffLineKind::Header {
        mark_style
    } else {
        mark_style.bg(bg)
    };
    let text_style = Style::default().fg(crate::theme::TEXT);
    let text_style = if kind == DiffLineKind::Context || kind == DiffLineKind::Header {
        text_style
    } else {
        text_style.bg(bg)
    };
    let _ = word;
    (mark_style, text_style, Style::default().bg(word))
}

/// Number shown for a row, or `None` when unnumbered/unknown.
fn shown_number(row: &DiffRow<'_>, gutter_digits: usize) -> Option<u32> {
    if gutter_digits == 0 {
        return None;
    }
    match row.kind {
        DiffLineKind::Remove => row.old_line,
        _ => row.new_line,
    }
}

/// Paints one diff row into one or more terminal rows of exactly `width`
/// cells. A numbered row's gutter is the right-aligned number, two spaces,
/// the marker and one space; an unnumbered row's gutter is two spaces, the
/// marker and one space. Continuations repeat the marker with a blank
/// number. Word ranges repaint their bytes on the word background.
#[must_use]
pub(crate) fn paint(
    row: &DiffRow<'_>,
    gutter_digits: usize,
    width: usize,
) -> Vec<ratatui::text::Line<'static>> {
    let (mark_style, text_style, word_style) = row_styles(row.kind);
    let marker = match row.kind {
        DiffLineKind::Add => "+",
        DiffLineKind::Remove => "-",
        _ => " ",
    };
    let numbered = gutter_digits > 0;
    let gutter_width = if numbered { gutter_digits + 4 } else { 4 };
    let avail = width.saturating_sub(gutter_width).max(1);
    let number = shown_number(row, gutter_digits);
    // Split text into cell chunks, remembering the byte range of each chunk
    // so word highlights land on the right bytes.
    let mut chunks: Vec<(String, Range<usize>)> = Vec::new();
    let mut current = String::new();
    let mut current_start = 0usize;
    let mut cells = 0usize;
    for (offset, character) in row.text.char_indices() {
        let cw = character.width().unwrap_or(0);
        if cells > 0 && cells + cw > avail {
            chunks.push((std::mem::take(&mut current), current_start..offset));
            current_start = offset;
            cells = 0;
        }
        current.push(character);
        cells += cw;
    }
    chunks.push((current, current_start..row.text.len()));
    if chunks.is_empty() {
        chunks.push((String::new(), 0..0));
    }
    let mut out = Vec::new();
    for (index, (chunk, byte_range)) in chunks.iter().enumerate() {
        let mut spans: Vec<Span<'static>> = Vec::new();
        if numbered {
            let label = if index == 0 {
                number.map_or_else(
                    || " ".repeat(gutter_digits),
                    |n| format!("{n:>gutter_digits$}"),
                )
            } else {
                " ".repeat(gutter_digits)
            };
            spans.push(Span::styled(label, mark_style));
            spans.push(Span::styled(
                "  ",
                pad_style(row.kind, mark_style, text_style),
            ));
        } else {
            spans.push(Span::styled(
                "  ",
                pad_style(row.kind, mark_style, text_style),
            ));
        }
        spans.push(Span::styled(marker.to_owned(), mark_style));
        spans.push(Span::styled(
            " ",
            pad_style(row.kind, mark_style, text_style),
        ));
        // Text with word highlights.
        let mut cursor = byte_range.start;
        for range in row
            .word_ranges
            .iter()
            .filter(|r| r.end > byte_range.start && r.start < byte_range.end)
        {
            let s = range.start.max(byte_range.start);
            let e = range.end.min(byte_range.end);
            if s > cursor {
                spans.push(Span::styled(row.text[cursor..s].to_owned(), text_style));
            }
            if e > s {
                spans.push(Span::styled(
                    row.text[s..e].to_owned(),
                    text_style.patch(word_style),
                ));
            }
            cursor = e;
        }
        if cursor < byte_range.end {
            spans.push(Span::styled(
                row.text[cursor..byte_range.end].to_owned(),
                text_style,
            ));
        }
        if chunk.is_empty() {
            // no spans needed
        }
        let used: usize = spans.iter().map(|span| span.content.width()).sum();
        if used < width {
            spans.push(Span::styled(" ".repeat(width - used), text_style));
        }
        out.push(ratatui::text::Line::from(spans));
    }
    out
}

fn pad_style(kind: DiffLineKind, _mark: Style, text: Style) -> Style {
    let _ = kind;
    text
}
