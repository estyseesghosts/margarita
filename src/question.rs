//! Typed presentation state for one captured server form.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use crossterm::event::KeyCode;

use crossterm::event::KeyEvent;

use crossterm::event::KeyModifiers;
use harness_api::AnswerValue;
use harness_api::FormAnswer;
use harness_api::FormField;
use harness_api::FormInfo;
use identity::SessionKey;
use interactions::FormEditorState;
use interactions::FormKey;
use interactions::FormValue;
use interactions::InteractionError;
use interactions::LocationFormKey;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use runtime::FormView;
use runtime::LocationFormView;

use crate::editor::Editor;

mod pages;

use pages::QuestionPages;

/// Result of handling one key in the focused question view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QuestionAction {
    /// The key did not apply in the current field or focus context.
    Ignored,
    /// Local answer or focus state changed and the view should redraw.
    Changed,
    /// The user explicitly requested submission. The caller must validate and dispatch.
    SubmitRequested,
    /// The user asked the server to cancel this request.
    CancelRequested,
    /// The user requested to dismiss this view without answering the form.
    DismissRequested,
}

/// Error while converting the current form input into a validated answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum QuestionError {
    /// The shared form schema validator rejected the answer.
    Interaction(InteractionError),
    /// A numeric field contains text that cannot be parsed as a finite number.
    InvalidNumber { key: String, value: String },
    /// An integer field contains text that cannot be parsed as an integer.
    InvalidInteger { key: String, value: String },
}

impl fmt::Display for QuestionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interaction(error) => fmt::Display::fmt(error, formatter),
            Self::InvalidNumber { key, value } => {
                write!(
                    formatter,
                    "field {key} needs a finite number, got {value:?}"
                )
            }
            Self::InvalidInteger { key, value } => {
                write!(formatter, "field {key} needs an integer, got {value:?}")
            }
        }
    }
}

impl Error for QuestionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Interaction(error) => Some(error),
            Self::InvalidNumber { .. } | Self::InvalidInteger { .. } => None,
        }
    }
}

impl From<InteractionError> for QuestionError {
    fn from(error: InteractionError) -> Self {
        Self::Interaction(error)
    }
}

/// Which captured request this editor answers.
#[derive(Debug)]
enum Captured {
    Session(FormView),
    Location(LocationFormView),
}

/// Editable state for one server form and its original captured target.
#[derive(Debug)]
pub(crate) struct QuestionView {
    captured: Captured,
    editor: FormEditorState,
    visible_fields: Vec<usize>,
    text_inputs: BTreeMap<String, Editor>,
    selected_field: Option<usize>,
    selected_options: BTreeMap<String, usize>,
    /// The questions as pages, when the form is made only of questions. Then
    /// they hold the answers, and the fields above are unused.
    pages: Option<QuestionPages>,
}

/// The text a free-form editor starts with for one field: its server
/// default, so an untouched field shows and submits what the server
/// declared instead of an empty string.
fn field_default_text(field: &FormField) -> String {
    match &field.default {
        Some(AnswerValue::Text(value)) => value.clone(),
        Some(AnswerValue::Number(value)) if value.is_finite() => format!("{value}"),
        Some(AnswerValue::Integer(value)) => value.to_string(),
        Some(AnswerValue::Boolean(value)) => value.to_string(),
        Some(AnswerValue::List(values)) => values.join(", "),
        _ => String::new(),
    }
}

impl QuestionView {
    /// Captures the exact form and target published by the runtime.
    #[must_use]
    pub(crate) fn new(captured: FormView) -> Self {
        Self::from_captured(Captured::Session(captured))
    }

    /// Captures a form owned by a location rather than a session.
    #[must_use]
    pub(crate) fn for_location(captured: LocationFormView) -> Self {
        Self::from_captured(Captured::Location(captured))
    }

    fn from_captured(captured: Captured) -> Self {
        let form = match &captured {
            Captured::Session(view) => &view.form,
            Captured::Location(view) => &view.form,
        };
        let server = match &captured {
            Captured::Session(view) => view.target.session().server(),
            Captured::Location(view) => view.target.server(),
        };
        let session = SessionKey::new(server, form.session_id.clone());
        let key = FormKey::new(session, form.id.clone());
        let editor =
            FormEditorState::new(key, form).expect("the editor key is built from the form");
        let visible_fields: Vec<usize> = form
            .fields
            .iter()
            .enumerate()
            .filter_map(|(index, field)| (!field.hidden).then_some(index))
            .collect();
        let text_inputs = visible_fields
            .iter()
            .filter_map(|&index| {
                let field = &form.fields[index];
                (field.kind == "number"
                    || field.kind == "integer"
                    || (field.kind == "string" && field.options.is_empty()))
                .then(|| {
                    (
                        field.key.clone(),
                        Editor::with_text(field_default_text(field)),
                    )
                })
            })
            .collect();
        let selected_field = visible_fields.first().copied();
        let pages = QuestionPages::new(&form.fields);

        Self {
            captured,
            editor,
            visible_fields,
            text_inputs,
            selected_field,
            selected_options: BTreeMap::new(),
            pages,
        }
    }

    /// The identity a server read can address, when the form is
    /// session-owned. A location form has no `FormKey`.
    #[must_use]
    pub(crate) fn form_key(&self) -> Option<FormKey> {
        match &self.captured {
            Captured::Session(view) => Some(FormKey::new(
                view.target.session().clone(),
                view.form.id.clone(),
            )),
            Captured::Location(_) => None,
        }
    }

    /// Reconciles a fresh server read with the form being answered.
    ///
    /// The identity must match, and typed answers survive: a field the person
    /// edited keeps their text, and a field the server added starts at its
    /// default. A foreign read changes nothing, so the live form events stay
    /// authoritative.
    pub(crate) fn reconcile(&mut self, read: FormInfo) {
        let current = self.form();
        let identity_matches = read.id == current.id
            && match &self.captured {
                // A location form's payload session is the wire placeholder,
                // not an owner, so only its id identifies it.
                Captured::Session(_) => read.session_id == current.session_id,
                Captured::Location(_) => true,
            };
        if !identity_matches || read.fields == current.fields {
            return;
        }
        let selected_key = self.selected_field().map(|field| field.key.clone());
        let editor = match &self.captured {
            Captured::Session(view) => FormEditorState::new(
                FormKey::new(view.target.session().clone(), read.id.clone()),
                &read,
            ),
            Captured::Location(view) => FormEditorState::new_location(
                LocationFormKey::new(
                    view.target.server(),
                    view.target.directory().clone(),
                    read.id.clone(),
                ),
                &read,
            ),
        };
        let Ok(editor) = editor else {
            return;
        };
        let mut pages = QuestionPages::new(&read.fields);
        if let Some((pages, previous)) = pages.as_mut().zip(self.pages.as_ref()) {
            pages.keep_answers(previous);
        }
        self.pages = pages;
        let mut text_inputs = BTreeMap::new();
        for field in &read.fields {
            if let Some(existing) = self.text_inputs.remove(&field.key) {
                text_inputs.insert(field.key.clone(), existing);
            } else if field.kind == "number"
                || field.kind == "integer"
                || (field.kind == "string" && field.options.is_empty())
            {
                text_inputs.insert(
                    field.key.clone(),
                    Editor::with_text(field_default_text(field)),
                );
            }
        }
        match &mut self.captured {
            Captured::Session(view) => view.form = read,
            Captured::Location(view) => view.form = read,
        }
        self.editor = editor;
        self.visible_fields = self
            .form()
            .fields
            .iter()
            .enumerate()
            .filter_map(|(index, field)| (!field.hidden).then_some(index))
            .collect();
        self.text_inputs = text_inputs;
        let live_keys: Vec<String> = self
            .form()
            .fields
            .iter()
            .map(|field| field.key.clone())
            .collect();
        self.selected_options
            .retain(|key, _| live_keys.iter().any(|live| live == key));
        self.selected_field = selected_key
            .and_then(|key| self.form().fields.iter().position(|field| field.key == key))
            .filter(|index| self.visible_fields.contains(index))
            .or_else(|| self.visible_fields.first().copied());
    }

    /// The form being answered.
    #[must_use]
    pub(crate) fn form(&self) -> &FormInfo {
        match &self.captured {
            Captured::Session(view) => &view.form,
            Captured::Location(view) => &view.form,
        }
    }

    /// The current text in one free-form field, for tests that prove a
    /// dismissed request keeps its edits.
    #[cfg(test)]
    pub(crate) fn text_input(&self, key: &str) -> &str {
        self.text_inputs.get(key).map_or("", Editor::text)
    }

    /// Whether the publishing connection has been replaced.
    #[must_use]
    pub(crate) fn stale(&self) -> bool {
        match &self.captured {
            Captured::Session(view) => view.stale,
            Captured::Location(view) => view.stale,
        }
    }

    /// The session-scoped capture, when this form is session-owned.
    #[must_use]
    pub(crate) fn session_view(&self) -> Option<&FormView> {
        match &self.captured {
            Captured::Session(view) => Some(view),
            Captured::Location(_) => None,
        }
    }

    /// The location-scoped capture, when this form is location-owned.
    #[must_use]
    pub(crate) fn location_view(&self) -> Option<&LocationFormView> {
        match &self.captured {
            Captured::Session(_) => None,
            Captured::Location(view) => Some(view),
        }
    }

    /// The selected visible field, if the form contains any visible fields.
    fn selected_field(&self) -> Option<&FormField> {
        let index = self.selected_field?;
        self.form().fields.get(index)
    }

    /// Moves focus to the next visible field, if one exists.
    fn next_field(&mut self) -> bool {
        let Some(current) = self.selected_field else {
            return false;
        };
        let Some(position) = self
            .visible_fields
            .iter()
            .position(|&index| index == current)
        else {
            return false;
        };
        let Some(&next) = self.visible_fields.get(position + 1) else {
            return false;
        };
        self.selected_field = Some(next);
        true
    }

    /// Moves focus to the previous visible field, if one exists.
    fn previous_field(&mut self) -> bool {
        let Some(current) = self.selected_field else {
            return false;
        };
        let Some(position) = self
            .visible_fields
            .iter()
            .position(|&index| index == current)
        else {
            return false;
        };
        let Some(previous_position) = position.checked_sub(1) else {
            return false;
        };
        self.selected_field = self.visible_fields.get(previous_position).copied();
        self.selected_field.is_some()
    }

    /// Inserts pasted or typed text into the focused free-form field.
    pub(crate) fn insert_text(&mut self, text: &str) -> QuestionAction {
        if let Some(pages) = &mut self.pages {
            return pages.insert_text(text);
        }
        let Some((key, kind, has_options, multiline)) = self.selected_field().map(|field| {
            (
                field.key.clone(),
                field.kind.clone(),
                !field.options.is_empty(),
                field.multiline,
            )
        }) else {
            return QuestionAction::Ignored;
        };
        if !matches!(kind.as_str(), "string" | "number" | "integer")
            || (kind == "string" && has_options)
        {
            return QuestionAction::Ignored;
        }

        // Newlines only belong in a multiline string field. Numeric
        // fields drop them; a single-line string turns them into a
        // space, so paste cannot make the editor produce a value its
        // own validation then rejects.
        let owned: String = match kind.as_str() {
            "number" | "integer" => text.chars().filter(|c| *c != '\n' && *c != '\r').collect(),
            "string" if !multiline => text.replace(['\n', '\r'], " "),
            _ => text.to_owned(),
        };
        let text = owned.as_str();
        let Some(input) = self.text_inputs.get_mut(&key) else {
            return QuestionAction::Ignored;
        };
        if !input.insert(text) {
            return QuestionAction::Ignored;
        }
        QuestionAction::Changed
    }

    /// Returns the validated answer without marking it submitted or dispatching it.
    pub(crate) fn validated_answer(&self) -> Result<FormAnswer, QuestionError> {
        if self.stale() {
            return Err(InteractionError::Stale.into());
        }
        if let Some(pages) = &self.pages {
            let answer = pages.answer();
            interactions::validate_form_answer(&self.form().fields, &answer)?;
            return Ok(answer);
        }
        let mut answer = self.editor.answer();
        for (key, input) in &self.text_inputs {
            let Some(field) = self.form().fields.iter().find(|field| &field.key == key) else {
                continue;
            };
            let value = input.text();
            match field.kind.as_str() {
                "string" => {
                    answer.insert(key.clone(), AnswerValue::Text(value.to_owned()));
                }
                "number" | "integer" if value.is_empty() => {
                    // Clearing an optional numeric field submits nothing,
                    // not the server default seeded into the editor.
                    answer.remove(key);
                }
                "number" => {
                    let number = value
                        .parse::<f64>()
                        .ok()
                        .filter(|number| number.is_finite());
                    let Some(number) = number else {
                        return Err(QuestionError::InvalidNumber {
                            key: key.clone(),
                            value: value.to_owned(),
                        });
                    };
                    answer.insert(key.clone(), AnswerValue::Number(number));
                }
                "integer" => {
                    let integer =
                        value
                            .parse::<i64>()
                            .map_err(|_| QuestionError::InvalidInteger {
                                key: key.clone(),
                                value: value.to_owned(),
                            })?;
                    answer.insert(key.clone(), AnswerValue::Integer(integer));
                }
                _ => {}
            }
        }
        interactions::validate_form_answer(&self.form().fields, &answer)?;
        Ok(answer)
    }

    /// Routes one key to the open question or the focused field. Ctrl+Enter
    /// or F6 submits any form. Enter submits only questions, from a single
    /// one or from the review of several.
    pub(crate) fn handle_key(&mut self, event: KeyEvent) -> QuestionAction {
        if event.code == KeyCode::Char('x') && event.modifiers.contains(KeyModifiers::CONTROL) {
            return QuestionAction::CancelRequested;
        }
        if event.code == KeyCode::F(6)
            || (event.code == KeyCode::Enter && event.modifiers.contains(KeyModifiers::CONTROL))
        {
            return QuestionAction::SubmitRequested;
        }
        if event.code == KeyCode::Esc {
            return QuestionAction::DismissRequested;
        }
        if let Some(pages) = &mut self.pages {
            return pages.handle_key(event);
        }
        if event.code == KeyCode::Tab {
            return if self.next_field() {
                QuestionAction::Changed
            } else {
                QuestionAction::Ignored
            };
        }
        if event.code == KeyCode::BackTab {
            return if self.previous_field() {
                QuestionAction::Changed
            } else {
                QuestionAction::Ignored
            };
        }
        if event.code == KeyCode::Up {
            return if self.previous_field() {
                QuestionAction::Changed
            } else {
                QuestionAction::Ignored
            };
        }
        if event.code == KeyCode::Down {
            return if self.next_field() {
                QuestionAction::Changed
            } else {
                QuestionAction::Ignored
            };
        }

        let Some(field) = self.selected_field() else {
            return QuestionAction::Ignored;
        };
        let key = field.key.clone();
        let multiline = field.multiline;
        let kind = field.kind.clone();
        let has_options = !field.options.is_empty();
        let kind = kind.as_str();

        match event.code {
            KeyCode::Left if kind == "string" && has_options => self.move_option(&key, false),
            KeyCode::Right if kind == "string" && has_options => self.move_option(&key, true),
            KeyCode::Left if kind == "multiselect" => self.move_option(&key, false),
            KeyCode::Right if kind == "multiselect" => self.move_option(&key, true),
            KeyCode::Left if kind == "select" => self.move_option(&key, false),
            KeyCode::Right if kind == "select" => self.move_option(&key, true),
            KeyCode::Char(' ') if kind == "boolean" => self.toggle_boolean(&key),
            KeyCode::Char(' ') if kind == "multiselect" => self.toggle_focused_option(&key),
            KeyCode::Char(character)
                if !event.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(kind, "string" | "number" | "integer")
                    && !(kind == "string" && has_options) =>
            {
                let text = character.to_string();
                self.insert_text(&text)
            }
            KeyCode::Enter
                if event.modifiers.is_empty() && kind == "string" && multiline && !has_options =>
            {
                self.insert_text("\n")
            }
            KeyCode::Backspace if self.text_inputs.contains_key(&key) => {
                self.edit_text_input(&key, TextEdit::Backspace)
            }
            KeyCode::Delete if self.text_inputs.contains_key(&key) => {
                self.edit_text_input(&key, TextEdit::Delete)
            }
            KeyCode::Left if self.text_inputs.contains_key(&key) => {
                self.edit_text_input(&key, TextEdit::Left)
            }
            KeyCode::Right if self.text_inputs.contains_key(&key) => {
                self.edit_text_input(&key, TextEdit::Right)
            }
            KeyCode::Home if self.text_inputs.contains_key(&key) => {
                self.edit_text_input(&key, TextEdit::Home)
            }
            KeyCode::End if self.text_inputs.contains_key(&key) => {
                self.edit_text_input(&key, TextEdit::End)
            }
            _ => QuestionAction::Ignored,
        }
    }

    /// Overlay body lines (C1-06): the form without its border box, for a
    /// frame of `width` columns whose overlay may take `height` rows.
    pub(crate) fn overlay_lines(
        &self,
        width: u16,
        height: u16,
    ) -> crate::app::overlay::LinesContent {
        let title = if self.stale() {
            format!("{} · stale request", self.form().title)
        } else {
            self.form().title.clone()
        };
        if let Some(pages) = &self.pages {
            let (lines, scroll) = pages.lines(
                usize::from(width.saturating_sub(4)),
                usize::from(height.saturating_sub(crate::app::overlay::OVERLAY_FIXED_ROWS)),
            );
            return crate::app::overlay::LinesContent {
                title,
                subtitle: None,
                hints: pages.hints(),
                lines,
                scroll,
            };
        }
        let mut lines: Vec<Line<'static>> = Vec::new();
        for &index in &self.visible_fields {
            let field = &self.form().fields[index];
            let selected = self.selected_field == Some(index);
            let heading_style = if selected {
                Style::default()
                    .fg(margarita_ui::theme::SELECTION)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(margarita_ui::theme::PERMISSION)
            };
            let marker = if selected { "> " } else { "  " };
            let label = field.title.as_deref().unwrap_or(&field.key);
            let required = if field.required { " *" } else { "" };
            lines.push(Line::from(vec![
                Span::styled(marker, heading_style),
                Span::styled(format!("{label}{required}"), heading_style),
            ]));
            if let Some(description) = field.description.as_deref() {
                lines.push(Line::from(Span::styled(
                    format!("    {description}"),
                    Style::default().fg(margarita_ui::theme::DIM),
                )));
            }
            self.render_field_value(field, selected, &mut lines);
            lines.push(Line::from(""));
        }
        crate::app::overlay::LinesContent {
            title,
            subtitle: None,
            hints: vec![
                "tab to switch field".to_owned(),
                "↑/↓ to switch field".to_owned(),
                "←/→ to select option".to_owned(),
                "space to toggle".to_owned(),
                "ctrl+enter/f6 to answer".to_owned(),
                "ctrl+x to cancel".to_owned(),
                "esc to close".to_owned(),
            ],
            lines,
            scroll: 0,
        }
    }

    fn move_option(&mut self, key: &str, forward: bool) -> QuestionAction {
        let Some(field) = self.form().fields.iter().find(|field| field.key == key) else {
            return QuestionAction::Ignored;
        };
        if field.options.is_empty() {
            return QuestionAction::Ignored;
        }
        let option_count = field.options.len();
        let current =
            self.selected_options
                .get(key)
                .copied()
                .or_else(|| match self.editor.value(key) {
                    Some(FormValue::Selection(value)) => field
                        .options
                        .iter()
                        .position(|option| &option.value == value),
                    _ => None,
                });
        let next = match current {
            Some(current) if forward => (current + 1) % option_count,
            Some(0) => option_count - 1,
            Some(current) => current - 1,
            None if forward => 0,
            None => option_count - 1,
        };
        if field.kind == "string" || field.kind == "select" {
            let value = field.options[next].value.clone();
            if self.editor.set_selection(key, value).is_err() {
                return QuestionAction::Ignored;
            }
        }
        self.selected_options.insert(key.to_owned(), next);
        QuestionAction::Changed
    }

    fn toggle_boolean(&mut self, key: &str) -> QuestionAction {
        let value = !matches!(self.editor.value(key), Some(FormValue::Boolean(true)));
        match self.editor.set_boolean(key, value) {
            Ok(()) => QuestionAction::Changed,
            Err(_) => QuestionAction::Ignored,
        }
    }

    fn toggle_focused_option(&mut self, key: &str) -> QuestionAction {
        let Some(field) = self.form().fields.iter().find(|field| field.key == key) else {
            return QuestionAction::Ignored;
        };
        let Some(index) = self
            .selected_options
            .get(key)
            .copied()
            .or_else(|| (!field.options.is_empty()).then_some(0))
        else {
            return QuestionAction::Ignored;
        };
        let Some(option) = field.options.get(index) else {
            return QuestionAction::Ignored;
        };
        let value = option.value.clone();
        match self.editor.toggle_multiselect(key, value) {
            Ok(()) => QuestionAction::Changed,
            Err(_) => QuestionAction::Ignored,
        }
    }

    fn edit_text_input(&mut self, key: &str, edit: TextEdit) -> QuestionAction {
        let Some(input) = self.text_inputs.get_mut(key) else {
            return QuestionAction::Ignored;
        };
        let changed = match edit {
            TextEdit::Backspace => input.backspace(),
            TextEdit::Delete => input.delete(),
            TextEdit::Left => input.move_left(),
            TextEdit::Right => input.move_right(),
            TextEdit::Home => input.home(),
            TextEdit::End => input.end(),
        };
        if changed {
            QuestionAction::Changed
        } else {
            QuestionAction::Ignored
        }
    }

    fn render_field_value(
        &self,
        field: &FormField,
        selected: bool,
        lines: &mut Vec<Line<'static>>,
    ) {
        let value_style = if selected {
            Style::default().fg(margarita_ui::theme::TEXT_STRONG)
        } else {
            Style::default().fg(margarita_ui::theme::DIM)
        };
        match field.kind.as_str() {
            "string" if field.options.is_empty() => {
                if let Some(input) = self.text_inputs.get(&field.key) {
                    let mut spans = vec![Span::raw("    ")];
                    if selected {
                        let cursor = input.cursor();
                        spans.push(Span::styled(input.text()[..cursor].to_owned(), value_style));
                        spans.push(Span::styled(
                            "|",
                            Style::default().fg(margarita_ui::theme::WARNING),
                        ));
                        spans.push(Span::styled(input.text()[cursor..].to_owned(), value_style));
                    } else {
                        spans.push(Span::styled(input.text().to_owned(), value_style));
                    }
                    lines.push(Line::from(spans));
                }
            }
            "number" | "integer" => {
                if let Some(input) = self.text_inputs.get(&field.key) {
                    let mut spans = vec![Span::raw("    ")];
                    if selected {
                        let cursor = input.cursor();
                        spans.push(Span::styled(input.text()[..cursor].to_owned(), value_style));
                        spans.push(Span::styled(
                            "|",
                            Style::default().fg(margarita_ui::theme::WARNING),
                        ));
                        spans.push(Span::styled(input.text()[cursor..].to_owned(), value_style));
                    } else {
                        spans.push(Span::styled(input.text().to_owned(), value_style));
                    }
                    lines.push(Line::from(spans));
                }
            }
            "boolean" => {
                let choices = match self.editor.value(&field.key) {
                    Some(FormValue::Boolean(true)) => "    [x] true   [ ] false",
                    Some(FormValue::Boolean(false)) => "    [ ] true   [x] false",
                    _ => "    [ ] true   [ ] false",
                };
                lines.push(Line::from(Span::styled(choices, value_style)));
            }
            "string" | "select" | "multiselect" => {
                let selected_index = self.selected_options.get(&field.key).copied();
                if field.options.is_empty() {
                    lines.push(Line::from(Span::styled(
                        "    No options were supplied",
                        Style::default().fg(margarita_ui::theme::DIM),
                    )));
                }
                for (index, option) in field.options.iter().enumerate() {
                    let chosen = match self.editor.value(&field.key) {
                        Some(FormValue::Selection(value)) => value == &option.value,
                        Some(FormValue::MultiSelect(values)) => values.contains(&option.value),
                        _ => false,
                    };
                    let marker = if field.kind == "multiselect" {
                        if chosen {
                            "[x]"
                        } else {
                            "[ ]"
                        }
                    } else if chosen {
                        "(x)"
                    } else {
                        "( )"
                    };
                    let focus_marker = if selected && selected_index == Some(index) {
                        ">"
                    } else {
                        " "
                    };
                    lines.push(Line::from(Span::styled(
                        format!("    {focus_marker} {marker} {}", option.label),
                        value_style,
                    )));
                    if let Some(description) = option.description.as_deref() {
                        lines.push(Line::from(Span::styled(
                            format!("        {description}"),
                            Style::default().fg(margarita_ui::theme::DIM),
                        )));
                    }
                }
            }
            _ => lines.push(Line::from(Span::styled(
                format!("    Unsupported field type: {}", field.kind),
                Style::default().fg(margarita_ui::theme::ERROR),
            ))),
        }
    }
}

#[derive(Clone, Copy)]
enum TextEdit {
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
}

#[cfg(test)]
mod tests {
    use harness_api::FormField;
    use harness_api::FormInfo;
    use harness_api::FormOption;
    use identity::BindingRevision;
    use identity::ConnectionEpoch;
    use identity::FormId;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use runtime::FormView;

    use super::QuestionAction;

    use super::QuestionView;
    use identity::OperationTarget;

    fn form() -> FormInfo {
        FormInfo {
            id: FormId::try_new("form_1").expect("form id"),
            session_id: SessionId::try_new("session_1").expect("session id"),
            title: "Choose a plan".to_owned(),
            fields: vec![
                FormField {
                    key: "name".to_owned(),
                    kind: "string".to_owned(),
                    title: Some("Name".to_owned()),
                    description: None,
                    required: true,
                    hidden: false,
                    options: Vec::new(),
                    multiline: false,
                    when: Vec::new(),
                    default: None,
                    custom: false,
                    url: None,
                },
                FormField {
                    key: "count".to_owned(),
                    kind: "integer".to_owned(),
                    title: Some("Count".to_owned()),
                    description: None,
                    required: true,
                    hidden: false,
                    options: Vec::new(),
                    multiline: false,
                    when: Vec::new(),
                    default: None,
                    custom: false,
                    url: None,
                },
                FormField {
                    key: "hidden".to_owned(),
                    kind: "string".to_owned(),
                    title: Some("Hidden".to_owned()),
                    description: None,
                    required: true,
                    hidden: true,
                    options: Vec::new(),
                    multiline: false,
                    when: Vec::new(),
                    default: None,
                    custom: false,
                    url: None,
                },
            ],
        }
    }

    fn question() -> QuestionView {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("session_1").expect("session id"),
        );
        let target =
            OperationTarget::new(session, BindingRevision::new(2), ConnectionEpoch::new(3));
        QuestionView::new(FormView {
            form: form(),
            target,
            stale: false,
        })
    }

    #[test]
    fn captures_form_and_target_without_answering() {
        let question = question();

        assert_eq!(question.form().title, "Choose a plan");
        assert!(!question.stale());
        assert_eq!(question.form().fields.len(), 3);
    }

    #[test]
    fn only_explicit_submission_keys_request_submission() {
        let mut question = question();

        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            )),
            QuestionAction::Ignored,
            "Enter does not insert a newline into a single-line field"
        );
        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::F(6),
                crossterm::event::KeyModifiers::NONE,
            )),
            QuestionAction::SubmitRequested
        );
        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::CONTROL,
            )),
            QuestionAction::SubmitRequested
        );
        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Esc,
                crossterm::event::KeyModifiers::NONE,
            )),
            QuestionAction::DismissRequested
        );
        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('x'),
                crossterm::event::KeyModifiers::CONTROL,
            )),
            QuestionAction::CancelRequested
        );
    }

    #[test]
    fn newlines_never_land_in_numeric_or_single_line_fields() {
        let mut question = question();
        question.insert_text("a\nb");
        assert_eq!(question.text_input("name"), "a b");
        question.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Tab,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            )),
            QuestionAction::Ignored
        );
        question.insert_text("3\n4");
        assert_eq!(question.text_input("count"), "34");
        let answer = question
            .validated_answer()
            .expect("numeric value stays parseable");
        assert_eq!(
            answer.get("count"),
            Some(&harness_api::AnswerValue::Integer(34))
        );
    }

    #[test]
    fn enter_inserts_a_newline_only_into_a_multiline_string_field() {
        let mut notes = field("notes", "string", true, None, Vec::new());
        notes.multiline = true;
        let mut question = question_with(vec![notes]);
        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            )),
            QuestionAction::Changed
        );
        assert!(question.text_input("notes").contains('\n'));
    }

    #[test]
    fn validates_required_and_typed_input_before_exposing_answer() {
        let mut question = question();
        assert!(question.validated_answer().is_err());
        question.insert_text("Margarita");
        question.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Tab,
            crossterm::event::KeyModifiers::NONE,
        ));
        question.insert_text("3");

        let answer = question.validated_answer().expect("validated answer");
        assert_eq!(
            answer.get("name"),
            Some(&harness_api::AnswerValue::Text("Margarita".into()))
        );
        assert_eq!(
            answer.get("count"),
            Some(&harness_api::AnswerValue::Integer(3))
        );
        assert!(!answer.contains_key("hidden"));
    }

    #[test]
    fn invalid_numeric_text_cannot_reuse_a_previous_value() {
        let mut question = question();
        question.insert_text("Margarita");
        question.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Tab,
            crossterm::event::KeyModifiers::NONE,
        ));
        question.insert_text("3");
        question.insert_text("x");

        assert!(question.validated_answer().is_err());
    }

    fn field(
        key: &str,
        kind: &str,
        required: bool,
        default: Option<harness_api::AnswerValue>,
        options: Vec<FormOption>,
    ) -> FormField {
        FormField {
            key: key.to_owned(),
            kind: kind.to_owned(),
            title: Some(key.to_owned()),
            description: None,
            required,
            hidden: false,
            options,
            multiline: false,
            when: Vec::new(),
            default,
            custom: false,
            url: None,
        }
    }

    fn question_with(fields: Vec<FormField>) -> QuestionView {
        let session = SessionKey::new(
            ServerId::new(),
            SessionId::try_new("session_1").expect("session id"),
        );
        let target =
            OperationTarget::new(session, BindingRevision::new(2), ConnectionEpoch::new(3));
        QuestionView::new(FormView {
            form: FormInfo {
                id: FormId::try_new("form_1").expect("form id"),
                session_id: SessionId::try_new("session_1").expect("session id"),
                title: "Choices".to_owned(),
                fields,
            },
            target,
            stale: false,
        })
    }

    #[test]
    fn untouched_fields_submit_their_server_defaults() {
        let question = question_with(vec![
            field(
                "name",
                "string",
                true,
                Some(harness_api::AnswerValue::Text("Ada".to_owned())),
                Vec::new(),
            ),
            field(
                "count",
                "integer",
                true,
                Some(harness_api::AnswerValue::Integer(3)),
                Vec::new(),
            ),
            field(
                "ratio",
                "number",
                false,
                Some(harness_api::AnswerValue::Number(2.5)),
                Vec::new(),
            ),
        ]);
        assert_eq!(question.text_input("name"), "Ada");
        assert_eq!(question.text_input("count"), "3");
        assert_eq!(question.text_input("ratio"), "2.5");
        let answer = question
            .validated_answer()
            .expect("defaults satisfy the required fields untouched");
        assert_eq!(
            answer.get("name"),
            Some(&harness_api::AnswerValue::Text("Ada".into()))
        );
        assert_eq!(
            answer.get("count"),
            Some(&harness_api::AnswerValue::Integer(3))
        );
        assert_eq!(
            answer.get("ratio"),
            Some(&harness_api::AnswerValue::Number(2.5))
        );
    }

    #[test]
    fn clearing_an_optional_numeric_field_submits_nothing_not_its_default() {
        let mut question = question_with(vec![
            field(
                "count",
                "integer",
                false,
                Some(harness_api::AnswerValue::Integer(3)),
                Vec::new(),
            ),
            field(
                "ratio",
                "number",
                false,
                Some(harness_api::AnswerValue::Number(2.5)),
                Vec::new(),
            ),
        ]);
        for _ in 0..3 {
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Backspace,
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        question.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Tab,
            crossterm::event::KeyModifiers::NONE,
        ));
        for _ in 0..3 {
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Backspace,
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        let answer = question
            .validated_answer()
            .expect("cleared optional numeric fields validate by omission");
        assert!(
            !answer.contains_key("count"),
            "cleared integer default is not resubmitted"
        );
        assert!(
            !answer.contains_key("ratio"),
            "cleared number default is not resubmitted"
        );
    }

    #[test]
    fn select_fields_render_options_and_accept_a_choice() {
        let option = |value: &str| FormOption {
            value: value.to_owned(),
            label: value.to_owned(),
            description: None,
        };
        let mut question = question_with(vec![field(
            "mode",
            "select",
            true,
            None,
            vec![option("safe"), option("fast")],
        )]);
        let rendered: Vec<String> = question
            .overlay_lines(80, 24)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(
            rendered.iter().any(|line| line.contains("safe")),
            "{rendered:?}"
        );
        assert!(
            !rendered
                .iter()
                .any(|line| line.contains("Unsupported field type")),
            "{rendered:?}"
        );
        assert_eq!(
            question.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Right,
                crossterm::event::KeyModifiers::NONE,
            )),
            QuestionAction::Changed
        );
        assert_eq!(
            question
                .validated_answer()
                .expect("a chosen option validates")
                .get("mode"),
            Some(&harness_api::AnswerValue::Text("safe".into()))
        );
        question.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(
            question
                .validated_answer()
                .expect("the next option validates")
                .get("mode"),
            Some(&harness_api::AnswerValue::Text("fast".into()))
        );
    }
    #[test]
    fn field_navigation_skips_hidden_fields() {
        let mut question = question();

        assert_eq!(
            question.selected_field().map(|field| field.key.as_str()),
            Some("name")
        );
        assert!(question.next_field());
        assert_eq!(
            question.selected_field().map(|field| field.key.as_str()),
            Some("count")
        );
        assert!(!question.next_field());
    }

    #[test]
    fn a_form_read_keeps_typed_answers_and_adds_new_fields() {
        let mut question = question_with(vec![field("name", "string", true, None, Vec::new())]);
        question.insert_text("Ada");
        let read = FormInfo {
            id: FormId::try_new("form_1").expect("form id"),
            session_id: SessionId::try_new("session_1").expect("session id"),
            title: "Choices".to_owned(),
            fields: vec![
                field("name", "string", true, None, Vec::new()),
                field("extra", "integer", false, None, Vec::new()),
            ],
        };
        question.reconcile(read);
        assert_eq!(
            question.text_input("name"),
            "Ada",
            "the typed answer survives"
        );
        assert_eq!(question.form().fields.len(), 2, "the new field appears");
        assert_eq!(
            question.selected_field().map(|field| field.key.as_str()),
            Some("name")
        );
    }

    #[test]
    fn a_foreign_or_unchanged_form_read_changes_nothing() {
        let mut question = question_with(vec![field("name", "string", true, None, Vec::new())]);
        question.insert_text("Ada");
        let foreign = FormInfo {
            id: FormId::try_new("form_2").expect("form id"),
            session_id: SessionId::try_new("session_1").expect("session id"),
            title: "Other".to_owned(),
            fields: vec![field("other", "string", true, None, Vec::new())],
        };
        question.reconcile(foreign);
        assert_eq!(question.form().fields.len(), 1);
        assert_eq!(question.text_input("name"), "Ada");
        question.reconcile(question.form().clone());
        assert_eq!(question.text_input("name"), "Ada");
    }

    #[test]
    fn a_session_form_reports_the_key_a_read_addresses() {
        let question = question_with(vec![field("name", "string", true, None, Vec::new())]);
        let key = question.form_key().expect("a session form has a key");
        assert_eq!(key.id(), &FormId::try_new("form_1").expect("form id"));
        assert_eq!(key.session().session().as_str(), "session_1");
    }
}
