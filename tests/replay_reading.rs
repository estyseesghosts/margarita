//! Reading a whole transcript line by line, in both levels of detail.
//!
//! The reader's place is stored as an offset into a row. If two painted lines
//! share an offset, scrolling gets stuck on them. Every recorded trace is
//! walked from the tail to the top and back to prove that never happens.

mod replay;

use margarita_transcript::TranscriptView;
use presentation::CallDetail;
use serde_json::Value;

const SIZE: (u16, u16) = (80, 24);
/// Far more steps than any trace has lines, so a stuck view still ends.
const STEPS: usize = 20_000;

/// One reply that thinks in several long paragraphs before it answers.
fn thinking_trace() -> replay::OpencodeTrace {
    let thought = (0..60)
        .map(|index| format!("step {index}: the quick brown fox jumps over the lazy dog again and again until the line has to wrap"))
        .collect::<Vec<_>>()
        .join("\n");
    let history: Vec<Value> = (0..4)
        .map(|index| {
            serde_json::json!({
                "type": "assistant",
                "id": format!("msg_think_{index}"),
                "time": { "created": 1_730_000_000_000_i64 + index },
                "agent": null, "model": null,
                "content": [
                    { "type": "reasoning", "id": format!("r{index}"), "text": thought },
                    { "type": "text", "text": format!("answer {index}") }
                ],
                "rawFinish": null, "error": null, "cost": null, "tokens": null
            })
        })
        .collect();
    replay::OpencodeTrace {
        name: "thinking".to_owned(),
        events: Vec::new(),
        history,
    }
}

/// Scrolls one line at a time until the place stops changing.
fn walk(view: &mut TranscriptView, direction: i64) -> usize {
    let mut steps = 0;
    while steps < STEPS {
        let before = view.scroll_position();
        view.scroll(direction, SIZE.0, SIZE.1);
        drop(replay::render(view, SIZE));
        if view.scroll_position() == before {
            break;
        }
        steps += 1;
    }
    steps
}

#[test]
fn every_line_is_reached_going_up_and_coming_back() {
    let mut traces = replay::opencode_traces();
    traces.push(thinking_trace());
    for trace in &traces {
        let base = replay::replay_opencode(trace);
        for detail in [CallDetail::Grouped, CallDetail::Itemized] {
            let mut view = TranscriptView::new();
            view.apply(Some(&base.active), detail, &[]);
            let tail = replay::render(&mut view, SIZE);
            walk(&mut view, 1);
            assert!(
                view.reading_first_line(SIZE.0),
                "{} {detail:?}: scrolling up got stuck at {:?}",
                trace.name,
                view.scroll_position()
            );
            walk(&mut view, -1);
            view.jump_to_tail();
            assert_eq!(
                replay::render(&mut view, SIZE),
                tail,
                "{} {detail:?}: the tail changed after reading",
                trace.name
            );
        }
    }
}

#[test]
fn switching_detail_anywhere_keeps_the_reader_on_the_same_message() {
    let mut traces = replay::opencode_traces();
    traces.push(thinking_trace());
    for trace in &traces {
        let base = replay::replay_opencode(trace);
        for back in (0..200).step_by(7) {
            let mut view = TranscriptView::new();
            view.apply(Some(&base.active), CallDetail::Grouped, &[]);
            drop(replay::render(&mut view, SIZE));
            view.scroll(back, SIZE.0, SIZE.1);
            drop(replay::render(&mut view, SIZE));
            let part = view.scroll_position().and_then(|place| place.part);
            for detail in [CallDetail::Itemized, CallDetail::Grouped] {
                view.apply(Some(&base.active), detail, &[]);
                drop(replay::render(&mut view, SIZE));
                if back > 0 {
                    assert_eq!(
                        view.scroll_position().and_then(|place| place.part),
                        part,
                        "{} {back} lines up, {detail:?}: the reader was moved",
                        trace.name
                    );
                }
            }
        }
    }
}
