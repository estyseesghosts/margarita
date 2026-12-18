//! Scroll-anchor tests across streaming growth, a resize and a group change.
//!
//! The reader scrolls away from the tail, then the conversation changes
//! underneath. The anchor is asserted by canonical part id and line offset,
//! the two fields a restored position is made of.

mod replay;

use serde_json::Value;

use protocol_v2::EventEnvelope;

/// One assistant text row, long enough to wrap at the narrow size.
fn assistant_row(index: usize) -> Value {
    serde_json::json!({
        "type": "assistant",
        "id": format!("msg_scroll_{index:03}"),
        "time": { "created": 1_730_000_000_000_i64 + index as i64 },
        "agent": null,
        "model": null,
        "content": [{
            "type": "text",
            "text": format!("message {index:03}: the quick brown fox jumps over the lazy dog while the pipeline keeps painting")
        }],
        "rawFinish": null,
        "error": null,
        "cost": null,
        "tokens": null
    })
}

/// One assistant tool row whose state the caller chooses, to re-form a group.
fn tool_row(state: &Value) -> Value {
    serde_json::json!({
        "type": "assistant",
        "id": "msg_scroll_tool",
        "time": { "created": 1_730_000_001_000_i64 },
        "agent": null,
        "model": null,
        "content": [{
            "type": "tool",
            "id": "call_scroll_1",
            "name": "bash",
            "executed": true,
            "time": { "created": 1_730_000_001_100_i64 },
            "state": state
        }],
        "rawFinish": null,
        "error": null,
        "cost": null,
        "tokens": null
    })
}

/// A trace of `count` text rows plus one tool row in the given state.
fn trace(count: usize, tool_state: &Value) -> replay::OpencodeTrace {
    let mut history: Vec<Value> = (0..count).map(assistant_row).collect();
    history.push(tool_row(tool_state));
    replay::OpencodeTrace {
        name: "scroll".to_owned(),
        events: Vec::<EventEnvelope>::new(),
        history,
    }
}

fn running() -> Value {
    serde_json::json!({
        "status": "running",
        "input": { "command": "cargo test" },
        "metadata": { "output": "running\n" }
    })
}

fn failed() -> Value {
    serde_json::json!({
        "status": "error",
        "input": { "command": "cargo test" },
        "error": { "type": "tool", "message": "exit status 1" },
        "metadata": { "output": "failed\n" }
    })
}

fn completed() -> Value {
    serde_json::json!({
        "status": "completed",
        "input": { "command": "cargo test" },
        "metadata": { "output": "ok\n" },
        "content": [{ "type": "text", "text": "ok" }]
    })
}

#[test]
fn the_anchor_survives_growth_a_resize_and_a_group_change() {
    let base = replay::replay_opencode(&trace(30, &running()));
    let mut view = margarita_transcript::TranscriptView::new();
    view.apply(Some(&base.active), presentation::CallDetail::Grouped, &[]);
    drop(replay::render(&mut view, (80, 24)));
    view.scroll(20, 80, 24);
    let before = view.scroll_position().expect("scrolled away from the tail");

    // Streaming growth: one more row arrives at the end.
    let grown = replay::replay_opencode(&trace(31, &running()));
    view.apply(Some(&grown.active), presentation::CallDetail::Grouped, &[]);
    drop(replay::render(&mut view, (80, 24)));
    let after_growth = view.scroll_position().expect("still anchored after growth");
    assert_eq!(
        after_growth.part, before.part,
        "growth moved the anchored part"
    );
    assert_eq!(
        after_growth.line_offset, before.line_offset,
        "growth moved the line offset"
    );

    // Resize: the same conversation at the wide size.
    drop(replay::render(&mut view, (120, 35)));
    let after_resize = view.scroll_position().expect("still anchored after resize");
    assert_eq!(
        after_resize.part, before.part,
        "resize moved the anchored part"
    );
    assert_eq!(
        after_resize.line_offset, before.line_offset,
        "resize moved the line offset"
    );

    // Group change: the running tool settles as failed, which re-forms
    // its group below the anchor.
    let changed = replay::replay_opencode(&trace(31, &failed()));
    view.apply(
        Some(&changed.active),
        presentation::CallDetail::Grouped,
        &[],
    );
    drop(replay::render(&mut view, (120, 35)));
    let after_group = view
        .scroll_position()
        .expect("still anchored after a group change");
    assert_eq!(
        after_group.part, before.part,
        "a group change below the anchor moved it"
    );
    assert_eq!(
        after_group.line_offset, before.line_offset,
        "a group change below the anchor moved the line offset"
    );

    // And the settled group itself is still reachable: no silent reset.
    let settled = replay::replay_opencode(&trace(31, &completed()));
    view.apply(
        Some(&settled.active),
        presentation::CallDetail::Grouped,
        &[],
    );
    drop(replay::render(&mut view, (120, 35)));
    assert!(
        view.scroll_position().is_some(),
        "the view lost its anchor entirely"
    );
}
