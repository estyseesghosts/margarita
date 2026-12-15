//! Project assistant Markdown into terminal styles while retaining raw history.

use std::ops::Range;

use pulldown_cmark::Event;

use pulldown_cmark::Options;

use pulldown_cmark::Parser;

use pulldown_cmark::Tag;

use pulldown_cmark::HeadingLevel;
use pulldown_cmark::TagEnd;
use ratatui::style::Modifier;
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct Markdown {
    pub text: String,
    pub styles: Vec<(Range<usize>, Style)>,
}

impl Markdown {
    fn append(&mut self, text: &str, style: Style) {
        let start = self.text.len();
        self.text.push_str(text);
        if self.text.len() > start && style != Style::default() {
            self.styles.push((start..self.text.len(), style));
        }
    }

    fn break_with(&mut self, newlines: usize) {
        if self.text.is_empty() {
            return;
        }
        let trailing = self
            .text
            .bytes()
            .rev()
            .take_while(|byte| *byte == b'\n')
            .count();
        for _ in trailing..newlines {
            self.text.push('\n');
        }
    }
}

/// One buffered table cell: raw text plus its inline style ranges,
/// relative to the cell text.
#[derive(Default)]
struct Cell {
    text: String,
    styles: Vec<(Range<usize>, Style)>,
}

impl Cell {
    fn append(&mut self, text: &str, style: Style) {
        let start = self.text.len();
        self.text.push_str(text);
        if self.text.len() > start && style != Style::default() {
            self.styles.push((start..self.text.len(), style));
        }
    }
}

fn inline_style(tag: &Tag<'_>) -> Option<Style> {
    let style = match tag {
        Tag::Heading { level, .. } => {
            if *level == HeadingLevel::H1 {
                Style::new().add_modifier(Modifier::BOLD | Modifier::ITALIC | Modifier::UNDERLINED)
            } else {
                Style::new().add_modifier(Modifier::BOLD)
            }
        }
        Tag::Strong | Tag::TableHead => Style::new().add_modifier(Modifier::BOLD),
        Tag::Emphasis | Tag::BlockQuote(_) => Style::new().add_modifier(Modifier::ITALIC),
        Tag::Link { .. } => Style::new().fg(margarita_ui::theme::SELECTION),
        Tag::CodeBlock(_) => code_style(),
        _ => return None,
    };
    Some(style)
}

fn code_style() -> Style {
    Style::new().fg(margarita_ui::theme::CODE)
}

#[cfg(test)]
thread_local! {
    /// Source bytes handed to Markdown rendering on this thread, so a
    /// test can assert per-delta work stays bounded instead of timing it.
    static RENDERED_SOURCE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_rendered_source_bytes() {
    RENDERED_SOURCE_BYTES.with(|counter| counter.set(0));
}

#[cfg(test)]
pub(super) fn rendered_source_bytes() -> usize {
    RENDERED_SOURCE_BYTES.with(std::cell::Cell::get)
}

pub(super) fn render(source: &str, width: usize) -> Markdown {
    #[cfg(test)]
    RENDERED_SOURCE_BYTES.with(|counter| counter.set(counter.get() + source.len()));
    let parser = Parser::new_ext(source, Options::ENABLE_TABLES);
    let mut output = Markdown::default();
    let mut states = Vec::new();
    let mut lists = Vec::new();
    let mut style = Style::default();
    // Tables are buffered and laid out once at TagEnd::Table: emitting ` │ `
    // into the prose stream lets the word wrapper scramble whole columns.
    let mut table: Option<Vec<Vec<Cell>>> = None;
    let mut quote_depth = 0usize;
    for event in parser {
        match event {
            Event::Start(tag) => {
                states.push(style);
                if let Some(patch) = inline_style(&tag) {
                    style = style.patch(patch);
                }
                match tag {
                    Tag::Table(_) => {
                        output.break_with(2);
                        table = Some(Vec::new());
                    }
                    Tag::Heading { .. } | Tag::CodeBlock(_) => output.break_with(2),
                    Tag::BlockQuote(_) => {
                        quote_depth += 1;
                        output.break_with(2);
                        output.append("│ ", Style::new().fg(margarita_ui::theme::DIM));
                    }
                    Tag::Paragraph => {
                        // Paragraphs inside a quote top the current line up
                        // to one gutter per quote depth: the first paragraph
                        // already carries the outer gutter from the quote
                        // start, later paragraphs re-earn the whole set, and
                        // a nested quote adds its own gutter on top.
                        if quote_depth > 0 && table.is_none() {
                            let line_start = output.text.rfind('\n').map_or(0, |index| index + 1);
                            let mut existing = 0usize;
                            let mut rest = &output.text[line_start..];
                            while let Some(after) = rest.strip_prefix("│ ") {
                                existing += 1;
                                rest = after;
                            }
                            let missing = quote_depth.saturating_sub(existing);
                            if missing > 0 && rest.is_empty() {
                                output.append(
                                    &"│ ".repeat(missing),
                                    Style::new().fg(margarita_ui::theme::DIM),
                                );
                            }
                        }
                    }
                    Tag::List(start) => lists.push(start),
                    Tag::Item => {
                        output.break_with(1);
                        output.append(&"  ".repeat(lists.len().saturating_sub(1)), style);
                        if let Some(Some(number)) = lists.last_mut() {
                            output.append(&format!("{number}. "), style);
                            *number = number.saturating_add(1);
                        } else {
                            output.append("- ", style);
                        }
                    }
                    Tag::TableRow | Tag::TableHead => {
                        if let Some(rows) = &mut table {
                            rows.push(Vec::new());
                        }
                    }
                    Tag::TableCell => {
                        if let Some(rows) = &mut table {
                            if let Some(row) = rows.last_mut() {
                                row.push(Cell::default());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(tag) => {
                if matches!(tag, TagEnd::Table) {
                    if let Some(rows) = table.take() {
                        append_table(&mut output, &rows, width);
                    }
                }
                // pulldown-cmark pairs Start/End events, so an unmatched
                // End means the stack is already empty: reset loudly in
                // debug instead of silently swallowing the imbalance.
                match states.pop() {
                    Some(popped) => style = popped,
                    None => {
                        debug_assert!(false, "unbalanced Markdown end event: {tag:?}");
                        style = Style::default();
                    }
                }
                match tag {
                    TagEnd::Paragraph if !lists.is_empty() => output.break_with(1),
                    TagEnd::Item => output.break_with(1),
                    TagEnd::TableRow | TagEnd::TableHead | TagEnd::Table => {}
                    TagEnd::BlockQuote(_) => {
                        quote_depth = quote_depth.saturating_sub(1);
                        output.break_with(2);
                    }
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock => {
                        output.break_with(2)
                    }
                    TagEnd::List(_) => {
                        lists.pop();
                        output.break_with(if lists.is_empty() { 2 } else { 1 });
                    }
                    _ => {}
                }
            }
            Event::Text(text) if table.is_some() => {
                if let Some(rows) = &mut table {
                    if let Some(cell) = rows.last_mut().and_then(|row| row.last_mut()) {
                        cell.append(&text, style);
                    }
                }
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                output.append(&text, style)
            }
            Event::Code(text) if table.is_some() => {
                if let Some(rows) = &mut table {
                    if let Some(cell) = rows.last_mut().and_then(|row| row.last_mut()) {
                        cell.append(
                            &text,
                            style.patch(Style::new().fg(margarita_ui::theme::PERMISSION)),
                        );
                    }
                }
            }
            Event::Code(text) => output.append(
                &text,
                style.patch(Style::new().fg(margarita_ui::theme::PERMISSION)),
            ),
            Event::SoftBreak => {
                if table.is_none() {
                    output.append(" ", style);
                }
            }
            Event::HardBreak => {
                output.text.push('\n');
                if quote_depth > 0 && table.is_none() {
                    output.append(
                        &"│ ".repeat(quote_depth),
                        Style::new().fg(margarita_ui::theme::DIM),
                    );
                }
            }
            Event::Rule => {
                output.break_with(2);
                output.append("───", Style::new().fg(margarita_ui::theme::DIM));
                output.break_with(2);
            }
            _ => {}
        }
    }
    debug_assert!(
        states.is_empty(),
        "Markdown style stack unbalanced at end of render: {} open",
        states.len()
    );
    output
        .text
        .truncate(output.text.trim_end_matches('\n').len());
    output
}

/// Lays a buffered table out in display cells. Column widths are measured from
/// the actual cell text and shrunk to the available width; every emitted row
/// fits on one physical line, so the prose wrapper cannot break columns apart.
/// Tables wider than six columns show the first five plus an ellipsis
/// indicator column instead of silently dropping the rest. Cell inline
/// styles survive clipping wherever a grapheme carries one.
fn append_table(output: &mut Markdown, rows: &[Vec<Cell>], width: usize) {
    if rows.is_empty() {
        return;
    }
    let actual_columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if actual_columns == 0 {
        return;
    }
    let truncated = actual_columns > 6;
    let mut columns = if truncated { 6 } else { actual_columns };
    let mut real_columns = if truncated { 5 } else { actual_columns };
    // A row needs at least one cell per column plus its padding and
    // borders (4*columns+1 cells). Drop trailing columns until that
    // minimum fits; the shave loop below cannot go below one cell.
    while columns > 1 && columns * 4 + 1 > width {
        columns -= 1;
        real_columns = real_columns.saturating_sub(1).max(1);
    }
    // One leading and trailing border plus a space on each side of a cell.
    let budget = width.saturating_sub(columns * 3 + 1);
    let mut widths = vec![1usize; columns];
    for row in rows {
        for (index, cell) in row.iter().take(real_columns).enumerate() {
            widths[index] = widths[index].max(super::display_width(&cell.text));
        }
    }
    let mut total = widths.iter().sum::<usize>();
    if total > budget {
        for column in &mut widths {
            *column = (*column * budget / total.max(1)).max(1);
        }
        total = widths.iter().sum();
        // The per-column floor of 1 can still overshoot a tiny budget;
        // shave the widest columns until the row fits its rectangle.
        while total > budget {
            let widest = widths
                .iter()
                .enumerate()
                .filter(|(_, column)| **column > 1)
                .max_by_key(|(_, column)| **column)
                .map(|(index, _)| index);
            let Some(index) = widest else { break };
            widths[index] -= 1;
            total -= 1;
        }
    }
    for (row_index, row) in rows.iter().enumerate() {
        let line_start = output.text.len();
        let styles_before = output.styles.len();
        let mut line = String::from("│");
        for (index, column_width) in widths.iter().enumerate().take(columns) {
            line.push(' ');
            let (cell_text, cell_styles) = if truncated && index == columns - 1 {
                ("…".to_owned(), Vec::new())
            } else {
                match row.get(index) {
                    Some(cell) => clip_cell_styled(&cell.text, &cell.styles, *column_width),
                    None => clip_cell_styled("", &[], *column_width),
                }
            };
            let cell_offset = line_start + line.len();
            line.push_str(&cell_text);
            for (range, style) in cell_styles {
                output.styles.push((
                    (cell_offset + range.start)..(cell_offset + range.end),
                    style,
                ));
            }
            line.push(' ');
            line.push('│');
        }
        // Last resort for widths below one column's minimum: clip the
        // emitted row to the width so no row ever overflows.
        let line = clip_line_to_width(line, width, line_start, output, styles_before);
        let start = output.text.len();
        output.text.push_str(&line);
        output.text.push('\n');
        if row_index == 0 {
            output.styles.push((
                start..start + line.len(),
                Style::new().add_modifier(Modifier::BOLD),
            ));
        }
    }
}

/// Clips an emitted table row to `width` cells by grapheme cluster and
/// trims any cell styles recorded for the dropped tail.
fn clip_line_to_width(
    line: String,
    width: usize,
    line_start: usize,
    output: &mut Markdown,
    styles_before: usize,
) -> String {
    if super::display_width(&line) <= width {
        return line;
    }
    let mut used = 0usize;
    let mut cut = line.len();
    for (offset, grapheme) in line.grapheme_indices(true) {
        let grapheme_width = super::grapheme_width(grapheme);
        if used + grapheme_width > width {
            cut = offset;
            break;
        }
        used += grapheme_width;
    }
    let limit = line_start + cut;
    for style in &mut output.styles[styles_before..] {
        style.0.start = style.0.start.min(limit);
        style.0.end = style.0.end.min(limit);
    }
    line[..cut].to_owned()
}

/// Clips one cell to `cells` display cells by grapheme cluster, expanding
/// tabs and carrying the composed inline style of each surviving grapheme
/// onto the clipped text. The result is padded to exactly `cells` cells
/// when the budget allows.
fn clip_cell_styled(
    text: &str,
    styles: &[(Range<usize>, Style)],
    cells: usize,
) -> (String, Vec<(Range<usize>, Style)>) {
    if cells == 0 {
        return (String::new(), Vec::new());
    }
    let fits = super::display_width(text) <= cells;
    let limit = if fits { cells } else { cells.saturating_sub(1) };
    let mut out = String::new();
    let mut segments: Vec<(Range<usize>, Style)> = Vec::new();
    let mut column = 0usize;
    let mut omitted = false;
    let push_segment =
        |segments: &mut Vec<(Range<usize>, Style)>, out_len: usize, from: usize, style: Style| {
            if out_len > from {
                match segments.last_mut() {
                    Some((range, last_style)) if range.end == from && *last_style == style => {
                        range.end = out_len;
                    }
                    _ => segments.push((from..out_len, style)),
                }
            }
        };
    for (offset, grapheme) in text.grapheme_indices(true) {
        let token_width = if grapheme == "\t" {
            4 - (column % 4)
        } else {
            super::grapheme_width(grapheme)
        };
        if column + token_width > limit {
            omitted = true;
            break;
        }
        let mut style = Style::default();
        for (range, range_style) in styles {
            if range.contains(&offset) {
                style = style.patch(*range_style);
            }
        }
        let segment_start = out.len();
        if grapheme == "\t" {
            out.push_str(&" ".repeat(token_width));
        } else {
            out.push_str(grapheme);
        }
        column += token_width;
        push_segment(&mut segments, out.len(), segment_start, style);
    }
    if omitted {
        let segment_start = out.len();
        out.push('…');
        push_segment(&mut segments, out.len(), segment_start, Style::default());
    }
    let used = super::display_width(&out);
    if used < cells {
        out.push_str(&" ".repeat(cells - used));
    }
    (out, segments)
}
#[cfg(test)]
mod tests {
    use unicode_width::UnicodeWidthStr;

    use super::*;

    #[test]
    fn formats_late_markup_and_keeps_code_literal() {
        let source = format!("{} **bold**\n\n```rs\n**literal**\n```", "x".repeat(640));
        let rendered = render(&source, 80);
        assert!(rendered.text.contains(" bold\n\n**literal**"));
        assert!(rendered.styles.iter().any(|(range, style)| {
            rendered.text.get(range.clone()) == Some("bold")
                && style.add_modifier.contains(Modifier::BOLD)
        }));
    }

    #[test]
    fn loose_lists_keep_their_markers() {
        assert_eq!(render("2. one\n\n3. two", 80).text, "2. one\n3. two");
    }

    #[test]
    fn tables_stay_aligned_and_within_the_available_width() {
        let source = "| name | value |\n| --- | --- |\n| alpha | 1 |\n| beta | 2 |";
        let rendered = render(source, 40);
        let lines = rendered.text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines.len(),
            3,
            "header and both data rows survive: {:?}",
            lines
        );
        for line in &lines {
            assert!(line.width() <= 40, "row fits its rectangle: {line:?}");
            assert!(
                line.starts_with('│') && line.ends_with('│'),
                "borders align: {line:?}"
            );
        }
        assert!(rendered.text.contains("alpha"));
        assert!(rendered.text.contains("beta"));
    }

    #[test]
    fn narrow_tables_clip_cells_without_overflowing() {
        let source = "| name | value |\n| --- | --- |\n| a very long cell | another long value |";
        let rendered = render(source, 14);
        for line in rendered.text.lines() {
            assert!(
                line.width() <= 14,
                "clipped row stays in 14 cells: {line:?}"
            );
        }
        assert!(rendered.text.contains('…'), "clipping is visible");
    }
    fn style_of(rendered: &Markdown, needle: &str) -> Option<Style> {
        let start = rendered.text.find(needle)?;
        rendered
            .styles
            .iter()
            .find(|(range, _)| range.contains(&start))
            .map(|(_, style)| *style)
    }

    #[test]
    fn tilde_is_plain_text_without_strikethrough() {
        let rendered = render("wait ~5 minutes please", 80);
        assert!(rendered.text.contains("~5 minutes"), "{}", rendered.text);
        let style = style_of(&rendered, "~5").unwrap_or_default();
        assert!(!style.add_modifier.contains(Modifier::CROSSED_OUT));
    }

    #[test]
    fn links_use_selection_colour_without_underline() {
        let rendered = render("[docs](https://example.invalid)", 80);
        assert_eq!(
            style_of(&rendered, "docs"),
            Some(Style::new().fg(margarita_ui::theme::SELECTION))
        );
        let style = style_of(&rendered, "docs").expect("link style");
        assert!(!style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn inline_code_uses_permission_colour_fenced_uses_code() {
        let rendered = render("run `make it`\n\n```\nblock\n```", 80);
        assert_eq!(
            style_of(&rendered, "make it"),
            Some(Style::new().fg(margarita_ui::theme::PERMISSION))
        );
        assert_eq!(
            style_of(&rendered, "block"),
            Some(Style::new().fg(margarita_ui::theme::CODE))
        );
    }

    #[test]
    fn heading_levels_carry_the_reference_modifiers() {
        let rendered = render("# Top\n\n## Second", 80);
        let h1 = style_of(&rendered, "Top").expect("h1 style");
        assert!(h1.add_modifier.contains(Modifier::BOLD));
        assert!(h1.add_modifier.contains(Modifier::ITALIC));
        assert!(h1.add_modifier.contains(Modifier::UNDERLINED));
        let h2 = style_of(&rendered, "Second").expect("h2 style");
        assert!(h2.add_modifier.contains(Modifier::BOLD));
        assert!(!h2.add_modifier.contains(Modifier::ITALIC));
        assert!(!h2.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn blockquote_marks_dim_and_keeps_italic_text() {
        let rendered = render("> quoted words", 80);
        assert!(
            rendered.text.contains("│ quoted words"),
            "{}",
            rendered.text
        );
        assert_eq!(
            style_of(&rendered, "│ "),
            Some(Style::new().fg(margarita_ui::theme::DIM))
        );
        let text = style_of(&rendered, "quoted").expect("quote text style");
        assert!(text.add_modifier.contains(Modifier::ITALIC));
    }

    #[test]
    fn horizontal_rule_is_dim_dashes() {
        let rendered = render("above\n\n---\n\nbelow", 80);
        assert!(rendered.text.contains("───"), "{}", rendered.text);
        assert_eq!(
            style_of(&rendered, "───"),
            Some(Style::new().fg(margarita_ui::theme::DIM))
        );
    }
    #[test]
    fn tables_wider_than_six_columns_show_an_ellipsis_indicator() {
        let source = "| a | b | c | d | e | f | g |\n|---|---|---|---|---|---|---|\n| 1 | 2 | 3 | 4 | 5 | 6 | 7 |";
        let rendered = render(source, 60);
        assert!(
            rendered.text.contains('…'),
            "indicator present: {}",
            rendered.text
        );
        assert!(
            rendered.text.contains("│ 1 │") || rendered.text.contains("1"),
            "early columns survive: {}",
            rendered.text
        );
        for line in rendered.text.lines() {
            assert!(line.width() <= 60, "row fits: {line:?}");
        }
    }

    #[test]
    fn table_cells_keep_inline_styles() {
        let source = "| name |\n| --- |\n| **boldcell** |";
        let rendered = render(source, 40);
        let style = style_of(&rendered, "boldcell").expect("cell text styled");
        assert!(
            style.add_modifier.contains(Modifier::BOLD),
            "bold survives the table layout: {style:?}"
        );
    }

    #[test]
    fn nested_blockquote_paragraphs_reearn_the_gutter() {
        let rendered = render("> outer words\n\n> > deep words", 80);
        assert!(
            rendered.text.contains("│ │ deep words"),
            "nested gutter painted: {}",
            rendered.text
        );
    }

    #[test]
    fn six_column_tables_fit_their_rectangle_at_narrow_widths() {
        let source =
            "| a | b | c | d | e | f |\n|---|---|---|---|---|---|\n| 1 | 2 | 3 | 4 | 5 | 6 |";
        for width in [18usize, 20, 25, 13, 8] {
            let rendered = render(source, width);
            for line in rendered.text.lines() {
                assert!(line.width() <= width, "width {width} row fits: {line:?}");
            }
        }
    }

    #[test]
    fn emoji_table_cells_clip_by_grapheme() {
        let family = "👨‍👩‍👧‍👦";
        let source = format!("| name | value |\n| --- | --- |\n| {family}{family}{family} | x |");
        let rendered = render(&source, 24);
        for line in rendered.text.lines() {
            assert!(line.width() <= 24, "row fits its rectangle: {line:?}");
        }
        // Every man-glyph occurrence must be the head of a whole ZWJ
        // sequence, and clipping must leave evidence behind: either a
        // surviving whole cluster or the ellipsis that replaced one.
        assert!(
            rendered
                .text
                .match_indices('👨')
                .all(|(index, _)| { rendered.text[index..].starts_with(family) }),
            "zwj sequence never split: {}",
            rendered.text
        );
        assert!(
            rendered.text.contains(family) || rendered.text.contains('\u{2026}'),
            "a whole cluster or the clipping ellipsis survives: {}",
            rendered.text
        );
    }
}
