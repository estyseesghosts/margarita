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
use unicode_width::UnicodeWidthChar;
use unicode_width::UnicodeWidthStr;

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
        Tag::Link { .. } => Style::new().fg(crate::theme::SELECTION),
        Tag::CodeBlock(_) => code_style(),
        _ => return None,
    };
    Some(style)
}

fn code_style() -> Style {
    Style::new().fg(crate::theme::CODE)
}

pub(super) fn render(source: &str, width: usize) -> Markdown {
    let parser = Parser::new_ext(source, Options::ENABLE_TABLES);
    let mut output = Markdown::default();
    let mut states = Vec::new();
    let mut lists = Vec::new();
    let mut style = Style::default();
    // Tables are buffered and laid out once at TagEnd::Table: emitting ` │ `
    // into the prose stream lets the word wrapper scramble whole columns.
    let mut table: Option<Vec<Vec<String>>> = None;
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
                        output.break_with(2);
                        output.append("│ ", Style::new().fg(crate::theme::DIM));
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
                                row.push(String::new());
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
                style = states.pop().unwrap_or_default();
                match tag {
                    TagEnd::Paragraph if !lists.is_empty() => output.break_with(1),
                    TagEnd::Item => output.break_with(1),
                    TagEnd::TableRow | TagEnd::TableHead | TagEnd::Table => {}
                    TagEnd::Paragraph
                    | TagEnd::Heading(_)
                    | TagEnd::BlockQuote(_)
                    | TagEnd::CodeBlock => output.break_with(2),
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
                        cell.push_str(&text);
                    }
                }
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                output.append(&text, style)
            }
            Event::Code(text) if table.is_some() => {
                if let Some(rows) = &mut table {
                    if let Some(cell) = rows.last_mut().and_then(|row| row.last_mut()) {
                        cell.push_str(&text);
                    }
                }
            }
            Event::Code(text) => output.append(
                &text,
                style.patch(Style::new().fg(crate::theme::PERMISSION)),
            ),
            Event::SoftBreak => {
                if table.is_none() {
                    output.append(" ", style);
                }
            }
            Event::HardBreak => output.text.push('\n'),
            Event::Rule => {
                output.break_with(2);
                output.append("───", Style::new().fg(crate::theme::DIM));
                output.break_with(2);
            }
            _ => {}
        }
    }
    output
        .text
        .truncate(output.text.trim_end_matches('\n').len());
    output
}

/// Lays a buffered table out in display cells. Column widths are measured from
/// the actual cell text and shrunk to the available width; every emitted row
/// fits on one physical line, so the prose wrapper cannot break columns apart.
fn append_table(output: &mut Markdown, rows: &[Vec<String>], width: usize) {
    if rows.is_empty() {
        return;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0).min(6);
    if columns == 0 {
        return;
    }
    // One leading and trailing border plus a space on each side of a cell.
    let budget = width.saturating_sub(columns * 3 + 1).max(1);
    let mut widths = vec![1usize; columns];
    for row in rows {
        for (index, cell) in row.iter().take(columns).enumerate() {
            widths[index] = widths[index].max(cell.width());
        }
    }
    let total = widths.iter().sum::<usize>();
    if total > budget {
        for column in &mut widths {
            *column = (*column * budget / total).max(1);
        }
    }
    for (row_index, row) in rows.iter().enumerate() {
        let mut line = String::from("│");
        for (index, column_width) in widths.iter().enumerate().take(columns) {
            let cell = row.get(index).map_or("", String::as_str);
            line.push(' ');
            line.push_str(&clip_cell(cell, *column_width));
            line.push(' ');
            line.push('│');
        }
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

fn clip_cell(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        let mut out = text.to_owned();
        out.push_str(&" ".repeat(cells.saturating_sub(text.width())));
        return out;
    }
    let mut out = String::new();
    let mut used = 0;
    let limit = cells.saturating_sub(1);
    for character in text.chars() {
        let width = character.width().unwrap_or(0);
        if used + width > limit {
            break;
        }
        out.push(character);
        used += width;
    }
    out.push('…');
    out.push_str(&" ".repeat(cells.saturating_sub(out.width())));
    out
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
            Some(Style::new().fg(crate::theme::SELECTION))
        );
        let style = style_of(&rendered, "docs").expect("link style");
        assert!(!style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn inline_code_uses_permission_colour_fenced_uses_code() {
        let rendered = render("run `make it`\n\n```\nblock\n```", 80);
        assert_eq!(
            style_of(&rendered, "make it"),
            Some(Style::new().fg(crate::theme::PERMISSION))
        );
        assert_eq!(
            style_of(&rendered, "block"),
            Some(Style::new().fg(crate::theme::CODE))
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
            Some(Style::new().fg(crate::theme::DIM))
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
            Some(Style::new().fg(crate::theme::DIM))
        );
    }
}
