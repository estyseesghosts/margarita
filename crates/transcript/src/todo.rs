//! Typed checklist rows for a todo tool's child.
//!
//! A todo call carries its whole list as typed input, and the projection
//! keeps that list on the child (`ToolChild.todos`). The list paints as
//! checklist rows under the call's title instead of a generic body preview.
//! The mark vocabulary follows the plan overlay in `src/plan.rs`: `[x]`
//! done, `[ ]` open, `[~]` in progress, `[-]` cancelled, `[?]` unknown. A
//! status this build does not name keeps the harness's own word in the mark
//! slot, never rounded to pending or completed.

use projection::TodoItem;
use projection::TodoStatus;
use ratatui::style::Style;
use ratatui::text::Span;

use super::LayoutLine;
use margarita_ui::theme;

/// Paints one todo list as checklist rows, one per item.
///
/// An empty list is a real answer and paints the plan overlay's empty
/// state, `none yet`. A missing list never reaches here: the caller only
/// paints a child that carries one.
pub(super) fn todo_checklist(lines: &mut Vec<LayoutLine>, width: usize, todos: &[TodoItem]) {
    if todos.is_empty() {
        lines.push(LayoutLine {
            spans: vec![Span::styled(
                "  none yet".to_owned(),
                Style::default().fg(theme::DIM),
            )],
            start: lines.len(),
            hit: None,
            live: None,
        });
        return;
    }
    for item in todos {
        let (mark, style) = mark_style(&item.status);
        // The harness's text and status words are untrusted: strip control
        // characters, then fit each part to the row instead of painting
        // past its width.
        let marker = super::clip(&format!("  [{mark}] "), width);
        let room = width.saturating_sub(super::display_width(&marker));
        let shown = super::clip(&super::sanitize(&item.text), room);
        lines.push(LayoutLine {
            spans: vec![
                Span::styled(marker, style),
                Span::styled(shown, Style::default()),
            ],
            start: lines.len(),
            hit: None,
            live: None,
        });
    }
}

/// The mark and style for one status, in the plan overlay's vocabulary. An
/// unnamed status keeps the harness's own word as the mark.
fn mark_style(status: &TodoStatus) -> (String, Style) {
    match status {
        TodoStatus::Completed => ("x".to_owned(), Style::default().fg(theme::SUCCESS)),
        TodoStatus::Pending => (" ".to_owned(), Style::default()),
        TodoStatus::InProgress => ("~".to_owned(), Style::default()),
        TodoStatus::Cancelled => ("-".to_owned(), Style::default().fg(theme::WARNING)),
        TodoStatus::Unknown(Some(name)) => (super::sanitize(name), Style::default().fg(theme::DIM)),
        TodoStatus::Unknown(None) => ("?".to_owned(), Style::default().fg(theme::DIM)),
    }
}

#[cfg(test)]
mod tests {
    use projection::TodoItem;
    use projection::TodoStatus;

    use margarita_ui::theme;

    use super::todo_checklist;
    use super::LayoutLine;
    use crate::display_width;

    fn item(text: &str, status: TodoStatus) -> TodoItem {
        TodoItem {
            text: text.to_owned(),
            status,
        }
    }

    /// The painted rows as text: every span of a row joined.
    fn rendered(lines: &[LayoutLine]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn mixed_statuses_keep_the_plan_marks_and_never_guess_a_word() {
        let todos = vec![
            item("write the parser", TodoStatus::Completed),
            item("wire the REPL", TodoStatus::Pending),
            item("run the suite", TodoStatus::InProgress),
            item("drop the scratch branch", TodoStatus::Cancelled),
            item("name the release", TodoStatus::Unknown(None)),
            item(
                "ship the docs",
                TodoStatus::Unknown(Some("shipped".to_owned())),
            ),
        ];
        let mut lines = Vec::new();
        todo_checklist(&mut lines, 80, &todos);
        assert_eq!(
            rendered(&lines),
            [
                "  [x] write the parser",
                "  [ ] wire the REPL",
                "  [~] run the suite",
                "  [-] drop the scratch branch",
                "  [?] name the release",
                "  [shipped] ship the docs",
            ]
        );
        // The mark's colour follows the status vocabulary: done green,
        // open plain, cancelled warning, unknown dim.
        assert_eq!(lines[0].spans[0].style.fg, Some(theme::SUCCESS));
        assert_eq!(lines[1].spans[0].style.fg, None);
        assert_eq!(lines[2].spans[0].style.fg, None);
        assert_eq!(lines[3].spans[0].style.fg, Some(theme::WARNING));
        assert_eq!(lines[4].spans[0].style.fg, Some(theme::DIM));
        assert_eq!(lines[5].spans[0].style.fg, Some(theme::DIM));
    }

    #[test]
    fn an_empty_list_is_a_real_answer_and_paints_the_empty_state() {
        let mut lines = Vec::new();
        todo_checklist(&mut lines, 80, &[]);
        assert_eq!(rendered(&lines), ["  none yet"]);
        assert_eq!(lines[0].spans[0].style.fg, Some(theme::DIM));
    }

    #[test]
    fn a_long_list_keeps_every_row_and_clips_its_text_honestly() {
        let todos: Vec<TodoItem> = (0..40)
            .map(|index| {
                item(
                    &format!("task {:02} {}", index, "long ".repeat(20)),
                    if index % 2 == 0 {
                        TodoStatus::Completed
                    } else {
                        TodoStatus::Pending
                    },
                )
            })
            .collect();
        let mut lines = Vec::new();
        todo_checklist(&mut lines, 40, &todos);
        assert_eq!(lines.len(), 40, "no item drops out of a long list");
        for line in &lines {
            let width: usize = line
                .spans
                .iter()
                .map(|span| display_width(span.content.as_ref()))
                .sum();
            assert!(width <= 40, "row fits the width: {width}");
        }
        // A clipped row ends with the ellipsis instead of a silent cut.
        assert!(lines[0]
            .spans
            .last()
            .expect("text span")
            .content
            .ends_with('…'));
    }
}
