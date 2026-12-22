//! Task 00 — canonical fixture loader and `TestBackend` capture helper.
//!
//! The JSON corpus under `tests/fixtures/` is the single source for every
//! deterministic conversation. This module expands it into canonical
//! presentation items and captures real buffer rows, so a visual regression
//! is asserted against cells painted from current source, not mock text.

use presentation::CallDetail;
use std::sync::Arc;

use harness_api::ToolKind;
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

use crate::TranscriptView;

const CORPUS: &str = include_str!("../../../tests/fixtures/corpus.json");

/// One canonical case, borrowed from the parsed corpus.
#[derive(Clone, Copy)]
pub(crate) struct Fixture {
    value: &'static Value,
}

impl Fixture {
    pub(crate) fn all() -> Vec<Self> {
        static CASES: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
        let cases: &'static [Value] = CASES.get_or_init(|| {
            let corpus: Value = serde_json::from_str(CORPUS).expect("corpus parses");
            corpus["cases"].as_array().expect("cases array").clone()
        });
        cases.iter().map(|value| Self { value }).collect()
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
        let mut compactions = 0_u64;
        let mut since_compaction = None;
        for spec in specs {
            for expanded in expand(spec) {
                if expanded["kind"].as_str() == Some("Compaction") {
                    compactions += 1;
                    since_compaction = expanded["since_compaction_tokens"]
                        .as_f64()
                        .or(since_compaction);
                }
                items.push(Arc::new(build_item(&expanded, &session, items.len())));
            }
        }
        let usage = projection::usage::MessageUsage {
            compactions,
            since_compaction,
            ..Default::default()
        };
        ActiveConversation {
            target: OperationTarget::new(
                session.clone(),
                BindingRevision::INITIAL,
                ConnectionEpoch::INITIAL,
            ),
            key: session,
            items: items.into(),
            older_available: false,
            usage: Arc::new(usage),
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

    /// Detailed listings show every child of a group on purpose, so
    /// their largest-row budget is the case's own recorded logical
    /// row count, not the compact budget times a child count (which
    /// made the bound vacuous: 120 times 400 children for large-diff).
    /// Cases without an explicit detailed budget share the compact one.
    pub(crate) fn detailed_max_rows(&self) -> usize {
        self.value["expected"]["detailed_max_rows"]
            .as_u64()
            .map(|rows| rows as usize)
            .unwrap_or_else(|| self.max_rows())
    }
}

fn session_key() -> SessionKey {
    SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_fixture").expect("fixture session"),
    )
}

/// Hard cap on one generator expansion. A corpus mistake above it must
/// fail loudly here instead of silently rendering a shorter transcript
/// than the case describes.
const MAX_EXPANSION: u64 = 10_000;

fn expand(spec: &Value) -> Vec<Value> {
    if let Some(count) = spec["repeat"].as_u64() {
        assert!(
            count <= MAX_EXPANSION,
            "fixture repeat of {count} exceeds the {MAX_EXPANSION} cap"
        );
        let template = &spec["of"];
        return (0..count)
            .map(|index| substitute(template, index))
            .collect();
    }
    vec![substitute(spec, 0)]
}

/// Deterministic server identity for a named fixture server, so two
/// items naming different servers keep distinct qualified session keys
/// while sharing one upstream session id in the same run.
fn server_id_from_name(name: &str) -> ServerId {
    let mut bytes = [0_u8; 16];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (position, byte) in name.bytes().enumerate() {
        hash ^= u64::from(byte).wrapping_add(position as u64);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        bytes[position % 16] ^= (hash >> 32) as u8;
        bytes[(position + 8) % 16] ^= hash as u8;
    }
    ServerId::from_uuid(uuid::Uuid::from_slice(&bytes).expect("sixteen bytes are a UUID"))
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
        "" => ItemStatus::None,
        "Running" => ItemStatus::Running,
        "Completed" => ItemStatus::Completed,
        "Failed" => ItemStatus::Failed,
        "Marker" => ItemStatus::Marker,
        other => panic!("unknown fixture item status `{other}`"),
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
    let diffs: Vec<DiffPreview> = diff_preview(spec).into_iter().collect();
    // A spec naming a `server` keeps the shared upstream session id but
    // qualifies it under that server, so equal raw ids on two servers
    // stay distinct operations instead of collapsing into one key.
    let item_session = match spec["server"].as_str().filter(|name| !name.is_empty()) {
        Some(name) => SessionKey::new(
            server_id_from_name(name),
            SessionId::try_new("ses_fixture").expect("fixture session"),
        ),
        None => session.clone(),
    };
    let mut item = TranscriptItem {
        level: None,
        background: None,
        id: TranscriptItemId::from_encoded(id),
        item: harness_api::ItemId::try_new(item_session.clone(), None, "row").expect("item"),
        session: item_session,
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
        diffs,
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
    // Location, server and staleness are qualifiers on the row heading.
    // Each present part joins with the same separator; an absent part
    // contributes nothing, so a server-only spec never leaves a
    // dangling separator behind.
    let mut parts: Vec<String> = Vec::new();
    if !item.heading.is_empty() {
        parts.push(std::mem::take(&mut item.heading));
    }
    for field in ["location", "server"] {
        let value = text(spec, field);
        if !value.is_empty() {
            parts.push(value);
        }
    }
    if spec["stale"].as_bool() == Some(true) {
        parts.push("stale".to_owned());
    }
    item.heading = parts.join(" · ");
    item
}

/// Test-only stand-in for the adapter's kind assignment: maps the upstream
/// tool name of a literal fixture or test row to its typed kind. Production
/// code never calls this; it reads `ToolCall::kind` directly.
pub(crate) fn tool_kind_for_name(name: &str) -> ToolKind {
    if name.eq_ignore_ascii_case("bash") || name.eq_ignore_ascii_case("shell") {
        ToolKind::Shell
    } else if name.eq_ignore_ascii_case("read") {
        ToolKind::Read
    } else if name.eq_ignore_ascii_case("edit") {
        ToolKind::Edit
    } else if name.eq_ignore_ascii_case("write") {
        ToolKind::Write
    } else if name.eq_ignore_ascii_case("grep") || name.eq_ignore_ascii_case("glob") {
        ToolKind::Search
    } else if name.eq_ignore_ascii_case("task") || name.eq_ignore_ascii_case("agent") {
        ToolKind::Delegate
    } else {
        ToolKind::Other
    }
}

fn build_child(spec: &Value, id: &str) -> ToolChild {
    let body = text(spec, "body");
    let status = match text(spec, "status").as_str() {
        "" => ItemStatus::Completed,
        "Running" => ItemStatus::Running,
        "Failed" => ItemStatus::Failed,
        "Completed" => ItemStatus::Completed,
        other => panic!("unknown fixture child status `{other}`"),
    };
    let diffs: Vec<DiffPreview> = diff_preview(spec).into_iter().collect();
    let name = text(spec, "name");
    ToolChild {
        description: None,
        command: None,
        delegate: None,
        mcp_server: None,
        id: TranscriptItemId::from_encoded(id),
        kind: tool_kind_for_name(&name),
        name,
        label: text(spec, "label"),
        status,
        body,
        diffs,
        todos: None,
        has_full_content: false,
        truncated: false,
    }
}

/// Captures the rows actually painted from a fixture at one size and mode.
#[must_use]
pub(crate) fn capture(
    conversation: &ActiveConversation,
    detailed: CallDetail,
    width: u16,
    height: u16,
) -> Vec<String> {
    let detailed = detailed == presentation::CallDetail::Itemized;
    let mut view = TranscriptView::new();
    view.apply(
        Some(conversation),
        if detailed {
            presentation::CallDetail::Itemized
        } else {
            presentation::CallDetail::Grouped
        },
        &[],
    );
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
                previous_wide = unicode_width::UnicodeWidthStr::width(symbol) == 2;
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
    detailed: CallDetail,
    width: u16,
    height: u16,
) -> Vec<Vec<CapturedCell>> {
    let detailed = detailed == presentation::CallDetail::Itemized;
    let mut view = TranscriptView::new();
    view.apply(
        Some(conversation),
        if detailed {
            presentation::CallDetail::Itemized
        } else {
            presentation::CallDetail::Grouped
        },
        &[],
    );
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

/// Largest single-row layout in the conversation, before clipping.
/// This is the quantity a row budget can meaningfully bound: the
/// transcript total grows legitimately with history size, but one
/// row expanding to hundreds of lines is the wall-of-rows defect.
#[must_use]
pub(crate) fn largest_row_rows(
    conversation: &ActiveConversation,
    detailed: CallDetail,
    width: u16,
) -> usize {
    let detailed = detailed == presentation::CallDetail::Itemized;
    let mut view = TranscriptView::new();
    view.apply(
        Some(conversation),
        if detailed {
            presentation::CallDetail::Itemized
        } else {
            presentation::CallDetail::Grouped
        },
        &[],
    );
    view.largest_row_line_count(width)
}

/// Per-row laid-out line counts for the whole conversation, in order.
#[must_use]
pub(crate) fn row_line_counts(
    conversation: &ActiveConversation,
    detailed: CallDetail,
    width: u16,
) -> Vec<usize> {
    let detailed = detailed == presentation::CallDetail::Itemized;
    let mut view = TranscriptView::new();
    view.apply(
        Some(conversation),
        if detailed {
            presentation::CallDetail::Itemized
        } else {
            presentation::CallDetail::Grouped
        },
        &[],
    );
    view.row_line_counts(width)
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
                previous_wide = unicode_width::UnicodeWidthStr::width(cell.symbol.as_str()) == 2;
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
    use super::expand;
    use super::largest_row_rows;
    use super::row_line_counts;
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
                    // Rendering must not panic at any target size.
                    let _rows = capture(
                        &conversation,
                        if detailed {
                            presentation::CallDetail::Itemized
                        } else {
                            presentation::CallDetail::Grouped
                        },
                        width,
                        height,
                    );
                    // The budget bounds one row's laid-out lines before
                    // clipping, not rows painted inside a height-row
                    // buffer (which cannot exceed the buffer by
                    // construction). Each mode uses its own recorded
                    // logical-row budget for the case; multiplying the
                    // compact budget by a child count made the Detailed
                    // bound vacuous (48,000 lines for large-diff).
                    let largest = largest_row_rows(
                        &conversation,
                        if detailed {
                            presentation::CallDetail::Itemized
                        } else {
                            presentation::CallDetail::Grouped
                        },
                        width,
                    );
                    let bound = if detailed {
                        fixture.detailed_max_rows()
                    } else {
                        fixture.max_rows()
                    };
                    assert!(
                        largest <= bound,
                        "{} largest row laid out {largest} lines, budget {bound} at {width}x{height} (detailed={detailed})",
                        fixture.id()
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
                    let cells = capture_cells(
                        &conversation,
                        if detailed {
                            presentation::CallDetail::Itemized
                        } else {
                            presentation::CallDetail::Grouped
                        },
                        width,
                        height,
                    );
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
                        capture(
                            &conversation,
                            if detailed {
                                presentation::CallDetail::Itemized
                            } else {
                                presentation::CallDetail::Grouped
                            },
                            width,
                            height
                        ),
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
            let rows = capture(
                &conversation,
                presentation::CallDetail::Itemized,
                width,
                height,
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
    fn small_sizes_render_without_panicking_and_agree_between_captures() {
        for fixture in Fixture::all() {
            let conversation = fixture.conversation();
            for (width, height) in [(20_u16, 5_u16), (12, 3)] {
                for detailed in [false, true] {
                    let cells = capture_cells(
                        &conversation,
                        if detailed {
                            presentation::CallDetail::Itemized
                        } else {
                            presentation::CallDetail::Grouped
                        },
                        width,
                        height,
                    );
                    // The two capture paths extract the same painted
                    // content; buffer dimensions are theirs to construct,
                    // so asserting them would prove nothing.
                    assert_eq!(
                        captured_text(&cells),
                        capture(
                            &conversation,
                            if detailed {
                                presentation::CallDetail::Itemized
                            } else {
                                presentation::CallDetail::Grouped
                            },
                            width,
                            height
                        ),
                        "{} at {width}x{height} (detailed={detailed})",
                        fixture.id()
                    );
                }
            }
        }
    }

    fn fixture(id: &str) -> Fixture {
        Fixture::all()
            .into_iter()
            .find(|fixture| fixture.id() == id)
            .unwrap_or_else(|| panic!("fixture `{id}`"))
    }

    #[test]
    fn two_servers_same_id_items_stay_qualified() {
        let conversation = fixture("two-servers-same-id").conversation();
        let items: Vec<_> = conversation.items.iter().collect();
        assert_eq!(items.len(), 2, "one item per named server");
        assert_eq!(
            items[0].session.session(),
            items[1].session.session(),
            "both items carry the same upstream session id"
        );
        assert_ne!(
            items[0].session.server(),
            items[1].session.server(),
            "the loader qualifies each item under its named server"
        );
        assert!(
            items[0].heading.contains("first") && items[1].heading.contains("second"),
            "headings name their servers: {:?}",
            items
                .iter()
                .map(|item| item.heading.as_str())
                .collect::<Vec<_>>()
        );
        let compact = capture(&conversation, presentation::CallDetail::Grouped, 120, 35).join("\n");
        assert!(
            compact.contains("same upstream id on first server"),
            "{compact}"
        );
        assert!(
            compact.contains("same upstream id on second server"),
            "{compact}"
        );
    }

    #[test]
    fn moved_project_heading_carries_the_new_location() {
        let conversation = fixture("moved-project").conversation();
        let heading = conversation
            .items
            .iter()
            .next()
            .expect("moved-project item")
            .heading
            .clone();
        assert_eq!(heading, "/new/path/repo", "the loader carries the location");
        // Shell rows paint their heading, so the location qualifier
        // the loader folds into the heading must reach the buffer:
        for detailed in [false, true] {
            let painted = capture(
                &conversation,
                if detailed {
                    presentation::CallDetail::Itemized
                } else {
                    presentation::CallDetail::Grouped
                },
                120,
                35,
            )
            .join(
                "
",
            );
            assert!(
                painted.contains("/new/path/repo") && painted.contains("resume after move"),
                "detailed={detailed} painted output must group the row under its new location:
{painted}"
            );
        }
    }

    #[test]
    fn stale_offline_heading_carries_the_stale_label() {
        let conversation = fixture("stale-offline-snapshot").conversation();
        let heading = conversation
            .items
            .iter()
            .next()
            .expect("stale-offline item")
            .heading
            .clone();
        assert_eq!(heading, "stale", "the loader carries the stale label");
        for detailed in [false, true] {
            let painted = capture(
                &conversation,
                if detailed {
                    presentation::CallDetail::Itemized
                } else {
                    presentation::CallDetail::Grouped
                },
                120,
                35,
            )
            .join(
                "
",
            );
            assert!(
                painted.contains("stale") && painted.contains("offline"),
                "detailed={detailed} painted output must carry the stale label:
{painted}"
            );
        }
    }

    #[test]
    fn compaction_case_counts_the_compaction_and_post_reset_usage() {
        let conversation = fixture("usage-before-after-compaction").conversation();
        assert_eq!(
            conversation.usage.compactions, 1,
            "one completed compaction"
        );
        assert_eq!(
            conversation.usage.since_compaction,
            Some(3000.0),
            "post-compaction context is the small reset figure, not a lifetime total"
        );
        // Painted behaviour, not just the loader fields: the transcript
        // paints the compaction and the post-reset reply, and the
        // production usage popup lines render the cumulative
        // since-compaction figure from the same conversation usage.
        for detailed in [false, true] {
            let painted = capture(
                &conversation,
                if detailed {
                    presentation::CallDetail::Itemized
                } else {
                    presentation::CallDetail::Grouped
                },
                120,
                35,
            )
            .join(
                "
",
            );
            assert!(
                painted.contains("Compacted") && painted.contains("after compaction"),
                "detailed={detailed} painted output:
{painted}"
            );
        }
        let snapshot = projection::usage::UsageSnapshot {
            lifetime: harness_api::Usage::default(),
            cost: None,
            context: projection::usage::Context::Unknown,
            messages: (*conversation.usage).clone(),
            loaded_only: false,
            stale: false,
        };
        let usage_text = margarita_ui::usage::lines(&snapshot)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        assert!(
            usage_text.contains("Since compac") && usage_text.contains("3,000 tokens"),
            "painted usage popup must render the reset figure (its key column clips long keys):
{usage_text}"
        );
    }

    #[test]
    fn ten_thousand_messages_resolve_every_row_and_paint_the_middle() {
        let fixture = fixture("ten-thousand-short-messages");
        let conversation = fixture.conversation();
        assert_eq!(
            conversation.items.len(),
            10_000,
            "the case loads every message"
        );
        for detailed in [false, true] {
            let bound = if detailed {
                fixture.detailed_max_rows()
            } else {
                fixture.max_rows()
            };
            // Source-lookup guard over the full history, run in the
            // default suite: every one of the 10,000 rows must resolve
            // its source item (a missed lookup lays out as zero lines)
            // and stay inside the per-row budget. An O(n) rescan per row
            // would make this pass very slowly rather than fail, so the
            // painted check below is the correctness half of the guard.
            let counts = row_line_counts(
                &conversation,
                if detailed {
                    presentation::CallDetail::Itemized
                } else {
                    presentation::CallDetail::Grouped
                },
                80,
            );
            assert_eq!(counts.len(), 10_000, "every message became a row");
            assert!(
                counts.iter().all(|&lines| (1..=bound).contains(&lines)),
                "detailed={detailed} row line counts left the 1..={bound} budget"
            );
            let rows = capture(
                &conversation,
                if detailed {
                    presentation::CallDetail::Itemized
                } else {
                    presentation::CallDetail::Grouped
                },
                80,
                30_000,
            );
            for marker in ["short 00", "short 5000", "short 9999"] {
                assert!(
                    rows.iter().any(|row| row.contains(marker)),
                    "detailed={detailed} did not paint the row for {marker}",
                );
            }
        }
    }

    #[test]
    #[should_panic(expected = "exceeds the 10000 cap")]
    fn loader_rejects_an_over_cap_repeat() {
        drop(expand(
            &serde_json::json!({"repeat": 10_001, "of": {"kind": "UserText"}}),
        ));
    }

    #[test]
    #[should_panic(expected = "unknown fixture item status")]
    fn loader_rejects_an_unknown_item_status() {
        let expanded = expand(&serde_json::json!(
            {"kind": "UserText", "status": "Bogus", "body": "x"}
        ));
        let session = super::session_key();
        drop(super::build_item(&expanded[0], &session, 0));
    }

    #[test]
    fn detailed_mode_exposes_child_results_that_compact_hides() {
        let fixture = Fixture::all()
            .into_iter()
            .find(|fixture| fixture.id() == "many-reads-live-call")
            .expect("fixture");
        let conversation = fixture.conversation();
        let compact = capture(&conversation, presentation::CallDetail::Grouped, 120, 35).join("\n");
        let detailed =
            capture(&conversation, presentation::CallDetail::Itemized, 120, 35).join("\n");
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
            let compact = capture(&conversation, presentation::CallDetail::Grouped, 120, 35).join(
                "
",
            );
            let detailed = capture(&conversation, presentation::CallDetail::Itemized, 120, 35)
                .join(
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
