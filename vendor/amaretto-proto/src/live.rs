//! Live frames and the daemon's accumulated live state (tasks I-05,
//! I-06 and D-16).
//!
//! `LiveState` is the fold of every live frame since the last commit.
//! The fold lives here, in the shared crate, so the daemon and the
//! client keep identical copies and cannot drift apart. Live state
//! is never stored in SQLite.

use crate::events::{ASSISTANT_MESSAGE, Event, TOOL_RESULT, TURN_ENDED};
use serde::{Deserialize, Serialize};

/// Maximum retained text per streamed block (256 KiB).
pub const MAX_BLOCK_TEXT_BYTES: usize = 256 * 1024;
/// Maximum retained output tail per running tool (4 KiB).
pub const MAX_TOOL_TAIL_BYTES: usize = 4 * 1024;
/// Maximum distinct streamed blocks retained in LiveState.
/// Each block can hold MAX_BLOCK_TEXT_BYTES, so an uncapped
/// block count let a hostile core grow memory without bound
/// (~256 KiB per distinct block index); oldest blocks drop,
/// like task activities.
pub const MAX_LIVE_BLOCKS: usize = 64;
/// Maximum distinct running tools retained in LiveState, on
/// the same terms as MAX_LIVE_BLOCKS.
pub const MAX_LIVE_TOOLS: usize = 64;

/// One ephemeral live frame inside a `live` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveFrame {
    /// Activity line text; `null` clears it.
    #[serde(rename = "activity")]
    Activity {
        /// Activity text, or `None` to clear.
        text: Option<String>,
    },
    /// A new model response begins.
    #[serde(rename = "stream.start")]
    StreamStart {
        /// Id of the assistant message this stream will commit as;
        /// the committed `assistant-message` carries the same id.
        /// Absent on frames from cores that predate message identity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    /// A delta of one content block. For `tool_use`, `text` is
    /// partial JSON.
    #[serde(rename = "stream.delta")]
    StreamDelta {
        /// Position of the block in the committed assistant message's
        /// `content` array (the IR position), not the provider's own
        /// block index: dropped empty or unsupported blocks shift the
        /// provider's numbering but not this one.
        block_index: u32,
        /// `text`, `thinking` or `tool_use`.
        block_type: String,
        /// The appended text.
        text: String,
        /// Tool name for `tool_use` blocks, else `null`.
        #[serde(default)]
        tool_name: Option<String>,
        /// Id of the tool call a `tool_use` block streams. Equals the
        /// `tool_call_id` of the committed call and of `tool-started`.
        /// Absent on text and thinking blocks, and on frames from cores
        /// that predate it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
    },
    /// Discard everything since `stream.start` (used on retry).
    #[serde(rename = "stream.reset")]
    StreamReset,
    /// Output of a running tool, created by the daemon itself from
    /// `proc.out` when `ui_tool_call_id` is set. The core never
    /// sends this.
    #[serde(rename = "tool.output")]
    ToolOutput {
        /// The tool call being run.
        tool_call_id: String,
        /// Output chunk (UTF-8, lossily decoded by the daemon).
        data: String,
    },
    /// Activity of one background task (CT-08). `text` null clears it.
    #[serde(rename = "task.activity")]
    TaskActivity {
        /// Task id.
        task: String,
        /// Activity text, or `None` to clear.
        text: Option<String>,
    },
    /// A compaction of the session's context has started. The committed
    /// `compaction` event (or [`LiveFrame::CompactionFailed`]) settles it.
    #[serde(rename = "compaction.started")]
    CompactionStarted,
    /// A compaction failed. `reason` is the bare cause, without the notice
    /// prefix the daemon's `notice` frame carries.
    #[serde(rename = "compaction.failed")]
    CompactionFailed {
        /// The bare cause of the failure.
        reason: String,
    },
}

/// Maximum task activity entries kept in [`LiveState`].
pub const MAX_TASK_ACTIVITIES: usize = 8;

/// One task activity entry inside [`LiveState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTask {
    /// Task id.
    pub task: String,
    /// Activity text.
    pub text: String,
}

/// One accumulated streamed block inside [`LiveState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveBlock {
    /// Index of the block within the response.
    pub block_index: u32,
    /// `text`, `thinking` or `tool_use`.
    pub block_type: String,
    /// Accumulated text (capped at [`MAX_BLOCK_TEXT_BYTES`]).
    pub text: String,
    /// Tool name for `tool_use` blocks, else `null`.
    #[serde(default)]
    pub tool_name: Option<String>,
    /// Id of the tool call a `tool_use` block streams, the same id the
    /// committed call carries. Absent on text and thinking blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// One running tool's output tail inside [`LiveState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTool {
    /// The tool call being run.
    pub tool_call_id: String,
    /// Last output, capped at [`MAX_TOOL_TAIL_BYTES`].
    pub tail: String,
}

/// The daemon's accumulation of live frames since the last commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveState {
    /// Current activity line, if any.
    #[serde(default)]
    pub activity: Option<String>,
    /// Identity of the in-flight response, set by `stream.start` and
    /// cleared when it commits or resets. Absent from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Streamed blocks of the in-flight response, in arrival order.
    #[serde(default)]
    pub blocks: Vec<LiveBlock>,
    /// Running tools' output tails.
    #[serde(default)]
    pub tools: Vec<LiveTool>,
    /// Background task activity lines, capped at
    /// [`MAX_TASK_ACTIVITIES`] (CT-08).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<LiveTask>,
}

/// Keeps the last `max_bytes` of `text`, snapped forward to a UTF-8
/// character boundary.
fn cap_tail(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Folds one live frame into `state` (task D-16 rules, applied in
/// order). Blocks are capped at 256 KiB (keeping the tail, prefixed
/// with `…`); tool tails at 4 KiB.
pub fn fold(state: &mut LiveState, frame: &LiveFrame) {
    match frame {
        LiveFrame::Activity { text } => {
            state.activity.clone_from(text);
        }
        LiveFrame::StreamStart { message_id } => {
            state.blocks.clear();
            state.message_id.clone_from(message_id);
        }
        LiveFrame::StreamReset => {
            state.blocks.clear();
            state.message_id = None;
        }
        LiveFrame::StreamDelta {
            block_index,
            block_type,
            text,
            tool_name,
            tool_call_id,
        } => {
            let pos = match state
                .blocks
                .iter()
                .position(|block| block.block_index == *block_index)
            {
                Some(pos) => pos,
                None => {
                    if state.blocks.len() >= MAX_LIVE_BLOCKS {
                        state.blocks.remove(0);
                    }
                    state.blocks.push(LiveBlock {
                        block_index: *block_index,
                        block_type: block_type.clone(),
                        text: String::new(),
                        tool_name: tool_name.clone(),
                        tool_call_id: tool_call_id.clone(),
                    });
                    state.blocks.len() - 1
                }
            };
            let block = &mut state.blocks[pos];
            if block.tool_name.is_none() {
                block.tool_name.clone_from(tool_name);
            }
            if block.tool_call_id.is_none() {
                block.tool_call_id.clone_from(tool_call_id);
            }
            block.text.push_str(text);
            if block.text.len() > MAX_BLOCK_TEXT_BYTES {
                let tail = cap_tail(&block.text, MAX_BLOCK_TEXT_BYTES).to_owned();
                block.text = format!("\u{2026}{tail}");
            }
        }
        LiveFrame::ToolOutput { tool_call_id, data } => {
            let pos = match state
                .tools
                .iter()
                .position(|tool| tool.tool_call_id == *tool_call_id)
            {
                Some(pos) => pos,
                None => {
                    if state.tools.len() >= MAX_LIVE_TOOLS {
                        state.tools.remove(0);
                    }
                    state.tools.push(LiveTool {
                        tool_call_id: tool_call_id.clone(),
                        tail: String::new(),
                    });
                    state.tools.len() - 1
                }
            };
            let tool = &mut state.tools[pos];
            tool.tail.push_str(data);
            if tool.tail.len() > MAX_TOOL_TAIL_BYTES {
                tool.tail = cap_tail(&tool.tail, MAX_TOOL_TAIL_BYTES).to_owned();
            }
        }
        // Compaction is settled by the committed event, not by the streamed
        // state, so these frames leave the accumulated live state unchanged.
        LiveFrame::CompactionStarted | LiveFrame::CompactionFailed { .. } => {}
        LiveFrame::TaskActivity { task, text } => {
            state.tasks.retain(|entry| entry.task != *task);
            if let Some(text) = text {
                if state.tasks.len() >= MAX_TASK_ACTIVITIES {
                    state.tasks.remove(0);
                }
                state.tasks.push(LiveTask {
                    task: task.clone(),
                    text: text.clone(),
                });
            }
        }
    }
}

/// Applies an event's clearing side effects to live state (task
/// D-10): an `assistant-message` clears blocks and activity, a
/// `tool-result` drops that tool's tail, and `turn-ended` clears
/// everything.
pub fn on_event(state: &mut LiveState, event: &Event) {
    match event.kind.as_str() {
        ASSISTANT_MESSAGE => {
            state.blocks.clear();
            state.activity = None;
            state.message_id = None;
        }
        TOOL_RESULT => {
            // Lenient extraction (the daemon does not validate
            // IR, D-10): a payload without a string tool_call_id
            // simply clears nothing.
            if let Some(tool_call_id) = event
                .payload
                .get("tool_call_id")
                .and_then(serde_json::Value::as_str)
            {
                state.tools.retain(|tool| tool.tool_call_id != tool_call_id);
            }
        }
        TURN_ENDED => {
            state.activity = None;
            state.blocks.clear();
            state.tools.clear();
            state.tasks.clear();
            state.message_id = None;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prop_assert;

    fn delta(index: u32, text: &str) -> LiveFrame {
        LiveFrame::StreamDelta {
            block_index: index,
            block_type: "text".to_owned(),
            text: text.to_owned(),
            tool_name: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn interleaved_blocks_accumulate_independently() {
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::StreamStart {
                message_id: Some("m-1".to_owned()),
            },
        );
        fold(&mut state, &delta(0, "hel"));
        fold(&mut state, &delta(1, "thi"));
        fold(&mut state, &delta(0, "lo"));
        assert_eq!(state.blocks.len(), 2);
        assert_eq!(state.blocks[0].text, "hello");
        assert_eq!(state.blocks[1].text, "thi");
    }

    #[test]
    fn stream_reset_discards_the_first_attempt() {
        let mut state = LiveState::default();
        fold(&mut state, &delta(0, "first attempt"));
        fold(&mut state, &LiveFrame::StreamReset);
        assert!(state.blocks.is_empty());
        fold(&mut state, &delta(0, "second"));
        assert_eq!(state.blocks[0].text, "second");
    }

    #[test]
    fn stream_start_sets_message_id_and_reset_clears_it() {
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::StreamStart {
                message_id: Some("m-1".to_owned()),
            },
        );
        assert_eq!(state.message_id.as_deref(), Some("m-1"));
        fold(&mut state, &LiveFrame::StreamReset);
        assert_eq!(state.message_id, None);
    }

    #[test]
    fn stream_start_without_message_id_clears_the_previous_one() {
        // A core that predates message identity sends a bare
        // stream.start; the previous response's id must not survive.
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::StreamStart {
                message_id: Some("m-1".to_owned()),
            },
        );
        fold(&mut state, &LiveFrame::StreamStart { message_id: None });
        assert_eq!(state.message_id, None);
    }

    #[test]
    fn stream_start_without_message_id_still_parses() {
        // Backward compatibility: the pre-Z1 frame has no message_id.
        let frame: LiveFrame = serde_json::from_value(serde_json::json!({"kind": "stream.start"}))
            .expect("parse old stream.start");
        assert_eq!(frame, LiveFrame::StreamStart { message_id: None });
    }

    #[test]
    fn activity_set_and_clear() {
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::Activity {
                text: Some("working".to_owned()),
            },
        );
        assert_eq!(state.activity.as_deref(), Some("working"));
        fold(&mut state, &LiveFrame::Activity { text: None });
        assert_eq!(state.activity, None);
    }

    #[test]
    fn block_text_is_capped_with_ellipsis_prefix() {
        let mut state = LiveState::default();
        fold(&mut state, &delta(0, &"a".repeat(300 * 1024)));
        let text = &state.blocks[0].text;
        assert!(text.starts_with('\u{2026}'));
        assert!(text.len() <= MAX_BLOCK_TEXT_BYTES + 3);
        assert!(text.ends_with("aaa"));
    }

    #[test]
    fn tool_output_tail_is_capped_at_4kib() {
        let mut state = LiveState::default();
        for _ in 0..100 {
            fold(
                &mut state,
                &LiveFrame::ToolOutput {
                    tool_call_id: "toolu_1".to_owned(),
                    data: "0123456789".repeat(10),
                },
            );
        }
        let tail = &state.tools[0].tail;
        assert!(tail.len() <= MAX_TOOL_TAIL_BYTES);
        assert!(tail.ends_with('9'));
    }

    #[test]
    fn distinct_blocks_and_tools_are_capped() {
        // Regression (b5 P2): per-entry text was capped but the
        // distinct block/tool counts were not, so many distinct
        // indexes grew state without bound.
        let mut state = LiveState::default();
        for index in 0..(MAX_LIVE_BLOCKS as u32 + 10) {
            fold(&mut state, &delta(index, "x"));
        }
        assert_eq!(state.blocks.len(), MAX_LIVE_BLOCKS);
        assert_eq!(state.blocks[0].block_index, 10, "oldest dropped");
        assert_eq!(
            state.blocks.last().expect("newest").block_index,
            (MAX_LIVE_BLOCKS + 9) as u32
        );
        for index in 0..(MAX_LIVE_TOOLS + 10) {
            fold(
                &mut state,
                &LiveFrame::ToolOutput {
                    tool_call_id: format!("toolu_{index}"),
                    data: "y".to_owned(),
                },
            );
        }
        assert_eq!(state.tools.len(), MAX_LIVE_TOOLS);
        assert_eq!(state.tools[0].tool_call_id, "toolu_10", "oldest dropped");
    }

    #[test]
    fn assistant_message_clears_blocks_and_activity() {
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::StreamStart {
                message_id: Some("m-1".to_owned()),
            },
        );
        fold(&mut state, &delta(0, "partial"));
        fold(
            &mut state,
            &LiveFrame::Activity {
                text: Some("working".to_owned()),
            },
        );
        let event = Event {
            seq: 1,
            ts: "2026-12-08T22:41:07.123Z".to_owned(),
            kind: ASSISTANT_MESSAGE.to_owned(),
            payload: serde_json::json!({}),
        };
        on_event(&mut state, &event);
        assert!(state.blocks.is_empty());
        assert_eq!(state.activity, None);
        assert_eq!(state.message_id, None, "a commit consumes the identity");
    }

    #[test]
    fn tool_result_drops_only_that_tool() {
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::ToolOutput {
                tool_call_id: "toolu_1".to_owned(),
                data: "out".to_owned(),
            },
        );
        fold(
            &mut state,
            &LiveFrame::ToolOutput {
                tool_call_id: "toolu_2".to_owned(),
                data: "out".to_owned(),
            },
        );
        let event = Event {
            seq: 2,
            ts: "2026-12-08T22:41:07.123Z".to_owned(),
            kind: TOOL_RESULT.to_owned(),
            payload: serde_json::json!({
                "tool_call_id": "toolu_1", "name": "shell", "content": "ok",
                "is_error": false,
                "ui": { "summary": "exit 0", "body_kind": "none", "body": "" },
            }),
        };
        on_event(&mut state, &event);
        assert_eq!(state.tools.len(), 1);
        assert_eq!(state.tools[0].tool_call_id, "toolu_2");
    }

    #[test]
    fn turn_ended_clears_everything() {
        let mut state = LiveState {
            activity: Some("working".to_owned()),
            message_id: Some("m-1".to_owned()),
            blocks: vec![LiveBlock {
                block_index: 0,
                block_type: "text".to_owned(),
                text: "x".to_owned(),
                tool_name: None,
                tool_call_id: None,
            }],
            tools: vec![LiveTool {
                tool_call_id: "t".to_owned(),
                tail: "y".to_owned(),
            }],
            tasks: Vec::new(),
        };
        let event = Event {
            seq: 3,
            ts: "2026-12-08T22:41:07.123Z".to_owned(),
            kind: TURN_ENDED.to_owned(),
            payload: serde_json::json!({}),
        };
        on_event(&mut state, &event);
        assert_eq!(state, LiveState::default());
    }

    #[test]
    fn task_activity_sets_clears_and_caps() {
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::TaskActivity {
                task: "t-1".to_owned(),
                text: Some("reading".to_owned()),
            },
        );
        fold(
            &mut state,
            &LiveFrame::TaskActivity {
                task: "t-1".to_owned(),
                text: Some("writing".to_owned()),
            },
        );
        assert_eq!(state.tasks.len(), 1);
        assert_eq!(state.tasks[0].text, "writing");
        fold(
            &mut state,
            &LiveFrame::TaskActivity {
                task: "t-1".to_owned(),
                text: None,
            },
        );
        assert!(state.tasks.is_empty());
        for index in 0..10 {
            fold(
                &mut state,
                &LiveFrame::TaskActivity {
                    task: format!("t-{index}"),
                    text: Some("busy".to_owned()),
                },
            );
        }
        assert_eq!(state.tasks.len(), MAX_TASK_ACTIVITIES);
        assert_eq!(state.tasks[0].task, "t-2", "oldest dropped");

        let frame = serde_json::to_value(LiveFrame::TaskActivity {
            task: "t-1".to_owned(),
            text: None,
        })
        .expect("serialise");
        assert_eq!(frame["kind"], "task.activity");
        assert_eq!(frame["text"], serde_json::Value::Null);

        let event = Event {
            seq: 3,
            ts: "2026-12-08T22:41:07.123Z".to_owned(),
            kind: TURN_ENDED.to_owned(),
            payload: serde_json::json!({}),
        };
        on_event(&mut state, &event);
        assert!(state.tasks.is_empty());
    }

    #[test]
    fn live_frame_wire_names() {
        let frame = LiveFrame::StreamDelta {
            block_index: 2,
            block_type: "tool_use".to_owned(),
            text: "{\"command\":".to_owned(),
            tool_name: Some("shell".to_owned()),
            tool_call_id: Some("toolu_abc".to_owned()),
        };
        let value = serde_json::to_value(&frame).expect("serialise");
        assert_eq!(value["kind"], "stream.delta");
        assert_eq!(value["tool_name"], "shell");
        assert_eq!(value["tool_call_id"], "toolu_abc");
        let back: LiveFrame = serde_json::from_value(value).expect("parse");
        assert_eq!(back, frame);

        let start = serde_json::to_value(LiveFrame::StreamStart {
            message_id: Some("m-1".to_owned()),
        })
        .expect("serialise");
        assert_eq!(start["kind"], "stream.start");
        assert_eq!(start["message_id"], "m-1");
        let reset = serde_json::to_value(LiveFrame::StreamReset).expect("serialise");
        assert_eq!(reset["kind"], "stream.reset");
        let cleared = serde_json::to_value(LiveFrame::Activity { text: None }).expect("serialise");
        assert_eq!(cleared["text"], serde_json::Value::Null);
    }

    #[test]
    fn stream_delta_tool_call_id_round_trips_with_and_without_it() {
        // With the field: serialised under its own key and parsed back.
        let with = LiveFrame::StreamDelta {
            block_index: 0,
            block_type: "tool_use".to_owned(),
            text: String::new(),
            tool_name: Some("shell".to_owned()),
            tool_call_id: Some("toolu_abc".to_owned()),
        };
        let value = serde_json::to_value(&with).expect("serialise");
        assert_eq!(value["tool_call_id"], "toolu_abc");
        let back: LiveFrame = serde_json::from_value(value).expect("parse");
        assert_eq!(back, with);

        // Without it (a pre-change core, or a text block): the key is
        // omitted, and the old wire shape still parses to None.
        let without = delta(0, "hi");
        let value = serde_json::to_value(&without).expect("serialise");
        assert!(value.get("tool_call_id").is_none());
        let old: LiveFrame = serde_json::from_value(serde_json::json!({
            "kind": "stream.delta",
            "block_index": 0,
            "block_type": "text",
            "text": "hi",
        }))
        .expect("parse old stream.delta");
        assert_eq!(old, without);
    }

    #[test]
    fn fold_keeps_the_tool_call_id_on_the_block() {
        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::StreamDelta {
                block_index: 1,
                block_type: "tool_use".to_owned(),
                text: String::new(),
                tool_name: Some("shell".to_owned()),
                tool_call_id: Some("toolu_abc".to_owned()),
            },
        );
        // A later partial-JSON delta without the id must not erase it.
        fold(
            &mut state,
            &LiveFrame::StreamDelta {
                block_index: 1,
                block_type: "tool_use".to_owned(),
                text: "{\"command\":\"ls\"}".to_owned(),
                tool_name: None,
                tool_call_id: None,
            },
        );
        assert_eq!(state.blocks.len(), 1);
        assert_eq!(state.blocks[0].tool_call_id.as_deref(), Some("toolu_abc"));
        // And the identity survives a snapshot round-trip.
        let back: LiveState =
            serde_json::from_value(serde_json::to_value(&state).expect("serialise"))
                .expect("parse");
        assert_eq!(back.blocks[0].tool_call_id.as_deref(), Some("toolu_abc"));
    }

    #[test]
    fn compaction_frames_have_wire_names_and_leave_the_state_alone() {
        let started = serde_json::to_value(LiveFrame::CompactionStarted).expect("serialise");
        assert_eq!(started, serde_json::json!({"kind": "compaction.started"}));
        let failed = LiveFrame::CompactionFailed {
            reason: "context is still too large".to_owned(),
        };
        let value = serde_json::to_value(&failed).expect("serialise");
        assert_eq!(value["kind"], "compaction.failed");
        assert_eq!(value["reason"], "context is still too large");
        let back: LiveFrame = serde_json::from_value(value).expect("parse");
        assert_eq!(back, failed);

        let mut state = LiveState::default();
        fold(
            &mut state,
            &LiveFrame::Activity {
                text: Some("busy".to_owned()),
            },
        );
        let before = state.clone();
        fold(&mut state, &LiveFrame::CompactionStarted);
        fold(&mut state, &failed);
        assert_eq!(state, before);
    }

    #[test]
    fn multibyte_cap_never_splits_a_character() {
        let mut state = LiveState::default();
        // 200_000 copies of a 2-byte character: 400 KiB.
        fold(&mut state, &delta(0, &"\u{00e9}".repeat(200_000)));
        let text = &state.blocks[0].text;
        assert!(text.is_char_boundary(text.len()));
        assert!(text.starts_with('\u{2026}'));
        assert!(
            text.strip_prefix('\u{2026}')
                .expect("ellipsis prefix")
                .chars()
                .all(|c| c == '\u{00e9}')
        );
    }

    // Task T-15 property test: arbitrary frame sequences never
    // panic and the caps are respected.

    fn frame_strategy() -> impl proptest::strategy::Strategy<Value = LiveFrame> {
        use proptest::prelude::*;
        prop_oneof![
            proptest::option::of("[a-z0-9-]{0,12}")
                .prop_map(|message_id| { LiveFrame::StreamStart { message_id } }),
            Just(LiveFrame::StreamReset),
            "[a-z ]{0,20}".prop_map(|text| LiveFrame::Activity { text: Some(text) }),
            Just(LiveFrame::Activity { text: None }),
            (
                0u32..4,
                "text|thinking|tool_use",
                "[a-z]{0,30}",
                proptest::option::of("[a-z_]{1,12}")
            )
                .prop_map(|(block_index, block_type, text, tool_name)| {
                    LiveFrame::StreamDelta {
                        block_index,
                        block_type: block_type.to_owned(),
                        text,
                        tool_name,
                        tool_call_id: None,
                    }
                }),
            ("[A-Za-z0-9_]{1,10}", "[ab\\n]{0,40}")
                .prop_map(|(tool_call_id, data)| { LiveFrame::ToolOutput { tool_call_id, data } }),
        ]
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(256))]

        #[test]
        fn arbitrary_frame_sequences_never_panic_and_respect_caps(
            frames in proptest::collection::vec(frame_strategy(), 0..200),
        ) {
            let mut state = LiveState::default();
            for frame in &frames {
                fold(&mut state, frame);
            }
            prop_assert!(state.blocks.len() <= MAX_LIVE_BLOCKS);
            prop_assert!(state.tools.len() <= MAX_LIVE_TOOLS);
            for block in &state.blocks {
                // Cap plus the 3-byte ellipsis prefix when capped.
                prop_assert!(block.text.len() <= MAX_BLOCK_TEXT_BYTES + 3);
                prop_assert!(block.text.is_char_boundary(block.text.len()));
            }
            for tool in &state.tools {
                prop_assert!(tool.tail.len() <= MAX_TOOL_TAIL_BYTES);
                prop_assert!(tool.tail.is_char_boundary(tool.tail.len()));
            }
        }
    }
}
