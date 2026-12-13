//! The one bounded diff-cell painter shared by the transcript and Changes.
//!
//! Both surfaces paint server-reported patch text. Keeping clip, padding and
//! palette here means a long source line is never reflowed and an add/remove
//! background always reaches exactly the allocated row rectangle.

use projection::DiffLineKind;
use ratatui::style::Style;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
/// Classifies a raw patch line by its unified-diff role. The Changes reviewer
/// receives raw server text, so it needs the same classification the projected
/// `DiffLine` already carries for inline transcript previews.
#[must_use]
pub(crate) fn kind_for_patch_line(line: &str) -> DiffLineKind {
    if line.starts_with("---") || line.starts_with("+++") || line.starts_with("@@") {
        return DiffLineKind::Header;
    }
    match line.chars().next() {
        Some('+') => DiffLineKind::Add,
        Some('-') => DiffLineKind::Remove,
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
    #[test]
    fn patch_header_lines_classify_as_header() {
        assert_eq!(kind_for_patch_line("--- a/src.rs"), DiffLineKind::Header);
        assert_eq!(kind_for_patch_line("+++ b/src.rs"), DiffLineKind::Header);
        assert_eq!(kind_for_patch_line("@@ -1,2 +1,2 @@"), DiffLineKind::Header);
        assert_eq!(kind_for_patch_line("+added"), DiffLineKind::Add);
        assert_eq!(kind_for_patch_line("-removed"), DiffLineKind::Remove);
    }

    #[test]
    fn paint_expands_tabs_to_multiple_of_four() {
        let row = super::DiffRow {
            kind: DiffLineKind::Add,
            text: "a\tb\tc",
            old_line: None,
            new_line: Some(1),
            word_ranges: &[],
        };
        let text = row_text(&super::paint(&row, 1, 30)[0]);
        // Gutter is 5 cells; "a" lands at column 5, tab pads to column 8.
        assert!(text.starts_with("1  + a  b"), "{text:?}");
    }

    #[test]
    fn paint_keeps_zwj_emoji_whole_at_narrow_widths() {
        let family = "👨‍👩‍👧‍👦";
        let body = format!("{family} {}", "x".repeat(40));
        let row = super::DiffRow {
            kind: DiffLineKind::Add,
            text: &body,
            old_line: None,
            new_line: Some(1),
            word_ranges: &[],
        };
        let lines = super::paint(&row, 1, 20);
        let joined: String = lines.iter().map(row_text).collect();
        assert!(
            joined.contains(family),
            "family sequence not split: {joined:?}"
        );
        for line in &lines {
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(row_text(line).as_str()),
                20,
                "padded and fitted: {:?}",
                row_text(line)
            );
        }
    }

    #[test]
    fn paint_normalizes_hostile_word_ranges() {
        let ranges: [std::ops::Range<usize>; 5] = [
            12..13,
            5..9,
            3..6,
            100..200,
            std::ops::Range { start: 8, end: 2 },
        ];
        let row = super::DiffRow {
            kind: DiffLineKind::Remove,
            text: "éclair drop done",
            old_line: Some(1),
            new_line: None,
            word_ranges: &ranges,
        };
        let lines = super::paint(&row, 1, 30);
        let highlighted: Vec<String> = lines[0]
            .spans
            .iter()
            .filter(|span| span.style.bg == Some(crate::theme::DIFF_REMOVED_WORD))
            .map(|span| span.content.to_string())
            .collect();
        assert!(
            highlighted.iter().any(|text| text.contains("lair d")),
            "overlapping ranges merge onto the changed word: {highlighted:?}"
        );
        // A range cutting a multibyte character snaps outward, never panics.
        let split_ranges: Vec<std::ops::Range<usize>> = std::iter::once(1..2).collect();
        let row = super::DiffRow {
            text: "éclair",
            word_ranges: &split_ranges,
            ..super::DiffRow {
                kind: DiffLineKind::Remove,
                text: "éclair",
                old_line: Some(1),
                new_line: None,
                word_ranges: &[],
            }
        };
        let lines = super::paint(&row, 1, 20);
        let highlighted: Vec<String> = lines[0]
            .spans
            .iter()
            .filter(|span| span.style.bg == Some(crate::theme::DIFF_REMOVED_WORD))
            .map(|span| span.content.to_string())
            .collect();
        assert!(
            highlighted.iter().any(|text| text.contains('é')),
            "boundary-snapped range covers the whole grapheme: {highlighted:?}"
        );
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

fn grapheme_width(grapheme: &str) -> usize {
    if grapheme == "\t" {
        return 0;
    }
    UnicodeWidthStr::width(grapheme)
}

fn display_width(text: &str) -> usize {
    let mut column = 0usize;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            column += 4 - (column % 4);
        } else {
            column += grapheme_width(grapheme);
        }
    }
    column
}

/// Grapheme-aware clip with an ellipsis: never splits a cluster (emoji
/// ZWJ sequence, combining sequence) and expands tabs toward the next
/// multiple-of-four column.
fn clip_grapheme(text: &str, cells: usize) -> String {
    if cells == 0 {
        return String::new();
    }
    let limit = cells.saturating_sub(1);
    let mut out = String::new();
    let mut width = 0usize;
    let mut omitted = false;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            let padding = 4 - (width % 4);
            if width + padding > limit {
                omitted = true;
                break;
            }
            out.push_str(&" ".repeat(padding));
            width += padding;
            continue;
        }
        let cells_used = grapheme_width(grapheme);
        if width + cells_used > limit {
            omitted = true;
            break;
        }
        out.push_str(grapheme);
        width += cells_used;
    }
    if omitted {
        out.push('…');
    }
    out
}

fn expand_tabs(text: &str, column: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut col = column;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            let padding = 4 - (col % 4);
            out.push_str(&" ".repeat(padding));
            col += padding;
        } else {
            out.push_str(grapheme);
            col += grapheme_width(grapheme);
        }
    }
    out
}

/// Clamps ranges to the text, snaps them outward to char boundaries,
/// sorts them and merges overlapping or adjacent ranges, so painting can
/// slice the text without ever panicking or walking backwards.
fn normalize_ranges(ranges: &[Range<usize>], text: &str) -> Vec<Range<usize>> {
    let len = text.len();
    let mut normalized: Vec<Range<usize>> = ranges
        .iter()
        .filter_map(|range| {
            let mut start = range.start.min(len);
            let mut end = range.end.min(len);
            while start > 0 && !text.is_char_boundary(start) {
                start -= 1;
            }
            while end < len && !text.is_char_boundary(end) {
                end += 1;
            }
            // A reversed range (end before start, possibly snapped
            // across a boundary) highlights nothing the server marked;
            // drop it instead of fabricating a range.
            if end > start && range.start <= range.end {
                Some(start..end)
            } else {
                None
            }
        })
        .collect();
    normalized.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(normalized.len());
    for range in normalized {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => {
                if range.end > last.end {
                    last.end = range.end;
                }
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// Cumulatively fits spans into `width` cells with grapheme-aware clips.
fn fit_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut fitted: Vec<Span<'static>> = Vec::with_capacity(spans.len());
    let mut used = 0usize;
    for span in spans {
        if used >= width {
            break;
        }
        let room = width - used;
        let cells = display_width(span.content.as_ref());
        if cells <= room {
            used += cells;
            fitted.push(span);
        } else {
            let clipped = clip_grapheme(span.content.as_ref(), room);
            fitted.push(Span::styled(clipped, span.style));
            break;
        }
    }
    fitted
}

/// Paints one diff row into one or more terminal rows of exactly `width`
/// cells. A numbered row's gutter is the right-aligned number, two spaces,
/// the marker and one space; an unnumbered row's gutter is two spaces, the
/// marker and one space. Continuations repeat the marker with a blank
/// number. Word ranges repaint their bytes on the word background, after
/// clamping, boundary-snapping, sorting and merging. Chunking is by
/// grapheme cluster; tabs expand to the next multiple-of-four column
/// counted from the painted line start.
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
    let avail = width.saturating_sub(gutter_width);
    let number = shown_number(row, gutter_digits);
    let ranges = normalize_ranges(row.word_ranges, row.text);
    // Split text into cell chunks by grapheme cluster, remembering the
    // byte range of each chunk so word highlights land on the right bytes.
    let mut chunks: Vec<Range<usize>> = Vec::new();
    let mut chunk_start = 0usize;
    let mut cells = 0usize;
    let mut column = gutter_width;
    for (offset, grapheme) in row.text.grapheme_indices(true) {
        let mut token_width = if grapheme == "\t" {
            4 - (column % 4)
        } else {
            grapheme_width(grapheme)
        };
        if cells > 0 && avail > 0 && cells + token_width > avail {
            chunks.push(chunk_start..offset);
            chunk_start = offset;
            cells = 0;
            column = gutter_width;
            token_width = if grapheme == "\t" {
                4 - (column % 4)
            } else {
                grapheme_width(grapheme)
            };
        }
        cells += token_width;
        column += token_width;
    }
    chunks.push(chunk_start..row.text.len());
    let mut out = Vec::new();
    for (index, byte_range) in chunks.iter().enumerate() {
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
        // Text with word highlights, slicing only on normalized ranges.
        let mut cursor = byte_range.start;
        let mut col = gutter_width;
        let emit = |spans: &mut Vec<Span<'static>>,
                    from: usize,
                    to: usize,
                    style: Style,
                    col: &mut usize| {
            if to > from {
                let expanded = expand_tabs(&row.text[from..to], *col);
                *col += display_width(&expanded);
                spans.push(Span::styled(expanded, style));
            }
        };
        for range in ranges
            .iter()
            .filter(|r| r.end > byte_range.start && r.start < byte_range.end)
        {
            let s = range.start.max(byte_range.start);
            let e = range.end.min(byte_range.end);
            if s > cursor {
                emit(&mut spans, cursor, s, text_style, &mut col);
            }
            if e > s {
                emit(&mut spans, s, e, text_style.patch(word_style), &mut col);
            }
            cursor = e;
        }
        if cursor < byte_range.end {
            emit(&mut spans, cursor, byte_range.end, text_style, &mut col);
        }
        let spans = fit_spans(spans, width);
        let used: usize = spans
            .iter()
            .map(|span| display_width(span.content.as_ref()))
            .sum();
        let mut spans = spans;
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
