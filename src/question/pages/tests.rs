use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use harness_api::AnswerValue;
use harness_api::FormField;
use harness_api::FormOption;
use unicode_width::UnicodeWidthStr;

use super::wrap_words;
use super::QuestionPages;
use crate::question::QuestionAction;

fn field(key: &str, header: &str, multiple: bool, options: &[(&str, &str)]) -> FormField {
    FormField {
        key: key.to_owned(),
        kind: if multiple { "multiselect" } else { "string" }.to_owned(),
        title: Some(header.to_owned()),
        description: Some(format!("Which {header}?")),
        required: false,
        hidden: false,
        options: options
            .iter()
            .map(|(label, description)| FormOption {
                value: (*label).to_owned(),
                label: (*label).to_owned(),
                description: (!description.is_empty()).then(|| (*description).to_owned()),
            })
            .collect(),
        multiline: false,
        when: Vec::new(),
        default: None,
        custom: true,
        url: None,
    }
}

fn three() -> QuestionPages {
    QuestionPages::new(&[
        field(
            "db",
            "Database",
            false,
            &[
                ("Postgres (Recommended)", "Handles concurrent writers."),
                ("SQLite", "One file, nothing to run."),
            ],
        ),
        field(
            "extras",
            "Extras",
            true,
            &[("Metrics", ""), ("Tracing", "")],
        ),
        field("name", "Name", false, &[]),
    ])
    .expect("questions")
}

fn press(pages: &mut QuestionPages, code: KeyCode) -> QuestionAction {
    pages.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn typed(pages: &mut QuestionPages, text: &str) {
    for character in text.chars() {
        press(pages, KeyCode::Char(character));
    }
}

fn screen(pages: &QuestionPages) -> String {
    let (lines, _) = pages.lines(76, 19);
    lines
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn only_the_open_question_is_shown() {
    let pages = three();
    assert_eq!(
        screen(&pages),
        "  Database   Extras   Name   Review\n\
         \n\
         \x20   Which Database?\n\
         \x20   > ( ) Postgres (Recommended)\n\
         \x20       Handles concurrent writers.\n\
         \x20     ( ) SQLite\n\
         \x20       One file, nothing to run.\n\
         \x20     ( ) Type your own answer"
    );
}

#[test]
fn enter_answers_each_question_and_the_review_submits() {
    let mut pages = three();
    press(&mut pages, KeyCode::Down);
    assert_eq!(press(&mut pages, KeyCode::Enter), QuestionAction::Changed);
    press(&mut pages, KeyCode::Char(' '));
    press(&mut pages, KeyCode::Down);
    press(&mut pages, KeyCode::Char(' '));
    assert!(screen(&pages).contains("    > [x] Tracing"));
    press(&mut pages, KeyCode::Down);
    typed(&mut pages, "my own");
    assert_eq!(press(&mut pages, KeyCode::Enter), QuestionAction::Changed);
    typed(&mut pages, "shop api");
    assert_eq!(press(&mut pages, KeyCode::Enter), QuestionAction::Changed);
    assert_eq!(
        screen(&pages),
        "  Database   Extras   Name   Review\n\
         \n\
         \x20 Database\n\
         \x20   SQLite\n\
         \x20 Extras\n\
         \x20   Metrics, Tracing, my own\n\
         \x20 Name\n\
         \x20   shop api"
    );
    assert_eq!(
        press(&mut pages, KeyCode::Enter),
        QuestionAction::SubmitRequested
    );
    let answer = pages.answer();
    assert_eq!(answer["db"], AnswerValue::Text("SQLite".to_owned()));
    assert_eq!(
        answer["extras"],
        AnswerValue::List(vec![
            "Metrics".to_owned(),
            "Tracing".to_owned(),
            "my own".to_owned()
        ])
    );
    assert_eq!(answer["name"], AnswerValue::Text("shop api".to_owned()));
}

#[test]
fn a_skipped_question_is_shown_and_sent_as_unanswered() {
    let mut pages = three();
    for _ in 0..3 {
        assert_eq!(press(&mut pages, KeyCode::Tab), QuestionAction::Changed);
    }
    assert_eq!(press(&mut pages, KeyCode::Tab), QuestionAction::Ignored);
    assert_eq!(screen(&pages).matches("Not answered").count(), 3);
    assert!(pages.answer().is_empty());
}

#[test]
fn a_single_question_has_no_tabs_and_enter_answers_it() {
    let mut pages = QuestionPages::new(&[field("db", "Database", false, &[("A", ""), ("B", "")])])
        .expect("a question");
    assert_eq!(
        screen(&pages),
        "> Database\n\
         \x20   Which Database?\n\
         \x20   > ( ) A\n\
         \x20     ( ) B\n\
         \x20     ( ) Type your own answer"
    );
    assert_eq!(
        press(&mut pages, KeyCode::Enter),
        QuestionAction::SubmitRequested
    );
    assert_eq!(pages.answer()["db"], AnswerValue::Text("A".to_owned()));
}

#[test]
fn a_typed_answer_and_a_choice_replace_each_other() {
    let mut pages = three();
    press(&mut pages, KeyCode::Char(' '));
    pages.insert_text("Duck\nDB");
    assert_eq!(
        pages.answer()["db"],
        AnswerValue::Text("Duck DB".to_owned())
    );
    press(&mut pages, KeyCode::Up);
    press(&mut pages, KeyCode::Char(' '));
    assert_eq!(pages.answer()["db"], AnswerValue::Text("SQLite".to_owned()));
    press(&mut pages, KeyCode::Down);
    for _ in 0..7 {
        press(&mut pages, KeyCode::Backspace);
    }
    assert!(pages.answer().is_empty(), "cleared text is no answer");
    assert_eq!(press(&mut pages, KeyCode::Enter), QuestionAction::Ignored);
}

#[test]
fn a_held_enter_does_not_run_through_the_questions() {
    let mut pages = three();
    let held = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
    assert_eq!(pages.handle_key(held), QuestionAction::Ignored);
    assert!(pages.answer().is_empty());
}

#[test]
fn a_question_that_takes_no_typed_text_offers_none() {
    let mut closed = field("env", "Where", false, &[("Local", "")]);
    closed.custom = false;
    let mut pages = QuestionPages::new(&[closed]).expect("a question");
    assert!(!screen(&pages).contains("Type your own"));
    assert_eq!(pages.insert_text("x"), QuestionAction::Ignored);
}

#[test]
fn the_focused_option_stays_in_view_among_many() {
    let labels: Vec<String> = (0..40).map(|index| format!("Option {index}")).collect();
    let options: Vec<(&str, &str)> = labels.iter().map(|label| (label.as_str(), "")).collect();
    let mut pages = QuestionPages::new(&[
        field("many", "Many", false, &options),
        field("other", "Other", false, &[]),
    ])
    .expect("questions");
    for index in 0..40 {
        let (lines, scroll) = pages.lines(76, 10);
        let focused = lines
            .iter()
            .position(|line| line.to_string().contains("> ( )"))
            .expect("a focused row");
        assert!((scroll..scroll + 10).contains(&focused), "option {index}");
        press(&mut pages, KeyCode::Down);
    }
}

#[test]
fn long_text_wraps_and_the_open_tab_is_always_visible() {
    let long = "word ".repeat(40);
    let mut fields: Vec<FormField> = (0..12)
        .map(|index| field(&format!("q{index}"), &format!("Header {index}"), false, &[]))
        .collect();
    fields[11].options = vec![FormOption {
        value: long.clone(),
        label: long.clone(),
        description: Some(long.clone()),
    }];
    let mut pages = QuestionPages::new(&fields).expect("questions");
    for index in 0..12 {
        let (lines, _) = pages.lines(40, 19);
        assert!(lines[0].to_string().contains(&format!("Header {index}")));
        let open_end = lines[0].to_string().find(&format!("Header {index}"));
        assert!(open_end.is_some_and(|start| start + 9 <= 40));
        for line in &lines[1..] {
            assert!(line.to_string().width() <= 40, "{line}");
        }
        press(&mut pages, KeyCode::Tab);
    }
}

#[test]
fn a_reread_form_keeps_the_answers_and_the_open_page() {
    let mut before = three();
    press(&mut before, KeyCode::Enter);
    before.insert_text("own");
    let mut after = three();
    after.keep_answers(&before);
    assert_eq!(after.answer(), before.answer());
    assert_eq!(screen(&after), screen(&before));
}

#[test]
fn a_form_with_other_kinds_of_field_is_not_paged() {
    let mut number = field("count", "Count", false, &[]);
    number.kind = "integer".to_owned();
    assert!(QuestionPages::new(&[field("a", "A", false, &[]), number]).is_none());
    let mut text = field("name", "Name", false, &[]);
    text.custom = false;
    assert!(QuestionPages::new(&[text]).is_none());
    assert!(QuestionPages::new(&[]).is_none());
}

#[test]
fn wrapping_keeps_words_whole_unless_they_are_too_long() {
    assert_eq!(wrap_words("one two three", 7), ["one two", "three"]);
    assert_eq!(wrap_words("abcdefgh ij", 3), ["abc", "def", "gh", "ij"]);
    assert_eq!(wrap_words("a\n\nb", 9), ["a", "", "b"]);
}
