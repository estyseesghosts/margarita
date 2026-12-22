//! Display width, clipping and sanitising of terminal text.

use ratatui::style::Style;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Display width of one extended grapheme cluster. A tab is handled by
/// callers, which know the current column.
pub(crate) fn grapheme_width(grapheme: &str) -> usize {
    if grapheme == "\t" {
        return 0;
    }
    UnicodeWidthStr::width(grapheme)
}

/// Display width of a whole string, expanding tabs to the next multiple
/// of four columns from column zero.
pub(crate) fn display_width(text: &str) -> usize {
    display_width_at(text, 0)
}

/// Like [`display_width`], but tab stops are measured from `start_column`,
/// matching where the text will actually be painted.
pub(super) fn display_width_at(text: &str, start_column: usize) -> usize {
    let mut column = start_column;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            column += 4 - (column % 4);
        } else {
            column += grapheme_width(grapheme);
        }
    }
    column - start_column
}

/// Wraps styled text at spaces into lines of at most `width` cells. Lines
/// after the first start with `indent` spaces. Past `max_lines` the text is
/// cut with an ellipsis. A word wider than a line is split between graphemes.
pub(crate) fn wrap_spans(
    spans: Vec<Span<'static>>,
    width: usize,
    indent: usize,
    max_lines: usize,
) -> Vec<Vec<Span<'static>>> {
    let total: usize = spans.iter().map(|span| display_width(&span.content)).sum();
    if total <= width || max_lines <= 1 || width < indent + 8 {
        return vec![fit_spans(spans, width)];
    }
    let cells: Vec<(String, Style)> = spans
        .iter()
        .flat_map(|span| {
            span.content
                .graphemes(true)
                .map(|grapheme| if grapheme == "\t" { " " } else { grapheme })
                .map(|grapheme| (grapheme.to_owned(), span.style))
        })
        .collect();
    let mut lines = Vec::new();
    let mut start = 0;
    while start < cells.len() {
        let lead = if lines.is_empty() { 0 } else { indent };
        let mut out = vec![Span::raw(" ".repeat(lead))];
        out.retain(|span| !span.content.is_empty());
        if lines.len() + 1 == max_lines {
            out.extend(join_cells(&cells[start..]));
            lines.push(fit_spans(out, width));
            return lines;
        }
        let mut end = start;
        let mut used = lead;
        // The last space with text before it: a leading gutter is no break.
        let mut space = None;
        let mut text_seen = false;
        while end < cells.len() {
            let grapheme = &cells[end].0;
            if grapheme == " " {
                if text_seen && (!lines.is_empty() || used > indent) {
                    space = Some(end);
                }
            } else {
                text_seen = true;
            }
            used += grapheme_width(grapheme);
            if used > width {
                break;
            }
            end += 1;
        }
        let (stop, next) = match space {
            _ if end == cells.len() => (end, end),
            Some(space) => (space, space + 1),
            None => {
                let end = end.max(start + 1);
                (end, end)
            }
        };
        out.extend(join_cells(&cells[start..stop]));
        lines.push(out);
        start = next;
    }
    lines
}

/// Graphemes joined back into one span per run of equal style.
fn join_cells(cells: &[(String, Style)]) -> Vec<Span<'static>> {
    cells
        .chunk_by(|left, right| left.1 == right.1)
        .map(|run| {
            let text: String = run.iter().map(|(text, _)| text.as_str()).collect();
            Span::styled(text, run[0].1)
        })
        .collect()
}

/// Fits spans cumulatively into `width` cells: each span is clipped to the
/// room left by the spans before it, and spans past the budget drop out.
/// The result never exceeds `width` unless a single span's first grapheme
/// cannot fit at all, in which case it clips to the ellipsis.
pub(crate) fn fit_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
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
            let clipped = clip(span.content.as_ref(), room);
            fitted.push(Span::styled(clipped, span.style));
            break;
        }
    }
    fitted
}

pub(super) fn clip(text: &str, cells: usize) -> String {
    if cells == 0 {
        return String::new();
    }
    let mut clipped = String::new();
    let mut width = 0usize;
    // Reserve one cell for the ellipsis so a clipped row never paints past
    // its allocated rectangle.
    let limit = cells.saturating_sub(1);
    let mut omitted = false;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            let padding = 4 - (width % 4);
            if width + padding > limit {
                omitted = true;
                break;
            }
            for _ in 0..padding {
                clipped.push(' ');
            }
            width += padding;
            continue;
        }
        let cells_used = grapheme_width(grapheme);
        if width + cells_used > limit {
            omitted = true;
            break;
        }
        clipped.push_str(grapheme);
        width += cells_used;
    }
    if omitted {
        clipped.push('…');
        // A grapheme wider than the limit in a one-cell budget yields just
        // the ellipsis, which always fits a nonzero budget.
    }
    clipped
}

pub(super) fn sanitize(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' => {
                // CRLF (and lone CR) is a line ending, not a control to
                // paint: normalize to '\n' here, before any downstream
                // lines() split could lose the pairing.
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                safe.push('\n');
            }
            '\n' | '\t' => safe.push(character),
            '\u{1b}' => {
                consume_escape_sequence(&mut chars);
                safe.push('␛');
            }
            '\u{7f}' => safe.push('␡'),
            character if character.is_control() => {
                let visible = char::from_u32(0x2400 + u32::from(character)).unwrap_or('�');
                safe.push(visible);
            }
            character if is_bidi_control(character) => {
                safe.push_str(&format!("[U+{:04X}]", u32::from(character)));
            }
            character => safe.push(character),
        }
    }
    safe
}

/// Consumes the rest of one ANSI escape sequence after the ESC, so the
/// whole sequence is replaced by a single visible marker and a parameter
/// byte can never leak into painted text as its own character.
pub(super) fn consume_escape_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    let Some(next) = chars.next() else {
        return;
    };
    match next {
        '[' => {
            // CSI: parameter/intermediate bytes until a final byte.
            for character in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&character) {
                    break;
                }
            }
        }
        ']' => {
            // OSC: until BEL, or ESC backslash (ST).
            let mut previous = '\0';
            for character in chars.by_ref() {
                if character == '\u{7}' || (previous == '\u{1b}' && character == '\\') {
                    break;
                }
                previous = character;
            }
        }
        _ => {
            // Character-set designations and other sequences: intermediate
            // bytes (0x20-0x2F) then one final byte (0x30-0x7E). A lone
            // final byte is consumed as the whole sequence.
            if ('\u{30}'..='\u{7e}').contains(&next) {
                return;
            }
            if ('\u{20}'..='\u{2f}').contains(&next) {
                for character in chars.by_ref() {
                    if ('\u{30}'..='\u{7e}').contains(&character) {
                        break;
                    }
                }
            }
        }
    }
}
pub(super) fn is_bidi_control(character: char) -> bool {
    matches!(
        character,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}
