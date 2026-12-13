//! Task 00 — canonical fixture loader and `TestBackend` capture helper.
//!
//! The JSON corpus under `tests/fixtures/` is the single source for every
//! deterministic conversation. This module expands it into canonical
//! presentation items and captures real buffer rows, so a visual regression
//! is asserted against cells painted from current source, not mock text.

use std::sync::Arc;

use identity::BindingRevision;
use identity::ConnectionEpoch;
use identity::OperationTarget;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use projection::DiffLine;
use projection::DiffLineKind;
use projection::DiffPreview;
use projection::ItemKind;
use projection::ItemStatus;
use projection::ToolChild;
use projection::TranscriptItem;
use projection::TranscriptItemId;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::Terminal;
use runtime::ActiveConversation;
use serde_json::Value;

use crate::transcript::TranscriptView;

const CORPUS: &str = include_str!("../tests/fixtures/corpus.json");

/// One canonical case, borrowed from the parsed corpus.
#[derive(Clone, Copy)]
pub(crate) struct Fixture {
    value: &'static Value,
}

impl Fixture {
    pub(crate) fn all() -> Vec<Self> {
        let corpus: Value = serde_json::from_str(CORPUS).expect("corpus parses");
        // Leak one parse for the test process so every fixture can borrow it.
        let corpus: &'static Value = Box::leak(Box::new(corpus));
        corpus["cases"]
            .as_array()
            .expect("cases array")
            .iter()
            .map(|value| Self { value })
            .collect()
    }

    pub(crate) fn id(&self) -> &'static str {
        self.value["id"].as_str().expect("fixture id")
    }

    fn items_spec(&self) -> &'static Value {
        &self.value["items"]
    }

    /// Expands the case's generator directives into canonical items. A spec
    /// may carry `repeat` with an `of` template; `{index}` is replaced with a
    /// zero-padded index in every string field.
    pub(crate) fn conversation(&self) -> ActiveConversation {
        let session = session_key();
        let specs = self.items_spec().as_array().expect("items array");
        let mut items = Vec::new();
        for spec in specs {
            for expanded in expand(spec) {
                items.push(Arc::new(build_item(&expanded, &session, items.len())));
            }
        }
        ActiveConversation {
            target: OperationTarget::new(
                session.clone(),
                BindingRevision::INITIAL,
                ConnectionEpoch::INITIAL,
            ),
            key: session,
            items: items.into(),
            older_available: false,
            usage: Default::default(),
            responses: Arc::default(),
            requires_reconciliation: false,
        }
    }

    fn expected(&self, field: &str) -> Vec<&'static str> {
        self.value["expected"][field]
            .as_array()
            .expect("expected array")
            .iter()
            .filter_map(Value::as_str)
            .collect()
    }

    pub(crate) fn compact_expectations(&self) -> Vec<&'static str> {
        self.expected("compact")
    }

    pub(crate) fn detailed_expectations(&self) -> Vec<&'static str> {
        self.expected("detailed")
    }

    pub(crate) fn forbidden(&self) -> Vec<&'static str> {
        self.expected("absent")
    }

    pub(crate) fn max_rows(&self) -> usize {
        self.value["expected"]["max_rows"]
            .as_u64()
            .expect("max_rows") as usize
    }
}

fn session_key() -> SessionKey {
    SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_fixture").expect("fixture session"),
    )
}

fn expand(spec: &Value) -> Vec<Value> {
    if let Some(count) = spec["repeat"].as_u64() {
        let template = &spec["of"];
        return (0..count.min(10_000))
            .map(|index| substitute(template, index))
            .collect();
    }
    vec![substitute(spec, 0)]
}

fn substitute(value: &Value, index: u64) -> Value {
    // A nested generator owns its own indices. Substituting its template here
    // would freeze every child at the parent's index.
    if value.get("repeat").is_some() && value.get("of").is_some() {
        return value.clone();
    }
    match value {
        Value::String(text) => Value::String(text.replace("{index}", &format!("{index:02}"))),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| substitute(item, index)).collect())
        }
        Value::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, item)| (key.clone(), substitute(item, index)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn text(value: &Value, field: &str) -> String {
    value[field].as_str().unwrap_or_default().to_owned()
}

fn diff_preview(spec: &Value) -> Option<DiffPreview> {
    let lines = spec["patch"].as_array()?;
    let mut additions = 0usize;
    let mut deletions = 0usize;
    let mut rendered = Vec::new();
    for line in lines.iter().filter_map(Value::as_str) {
        let kind = match line.chars().next() {
            Some('+') => {
                additions += 1;
                DiffLineKind::Add
            }
            Some('-') => {
                deletions += 1;
                DiffLineKind::Remove
            }
            Some('@') => DiffLineKind::Header,
            _ => DiffLineKind::Context,
        };
        rendered.push(DiffLine {
            kind,
            text: line.to_owned(),
            old_line: None,
            new_line: None,
        });
    }
    Some(DiffPreview {
        path: None,
        lines: rendered,
        additions,
        deletions,
        hidden: 0,
        numbered: false,
    })
}

fn build_item(spec: &Value, session: &SessionKey, position: usize) -> TranscriptItem {
    let id = format!("fixture-{position:05}");
    let body = text(spec, "body");
    let kind = match text(spec, "kind").as_str() {
        "UserText" => ItemKind::UserText,
        "AssistantText" => ItemKind::AssistantText,
        "Reasoning" => ItemKind::Reasoning,
        "Tool" => ItemKind::Tool,
        "ToolGroup" => ItemKind::ToolGroup,
        "Shell" => ItemKind::Shell,
        "System" => ItemKind::System,
        "Skill" => ItemKind::Skill,
        "Compaction" => ItemKind::Compaction,
        "Marker" => ItemKind::Marker,
        other => panic!("unknown fixture item kind `{other}`"),
    };
    let status = match text(spec, "status").as_str() {
        "Running" => ItemStatus::Running,
        "Completed" => ItemStatus::Completed,
        "Failed" => ItemStatus::Failed,
        "Marker" => ItemStatus::Marker,
        _ => ItemStatus::None,
    };
    let children = spec["children"]
        .as_array()
        .map(|children| {
            children
                .iter()
                .flat_map(expand)
                .enumerate()
                .map(|(index, child)| build_child(&child, &format!("{id}-c{index:03}")))
                .collect()
        })
        .unwrap_or_default();
    let diff = diff_preview(spec);
    let mut item = TranscriptItem {
        id: TranscriptItemId::from_encoded(id),
        item: harness_api::ItemId::try_new(session.clone(), None, "row").expect("item"),
        session: session.clone(),
        message: None,
        kind,
        content_rev: position as u64 + 1,
        heading: text(spec, "heading"),
        body,
        status,
        has_full_content: false,
        truncated: false,
        shell_id: None,
        model: None,
        children,
        diff,
        created_ms: None,
        duration_ms: None,
        exit_code: spec["exit_code"]
            .as_i64()
            .and_then(|value| i32::try_from(value).ok()),
        shell_end: None,
        marker: match text(spec, "marker").as_str() {
            "Interrupted" => Some(projection::MarkerKind::Interrupted),
            "Cancelled" => Some(projection::MarkerKind::Cancelled),
            _ => None,
        },
    };
    if spec["location"].is_string() || spec["server"].is_string() {
        item.heading.push_str(" · ");
        item.heading.push_str(&text(spec, "location"));
    }
    item
}

fn build_child(spec: &Value, id: &str) -> ToolChild {
    let body = text(spec, "body");
    let status = match text(spec, "status").as_str() {
        "Running" => ItemStatus::Running,
        "Failed" => ItemStatus::Failed,
        _ => ItemStatus::Completed,
    };
    let diff = diff_preview(spec);
    ToolChild {
        id: TranscriptItemId::from_encoded(id),
        name: text(spec, "name"),
        label: text(spec, "label"),
        status,
        body,
        diff,
        has_full_content: false,
        truncated: false,
    }
}

/// Captures the rows actually painted from a fixture at one size and mode.
#[must_use]
pub(crate) fn capture(
    conversation: &ActiveConversation,
    detailed: bool,
    width: u16,
    height: u16,
) -> Vec<String> {
    let mut view = TranscriptView::new();
    view.apply(Some(conversation), detailed, &[]);
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("test backend");
    terminal
        .draw(|frame| view.render(frame, frame.area()))
        .expect("fixture render");
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|row| {
            let mut line = String::new();
            let mut previous_wide = false;
            for column in 0..width {
                let Some(cell) = buffer.cell((column, row)) else {
                    continue;
                };
                let symbol = cell.symbol();
                // TestBackend leaves the second cell of a wide grapheme as a
                // blank; joining it would insert a fake space into goldens.
                if previous_wide && symbol == " " {
                    previous_wide = false;
                    continue;
                }
                line.push_str(symbol);
                previous_wide = symbol.chars().count() == 1
                    && unicode_width::UnicodeWidthChar::width(symbol.chars().next().expect("char"))
                        == Some(2);
            }
            line
        })
        .collect()
}

/// One painted cell with its style, for cell-level assertions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CapturedCell {
    pub symbol: String,
    pub fg: Color,
    pub bg: Color,
    pub modifier: Modifier,
}

/// Captures every painted cell at one size and mode.
#[must_use]
pub(crate) fn capture_cells(
    conversation: &ActiveConversation,
    detailed: bool,
    width: u16,
    height: u16,
) -> Vec<Vec<CapturedCell>> {
    let mut view = TranscriptView::new();
    view.apply(Some(conversation), detailed, &[]);
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("test backend");
    terminal
        .draw(|frame| view.render(frame, frame.area()))
        .expect("fixture render");
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|row| {
            (0..width)
                .map(|column| match buffer.cell((column, row)) {
                    Some(cell) => CapturedCell {
                        symbol: cell.symbol().to_owned(),
                        fg: cell.fg,
                        bg: cell.bg,
                        modifier: cell.modifier,
                    },
                    None => CapturedCell {
                        symbol: String::new(),
                        fg: Color::Reset,
                        bg: Color::Reset,
                        modifier: Modifier::empty(),
                    },
                })
                .collect()
        })
        .collect()
}

/// Joins captured cells back into row strings, skipping wide continuations.
#[must_use]
pub(crate) fn captured_text(rows: &[Vec<CapturedCell>]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            let mut line = String::new();
            let mut previous_wide = false;
            for cell in row {
                if previous_wide && cell.symbol == " " {
                    previous_wide = false;
                    continue;
                }
                line.push_str(&cell.symbol);
                previous_wide = cell.symbol.chars().count() == 1
                    && unicode_width::UnicodeWidthChar::width(
                        cell.symbol.chars().next().expect("captured symbol"),
                    ) == Some(2);
            }
            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::capture;
    use super::capture_cells;
    use super::captured_text;
    use super::Fixture;

    const SIZES: [(u16, u16); 6] = [
        (40, 12),
        (60, 18),
        (80, 24),
        (100, 30),
        (120, 35),
        (160, 48),
    ];

    #[test]
    fn every_fixture_renders_at_every_target_size_in_both_modes() {
        let fixtures = Fixture::all();
        assert_eq!(fixtures.len(), 17, "the corpus drives every visual case");
        for fixture in fixtures {
            let conversation = fixture.conversation();
            for (width, height) in SIZES {
                for detailed in [false, true] {
                    let rows = capture(&conversation, detailed, width, height);
                    assert_eq!(
                        rows.len(),
                        usize::from(height),
                        "{} at {width}x{height} (detailed={detailed})",
                        fixture.id()
                    );
                    // A fixture must not expand into an unbounded wall of
                    // painted rows, even when it holds 10,000 messages or a
                    // 400-line patch. TestBackend clips each cell by geometry,
                    // so the meaningful check is the occupied row count.
                    let painted = rows.iter().filter(|row| !row.trim().is_empty()).count();
                    assert!(
                        painted <= fixture.max_rows(),
                        "{} painted {painted} rows, budget {} at {width}x{height} (detailed={detailed})",
                        fixture.id(),
                        fixture.max_rows()
                    );
                }
            }
        }
    }

    #[test]
    fn captured_cells_match_captured_text_at_every_size() {
        for fixture in Fixture::all() {
            let conversation = fixture.conversation();
            for (width, height) in SIZES {
                for detailed in [false, true] {
                    let cells = capture_cells(&conversation, detailed, width, height);
                    assert_eq!(cells.len(), usize::from(height));
                    for row in &cells {
                        assert_eq!(row.len(), usize::from(width));
                    }
                    // The cell after a wide grapheme is its continuation.
                    // Ratatui paints it blank, so a nonblank symbol there
                    // would mean a glyph was split across cells.
                    for row in &cells {
                        let mut previous_wide = false;
                        for cell in row {
                            if previous_wide {
                                assert!(
                                    cell.symbol.trim().is_empty(),
                                    "{} at {width}x{height} (detailed={detailed}) \
                                     painted {:?} in a wide continuation cell",
                                    fixture.id(),
                                    cell.symbol
                                );
                            }
                            previous_wide =
                                unicode_width::UnicodeWidthStr::width(cell.symbol.as_str()) == 2;
                        }
                    }
                    assert_eq!(
                        captured_text(&cells),
                        capture(&conversation, detailed, width, height),
                        "{} at {width}x{height} (detailed={detailed})",
                        fixture.id()
                    );
                }
            }
        }
    }

    #[test]
    fn dump_detailed_buffers() {
        for (id, width, height) in [
            ("many-reads-live-call", 80_u16, 24_u16),
            ("many-reads-live-call", 40, 12),
            ("success-and-failed-tool-results", 80, 24),
        ] {
            let fixture = Fixture::all()
                .into_iter()
                .find(|fixture| fixture.id() == id)
                .expect("fixture");
            let conversation = fixture.conversation();
            let rows = capture(&conversation, true, width, height);
            assert_eq!(
                rows.len(),
                usize::from(height),
                "{id} at {width}x{height} must paint exactly one row per line"
            );
            let joined = rows.join("\n");
            for marker in fixture.detailed_expectations() {
                assert!(
                    joined.contains(marker),
                    "{id} at {width}x{height} detailed mode is missing `{marker}`:\n{joined}"
                );
            }
            println!("==== {id} {width}x{height} Detailed ====");
            for (index, row) in rows.iter().enumerate() {
                println!("{index:02}|{}|", row.trim_end());
            }
        }
    }

    #[test]
    fn small_sizes_render_without_panicking_and_keep_exact_cell_dimensions() {
        for fixture in Fixture::all() {
            let conversation = fixture.conversation();
            for (width, height) in [(20_u16, 5_u16), (12, 3)] {
                for detailed in [false, true] {
                    let cells = capture_cells(&conversation, detailed, width, height);
                    assert_eq!(
                        cells.len(),
                        usize::from(height),
                        "{} at {width}x{height} (detailed={detailed})",
                        fixture.id()
                    );
                    for row in &cells {
                        assert_eq!(
                            row.len(),
                            usize::from(width),
                            "{} at {width}x{height} (detailed={detailed})",
                            fixture.id()
                        );
                    }
                    assert_eq!(
                        captured_text(&cells).len(),
                        usize::from(height),
                        "{} at {width}x{height} (detailed={detailed})",
                        fixture.id()
                    );
                }
            }
        }
    }

    #[test]
    fn detailed_mode_exposes_child_results_that_compact_hides() {
        let fixture = Fixture::all()
            .into_iter()
            .find(|fixture| fixture.id() == "many-reads-live-call")
            .expect("fixture");
        let conversation = fixture.conversation();
        let compact = capture(&conversation, false, 120, 35).join("\n");
        let detailed = capture(&conversation, true, 120, 35).join("\n");
        assert!(
            !compact.contains("contents of f00"),
            "Compact must stay a quiet outcome summary:\n{compact}"
        );
        assert!(
            detailed.contains("contents of f19"),
            "Detailed must expose real child evidence without a separate expansion:\n{detailed}"
        );
    }

    #[test]
    fn fixture_expectations_hold_in_the_matching_mode() {
        // Every miss is collected so one run reports the whole corpus.
        let mut misses = Vec::new();
        for fixture in Fixture::all() {
            let conversation = fixture.conversation();
            let compact = capture(&conversation, false, 120, 35).join(
                "
",
            );
            let detailed = capture(&conversation, true, 120, 35).join(
                "
",
            );
            for marker in fixture.compact_expectations() {
                if !compact.contains(marker) {
                    misses.push(format!(
                        "{} compact missing `{marker}`:
{compact}",
                        fixture.id()
                    ));
                }
            }
            for marker in fixture.detailed_expectations() {
                if !detailed.contains(marker) {
                    misses.push(format!(
                        "{} detailed missing `{marker}`:
{detailed}",
                        fixture.id()
                    ));
                }
            }
            for marker in fixture.forbidden() {
                if compact.contains(marker) || detailed.contains(marker) {
                    misses.push(format!("{} showed forbidden `{marker}`", fixture.id()));
                }
            }
        }
        assert!(
            misses.is_empty(),
            "{}",
            misses.join(
                "

"
            )
        );
    }
}
