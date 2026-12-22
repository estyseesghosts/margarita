//! Phase 0 referee tests for unconfirmed transcript defects.
//!
//! Each asserts the correct behavior and is ignored with its deficiency id,
//! so the suite stays green until the owning phase fixes the cause. Running
//! one by name with `--ignored` reproduces the defect. The D1 referee lives
//! in the binary crate (`src/app/shell/replay_referee_tests.rs`) because it
//! targets the app's snapshot gate, which is not reachable from an
//! integration test.

mod replay;

use std::sync::Arc;

use projection::DiffLine;
use projection::DiffLineKind;
use projection::DiffPreview;
use projection::ItemKind;
use projection::ItemStatus;
use projection::MarkerKind;
use projection::ToolChild;
use projection::TranscriptItem;
use projection::TranscriptItemId;
use protocol_v2::EventEnvelope;
use serde_json::json;
use serde_json::Value;

fn session() -> identity::SessionKey {
    replay::session_key()
}

fn envelope(id: &str, kind: &str, data: &Value) -> EventEnvelope {
    serde_json::from_value(json!({ "id": id, "type": kind, "data": data }))
        .expect("fixture envelope is well formed")
}

/// A numbered patch as OpenCode's edit tool reports it in
/// `metadata.files[].patch`.
const EDIT_PATCH: &str = "Index: src/a.rs
===================================================================
--- src/a.rs
+++ src/a.rs
@@ -10,3 +10,4 @@
 context
-removed
+added one
+added two";

fn edit_with_files_trace() -> replay::OpencodeTrace {
    let message = "msg_asst_a5";
    let call = "call_a5";
    let events = vec![
        envelope(
            "evt_a5_1",
            "session.tool.input.started",
            &json!({ "sessionID": "ses_replay", "assistantMessageID": message, "id": call, "name": "edit" }),
        ),
        envelope(
            "evt_a5_2",
            "session.tool.called",
            &json!({
                "sessionID": "ses_replay",
                "assistantMessageID": message,
                "id": call,
                "input": { "path": "src/a.rs", "oldString": "removed", "newString": "added one\nadded two" },
                "executed": true
            }),
        ),
        envelope(
            "evt_a5_3",
            "session.tool.progress",
            &json!({
                "sessionID": "ses_replay",
                "assistantMessageID": message,
                "id": call,
                "metadata": {
                    "files": [{
                        "file": "src/a.rs",
                        "patch": EDIT_PATCH,
                        "status": "modified",
                        "additions": 2,
                        "deletions": 1
                    }]
                }
            }),
        ),
        envelope(
            "evt_a5_4",
            "session.tool.success",
            &json!({
                "sessionID": "ses_replay",
                "assistantMessageID": message,
                "id": call,
                "content": [{ "type": "text", "text": "Edited src/a.rs" }],
                "executed": true
            }),
        ),
    ];
    replay::OpencodeTrace {
        name: "referee-a5".to_owned(),
        events,
        history: Vec::new(),
    }
}

#[test]
fn an_edit_with_files_metadata_renders_a_numbered_diff() {
    let replayed = replay::replay_opencode(&edit_with_files_trace());
    let text = replay::capture(&replayed.active, false, (120, 35));
    assert!(
        text.contains("11  - removed"),
        "the removed line must carry its old line number, buffer:\n{text}"
    );
    assert!(
        text.contains("11  + added one"),
        "the first added line must carry its new line number, buffer:\n{text}"
    );
    assert!(
        text.contains("12  + added two"),
        "the second added line must carry its new line number, buffer:\n{text}"
    );
}

fn diff_line(text: &str) -> DiffLine {
    DiffLine {
        kind: DiffLineKind::Add,
        text: text.to_owned(),
        old_line: None,
        new_line: Some(1),
    }
}

fn edit_group(id: &str, child: &str, line: &str, revision: u64) -> Arc<TranscriptItem> {
    let session = session();
    Arc::new(TranscriptItem {
        level: None,
        background: None,
        id: TranscriptItemId::from_encoded(id),
        item: harness_api::ItemId::try_new(session.clone(), None, id).expect("item id"),
        session: session.clone(),
        message: None,
        kind: ItemKind::ToolGroup,
        content_rev: revision,
        heading: String::new(),
        body: String::new(),
        status: ItemStatus::Completed,
        has_full_content: false,
        truncated: false,
        shell_id: None,
        model: None,
        children: vec![ToolChild {
            description: None,
            command: None,
            delegate: None,
            mcp_server: None,
            id: TranscriptItemId::from_encoded(child),
            name: "edit".to_owned(),
            kind: harness_api::ToolKind::Edit,
            label: "Edit src/a.rs".to_owned(),
            status: ItemStatus::Completed,
            body: String::new(),
            diffs: vec![DiffPreview {
                path: Some("src/a.rs".to_owned()),
                lines: vec![diff_line(line)],
                additions: 1,
                deletions: 0,
                hidden: 0,
                numbered: false,
            }],
            todos: None,
            has_full_content: false,
            truncated: false,
        }],
        diffs: Vec::new(),
        created_ms: None,
        duration_ms: None,
        exit_code: None,
        shell_end: None,
        marker: None,
    })
}

fn marker_item() -> Arc<TranscriptItem> {
    let session = session();
    Arc::new(TranscriptItem {
        level: None,
        background: None,
        id: TranscriptItemId::from_encoded("item-marker"),
        item: harness_api::ItemId::try_new(session.clone(), None, "row-marker").expect("item id"),
        session,
        message: None,
        kind: ItemKind::Marker,
        content_rev: 2,
        heading: String::new(),
        body: "Interrupted".to_owned(),
        status: ItemStatus::Marker,
        has_full_content: false,
        truncated: false,
        shell_id: None,
        model: None,
        children: Vec::new(),
        diffs: Vec::new(),
        created_ms: None,
        duration_ms: None,
        exit_code: None,
        shell_end: None,
        marker: Some(MarkerKind::Interrupted),
    })
}

#[test]
#[ignore = "F3: canonical order [Tool A, Marker M, Tool B] is preserved in the buffer"]
fn a_marker_between_tools_keeps_its_canonical_order() {
    let active = replay::conversation(&[
        edit_group("item-a", "child-a", "+ first-tool-line", 1),
        marker_item(),
        edit_group("item-b", "child-b", "+ second-tool-line", 3),
    ]);
    let text = replay::capture(&active, true, (120, 35));
    let position = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} did not paint, buffer:\n{text}"))
    };
    let first = position("first-tool-line");
    let marker = position("Interrupted");
    let second = position("second-tool-line");
    assert!(
        first < marker && marker < second,
        "canonical order Tool A, Marker M, Tool B must survive presentation, buffer:\n{text}"
    );
}
