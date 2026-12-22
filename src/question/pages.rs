//! Questions shown one at a time: a page for each and a review of them all.
//!
//! A single question has neither tabs nor a review.

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use harness_api::AnswerValue;
use harness_api::FormAnswer;
use harness_api::FormField;
use harness_api::FormOption;
use margarita_ui::theme;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use super::QuestionAction;
use crate::app::safe_text;
use crate::editor::composer_lines;
use crate::editor::Editor;

const TYPED_LABEL: &str = "Type your own answer";
const REVIEW_LABEL: &str = "Review";
/// Columns before the text of an answer or a question.
const INDENT: usize = 4;
/// Columns before an option's label: indent, focus marker, chosen marker.
const OPTION_INDENT: usize = 10;
const DESCRIPTION_INDENT: usize = 8;

/// One question and the answer chosen for it so far.
#[derive(Debug)]
struct Page {
    key: String,
    label: String,
    text: Option<String>,
    options: Vec<FormOption>,
    multiple: bool,
    /// Whether an answer may be typed.
    custom: bool,
    /// The focused row: an option, or the typed answer after the last one.
    cursor: usize,
    chosen: Vec<usize>,
    typed: Editor,
    typed_chosen: bool,
}

impl Page {
    fn new(field: &FormField) -> Self {
        let mut page = Self {
            key: field.key.clone(),
            label: format!(
                "{}{}",
                one_line(field.title.as_deref().unwrap_or(&field.key)),
                if field.required { " *" } else { "" }
            ),
            text: field.description.clone(),
            options: field.options.clone(),
            multiple: field.kind == "multiselect",
            custom: field.custom,
            cursor: 0,
            chosen: Vec::new(),
            typed: Editor::new(),
            typed_chosen: false,
        };
        match &field.default {
            Some(AnswerValue::Text(value)) => page.restore(std::slice::from_ref(value)),
            Some(AnswerValue::List(values)) => page.restore(values),
            _ => {}
        }
        page
    }

    /// Chooses `answers`: listed options by value, any other one as typed text.
    fn restore(&mut self, answers: &[String]) {
        for answer in answers {
            if let Some(index) = self
                .options
                .iter()
                .position(|option| &option.value == answer)
            {
                self.chosen.push(index);
            } else if self.custom && !answer.trim().is_empty() {
                self.typed = Editor::with_text(one_line(answer));
                self.typed_chosen = true;
            }
        }
    }

    fn row_count(&self) -> usize {
        self.options.len() + usize::from(self.custom)
    }

    fn on_typed_row(&self) -> bool {
        self.custom && self.cursor == self.options.len()
    }

    /// The chosen answers in the order they are listed, without repeats.
    fn answers(&self) -> Vec<String> {
        let mut answers: Vec<String> = self
            .options
            .iter()
            .enumerate()
            .filter(|(index, _)| self.chosen.contains(index))
            .map(|(_, option)| option.value.clone())
            .collect();
        let typed = self.typed.text().trim();
        if self.typed_chosen && !typed.is_empty() && !answers.iter().any(|answer| answer == typed) {
            answers.push(typed.to_owned());
        }
        answers
    }

    /// What the review shows: the labels of the chosen options and typed text.
    fn summary(&self) -> Option<String> {
        let answers: Vec<String> = self
            .answers()
            .iter()
            .map(|answer| {
                self.options
                    .iter()
                    .find(|option| &option.value == answer)
                    .map_or_else(|| one_line(answer), |option| one_line(&option.label))
            })
            .collect();
        (!answers.is_empty()).then(|| answers.join(", "))
    }

    fn focus(&mut self, forward: bool) -> bool {
        let rows = self.row_count();
        if rows < 2 {
            return false;
        }
        self.cursor = if forward {
            (self.cursor + 1) % rows
        } else {
            (self.cursor + rows - 1) % rows
        };
        true
    }

    /// Chooses the focused row. Returns whether there was an answer to choose.
    fn choose(&mut self) -> bool {
        if self.on_typed_row() {
            if self.typed.text().trim().is_empty() {
                return false;
            }
            self.typed_chosen = true;
            if !self.multiple {
                self.chosen.clear();
            }
        } else if self.cursor < self.options.len() {
            if !self.multiple {
                self.chosen.clear();
                self.typed_chosen = false;
            }
            if !self.chosen.contains(&self.cursor) {
                self.chosen.push(self.cursor);
            }
        } else {
            return false;
        }
        true
    }

    fn toggle(&mut self) -> bool {
        if self.multiple && self.chosen.contains(&self.cursor) {
            self.chosen.retain(|&index| index != self.cursor);
            return true;
        }
        self.choose()
    }

    /// Applies one edit to the typed answer. Text there is a chosen answer
    /// and an empty line is not.
    fn edit(&mut self, edit: impl FnOnce(&mut Editor) -> bool) -> bool {
        let before = self.typed.text().to_owned();
        if !edit(&mut self.typed) {
            return false;
        }
        if self.typed.text() != before {
            self.typed_chosen = !self.typed.text().trim().is_empty();
            if self.typed_chosen && !self.multiple {
                self.chosen.clear();
            }
        }
        true
    }

    fn lines(&self, body: &mut Body) {
        if let Some(text) = self.text.as_deref() {
            body.wrapped(text, INDENT, Style::default().fg(theme::DIM));
        }
        let style = Style::default().fg(theme::TEXT_STRONG);
        for (index, option) in self.options.iter().enumerate() {
            let start = body.lines.len();
            let marker = self.marker(self.cursor == index, self.chosen.contains(&index));
            body.hanging(&marker, &option.label, style);
            if let Some(description) = option.description.as_deref() {
                body.wrapped(
                    description,
                    DESCRIPTION_INDENT,
                    Style::default().fg(theme::DIM),
                );
            }
            if self.cursor == index {
                body.focus = Some((start, body.lines.len()));
            }
        }
        if self.custom {
            let start = body.lines.len();
            self.typed_lines(body, style);
            if self.on_typed_row() {
                body.focus = Some((start, body.lines.len()));
            }
        }
    }

    fn marker(&self, focused: bool, chosen: bool) -> String {
        let focus = if focused { ">" } else { " " };
        let chosen = match (self.multiple, chosen) {
            (true, true) => "[x]",
            (true, false) => "[ ]",
            (false, true) => "(x)",
            (false, false) => "( )",
        };
        format!("    {focus} {chosen} ")
    }

    fn typed_lines(&self, body: &mut Body, style: Style) {
        let focused = self.on_typed_row();
        let first = if self.options.is_empty() {
            " ".repeat(INDENT)
        } else {
            self.marker(focused, self.typed_chosen)
        };
        let caret = Span::styled("|", Style::default().fg(theme::WARNING));
        let text = self.typed.text();
        if text.is_empty() {
            let mut spans = vec![Span::styled(first, style)];
            if focused {
                spans.push(caret);
                spans.push(Span::styled(TYPED_LABEL, Style::default().fg(theme::DIM)));
            } else {
                spans.push(Span::styled(TYPED_LABEL, style));
            }
            body.lines.push(Line::from(spans));
            return;
        }
        // One column stays free for the caret.
        let width = body.width.saturating_sub(first.width() + 1);
        let layout = composer_lines(text, self.typed.cursor(), width);
        let rest = " ".repeat(first.width());
        for (row, line) in layout.lines.iter().enumerate() {
            let prefix = if row == 0 { &first } else { &rest };
            let mut spans = vec![Span::styled(prefix.clone(), style)];
            if focused && row == layout.cursor_row {
                let (before, after) = line.split_at(self.typed.cursor() - layout.row_starts[row]);
                spans.push(Span::styled(before.to_owned(), style));
                spans.push(caret.clone());
                spans.push(Span::styled(after.to_owned(), style));
            } else {
                spans.push(Span::styled(line.clone(), style));
            }
            body.lines.push(Line::from(spans));
        }
    }
}

/// The pages of one form and which of them is open.
#[derive(Debug)]
pub(super) struct QuestionPages {
    pages: Vec<Page>,
    /// The open page. With several questions, the one past the last is the
    /// review.
    open: usize,
    /// The first question the review shows.
    review_top: usize,
}

impl QuestionPages {
    /// Pages for `fields`, or `None` when some visible field is not a plain
    /// question with choices or a typed answer.
    pub(super) fn new(fields: &[FormField]) -> Option<Self> {
        let visible: Vec<&FormField> = fields.iter().filter(|field| !field.hidden).collect();
        let all_questions = visible.iter().all(|field| {
            matches!(field.kind.as_str(), "string" | "multiselect")
                && !field.multiline
                && field.when.is_empty()
                && (field.custom || !field.options.is_empty())
        });
        (all_questions && !visible.is_empty()).then(|| Self {
            pages: visible.into_iter().map(Page::new).collect(),
            open: 0,
            review_top: 0,
        })
    }

    /// Keeps the answers and the open page of `previous` where the question
    /// is still asked.
    pub(super) fn keep_answers(&mut self, previous: &Self) {
        for page in &mut self.pages {
            let Some(old) = previous.pages.iter().find(|old| old.key == page.key) else {
                continue;
            };
            page.chosen.clear();
            page.typed = Editor::new();
            page.typed_chosen = false;
            page.restore(&old.answers());
            if page.custom && !old.typed.text().is_empty() {
                page.typed = old.typed.clone();
            }
            page.cursor = old.cursor.min(page.row_count().saturating_sub(1));
        }
        self.open = match previous.pages.get(previous.open) {
            Some(old) => self
                .pages
                .iter()
                .position(|page| page.key == old.key)
                .unwrap_or(0),
            None => self.last(),
        };
    }

    /// The answers given so far. An unanswered question has no entry.
    pub(super) fn answer(&self) -> FormAnswer {
        self.pages
            .iter()
            .filter_map(|page| {
                let mut answers = page.answers();
                let value = if page.multiple {
                    (!answers.is_empty()).then_some(AnswerValue::List(answers))
                } else {
                    answers.pop().map(AnswerValue::Text)
                };
                Some((page.key.clone(), value?))
            })
            .collect()
    }

    fn several(&self) -> bool {
        self.pages.len() > 1
    }

    fn last(&self) -> usize {
        if self.several() {
            self.pages.len()
        } else {
            0
        }
    }

    fn turn(&mut self, forward: bool) -> bool {
        let next = if forward {
            (self.open + 1).min(self.last())
        } else {
            self.open.saturating_sub(1)
        };
        let moved = next != self.open;
        self.open = next;
        moved
    }

    /// Inserts typed or pasted text into the open question's typed answer.
    pub(super) fn insert_text(&mut self, text: &str) -> QuestionAction {
        let text = one_line(text);
        let Some(page) = self.pages.get_mut(self.open).filter(|page| page.custom) else {
            return QuestionAction::Ignored;
        };
        page.cursor = page.options.len();
        changed(page.edit(|typed| typed.insert(&text)))
    }

    /// Handles a key that is not one of the pop-up's submit, cancel or close
    /// keys.
    pub(super) fn handle_key(&mut self, event: KeyEvent) -> QuestionAction {
        match event.code {
            KeyCode::Tab => return changed(self.turn(true)),
            KeyCode::BackTab => return changed(self.turn(false)),
            // A held Enter must not run through the questions unread.
            KeyCode::Enter if event.kind != KeyEventKind::Press => return QuestionAction::Ignored,
            _ => {}
        }
        let several = self.several();
        let Some(page) = self.pages.get_mut(self.open) else {
            return self.review_key(event.code);
        };
        let typing = page.on_typed_row();
        match event.code {
            KeyCode::Up => changed(page.focus(false)),
            KeyCode::Down => changed(page.focus(true)),
            KeyCode::Enter if event.modifiers.is_empty() => {
                // Several choices are picked with space. Enter then accepts
                // them, and picks the focused one only when there are none.
                let accepted = (page.multiple && !page.answers().is_empty()) || page.choose();
                if !accepted {
                    QuestionAction::Ignored
                } else if several {
                    changed(self.turn(true))
                } else {
                    QuestionAction::SubmitRequested
                }
            }
            KeyCode::Char(' ') if !typing => changed(page.toggle()),
            KeyCode::Char(character)
                if typing
                    && !event
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_text(&character.to_string())
            }
            KeyCode::Backspace if typing => changed(page.edit(Editor::backspace)),
            KeyCode::Delete if typing => changed(page.edit(Editor::delete)),
            KeyCode::Left if typing => changed(page.edit(Editor::move_left)),
            KeyCode::Right if typing => changed(page.edit(Editor::move_right)),
            KeyCode::Home if typing => changed(page.edit(Editor::home)),
            KeyCode::End if typing => changed(page.edit(Editor::end)),
            KeyCode::Left => changed(self.turn(false)),
            KeyCode::Right => changed(self.turn(true)),
            _ => QuestionAction::Ignored,
        }
    }

    fn review_key(&mut self, code: KeyCode) -> QuestionAction {
        let top = match code {
            KeyCode::Enter => return QuestionAction::SubmitRequested,
            KeyCode::Left => return changed(self.turn(false)),
            KeyCode::Up => self.review_top.saturating_sub(1),
            KeyCode::Down => (self.review_top + 1).min(self.pages.len() - 1),
            _ => return QuestionAction::Ignored,
        };
        let moved = top != self.review_top;
        self.review_top = top;
        changed(moved)
    }

    /// The pop-up's body for `width` columns, and the line it starts from so
    /// that the focused row is among the `rows` visible ones.
    pub(super) fn lines(&self, width: usize, rows: usize) -> (Vec<Line<'static>>, usize) {
        let mut body = Body {
            width: width.max(1),
            lines: Vec::new(),
            focus: None,
        };
        if self.several() {
            body.lines.push(self.tabs(body.width));
            body.lines.push(Line::from(""));
        }
        if let Some(page) = self.pages.get(self.open) {
            if !self.several() {
                body.lines.push(Line::from(vec![
                    Span::styled("> ", open_style()),
                    Span::styled(page.label.clone(), open_style()),
                ]));
            }
            page.lines(&mut body);
        } else {
            self.review_lines(&mut body);
        }
        let scroll = body.focus.map_or(0, |(start, end)| {
            if self.open == self.pages.len() {
                start
            } else {
                end.saturating_sub(rows.max(1)).min(start)
            }
        });
        (body.lines, scroll)
    }

    fn review_lines(&self, body: &mut Body) {
        for (index, page) in self.pages.iter().enumerate() {
            if index == self.review_top && index > 0 {
                body.focus = Some((body.lines.len(), body.lines.len() + 1));
            }
            body.wrapped(&page.label, 2, Style::default().fg(theme::PERMISSION));
            match page.summary() {
                Some(answer) => {
                    body.wrapped(&answer, INDENT, Style::default().fg(theme::TEXT_STRONG));
                }
                None => body.wrapped("Not answered", INDENT, Style::default().fg(theme::DIM)),
            }
        }
    }

    /// The tab row. Tabs before the open one drop out when it would not fit.
    fn tabs(&self, width: usize) -> Line<'static> {
        const GAP: usize = 3;
        let labels: Vec<&str> = self
            .pages
            .iter()
            .map(|page| page.label.as_str())
            .chain([REVIEW_LABEL])
            .collect();
        let mut first = self.open;
        let mut used = 2 + labels[first].width();
        while first > 0 && used + GAP + labels[first - 1].width() <= width {
            first -= 1;
            used += GAP + labels[first].width();
        }
        let mut spans = vec![Span::raw("  ")];
        for (index, label) in labels.iter().enumerate().skip(first) {
            if index > first {
                spans.push(Span::raw(" ".repeat(GAP)));
            }
            let style = if index == self.open {
                open_style()
            } else {
                Style::default().fg(theme::PERMISSION)
            };
            spans.push(Span::styled((*label).to_owned(), style));
        }
        Line::from(spans)
    }

    /// The keys that apply to the open page.
    pub(super) fn hints(&self) -> Vec<String> {
        let mut hints: Vec<&str> = Vec::new();
        if let Some(page) = self.pages.get(self.open) {
            if page.row_count() > 1 {
                hints.push("↑/↓ to choose");
            }
            if page.multiple {
                hints.push("space to toggle");
            }
            if self.several() {
                hints.extend(["enter to select", "tab for next question"]);
            } else {
                hints.push("enter to answer");
            }
        } else {
            hints.extend(["enter to answer", "shift+tab to go back"]);
        }
        hints.extend(["ctrl+x to cancel", "esc to close"]);
        hints.into_iter().map(str::to_owned).collect()
    }
}

/// The lines of the pop-up as they are laid out.
struct Body {
    width: usize,
    lines: Vec<Line<'static>>,
    /// The lines that must stay in view.
    focus: Option<(usize, usize)>,
}

impl Body {
    fn wrapped(&mut self, text: &str, indent: usize, style: Style) {
        for line in wrap_words(text, self.width.saturating_sub(indent)) {
            self.lines.push(Line::from(Span::styled(
                format!("{}{line}", " ".repeat(indent)),
                style,
            )));
        }
    }

    /// `text` after `marker`, with later lines aligned to the first.
    fn hanging(&mut self, marker: &str, text: &str, style: Style) {
        let lines = wrap_words(text, self.width.saturating_sub(OPTION_INDENT));
        for (index, line) in lines.into_iter().enumerate() {
            let line = if index == 0 {
                format!("{marker}{line}")
            } else {
                format!("{}{line}", " ".repeat(OPTION_INDENT))
            };
            self.lines.push(Line::from(Span::styled(line, style)));
        }
    }
}

fn open_style() -> Style {
    Style::default()
        .fg(theme::SELECTION)
        .add_modifier(Modifier::BOLD)
}

const fn changed(changed: bool) -> QuestionAction {
    if changed {
        QuestionAction::Changed
    } else {
        QuestionAction::Ignored
    }
}

/// `text` as one line that is safe to print.
fn one_line(text: &str) -> String {
    safe_text(&text.replace("\r\n", " ").replace(['\n', '\r', '\t'], " "))
}

/// Breaks `text` between words into lines of at most `width` columns, and
/// inside a word only when it is longer than a whole line.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let paragraph = safe_text(&paragraph.replace('\t', " "));
        let mut line = String::new();
        for word in paragraph.split(' ') {
            if !line.is_empty() && line.width() + 1 + word.width() > width {
                lines.push(std::mem::take(&mut line));
            } else if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            if line.width() > width {
                let mut pieces = composer_lines(&line, 0, width).lines;
                line = pieces.pop().unwrap_or_default();
                lines.append(&mut pieces);
            }
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests;
