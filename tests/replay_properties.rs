//! Property tests over replayed traces.
//!
//! Two invariants: replaying the same trace with every delta duplicated is
//! idempotent (native event identity dedupes it), and replaying it with the
//! deltas of each part permuted still lands on the same final buffer because
//! the finalize event carries the authoritative text. Both are asserted
//! against the buffer the unmodified trace paints, not against a golden.

mod replay;

use std::collections::BTreeMap;

use protocol_v2::EventEnvelope;

/// Deterministic Fisher-Yates, seeded per call so a failure reproduces.
fn permute<T>(items: &mut [T], seed: u64) {
    let mut state = seed;
    for index in (1..items.len()).rev() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let pick = ((state >> 33) as usize) % (index + 1);
        items.swap(index, pick);
    }
}

/// Whether an envelope is an incremental delta.
fn is_delta(envelope: &EventEnvelope) -> bool {
    envelope.kind.ends_with(".delta")
}

/// The part a delta grows: message plus ordinal for text and reasoning,
/// message plus tool call id for tool input.
fn delta_key(envelope: &EventEnvelope) -> String {
    let data = &envelope.data;
    let message = data["assistantMessageID"].as_str().unwrap_or_default();
    let family = if envelope.kind.starts_with("session.text") {
        "text"
    } else if envelope.kind.starts_with("session.reasoning") {
        "reasoning"
    } else {
        "tool"
    };
    let slot = data["ordinal"]
        .as_u64()
        .map(|ordinal| ordinal.to_string())
        .or_else(|| data["id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    format!("{family}/{message}/{slot}")
}

/// Permutes each part's deltas among the positions they already occupy.
fn shuffle_deltas(events: &[EventEnvelope], seed: u64) -> Vec<EventEnvelope> {
    let mut result = events.to_vec();
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, envelope) in result.iter().enumerate() {
        if is_delta(envelope) {
            groups.entry(delta_key(envelope)).or_default().push(index);
        }
    }
    for positions in groups.values() {
        if positions.len() < 2 {
            continue;
        }
        let mut values: Vec<EventEnvelope> = positions
            .iter()
            .map(|index| result[*index].clone())
            .collect();
        permute(&mut values, seed);
        for (position, value) in positions.iter().zip(values) {
            result[*position] = value;
        }
    }
    result
}

/// Repeats every envelope immediately after itself, keeping its native id.
fn duplicate_events(events: &[EventEnvelope]) -> Vec<EventEnvelope> {
    let mut result = Vec::with_capacity(events.len() * 2);
    for envelope in events {
        result.push(envelope.clone());
        result.push(envelope.clone());
    }
    result
}

#[test]
fn opencode_deltas_are_order_and_duplicate_insensitive() {
    let traces = replay::opencode_traces();
    assert!(!traces.is_empty(), "no OpenCode replay fixtures found");
    for trace in &traces {
        let base = replay::replay_opencode(trace);
        let expected = replay::capture(&base.active, false, (120, 35));
        for seed in [1_u64, 7, 42] {
            let shuffled = shuffle_deltas(&trace.events, seed);
            let replayed = replay::replay_opencode_events(trace, &shuffled);
            assert_eq!(
                replay::capture(&replayed.active, false, (120, 35)),
                expected,
                "{}: deltas permuted with seed {seed} changed the buffer",
                trace.name
            );
        }
        let replayed = replay::replay_opencode_events(trace, &duplicate_events(&trace.events));
        assert_eq!(
            replay::capture(&replayed.active, false, (120, 35)),
            expected,
            "{}: duplicated deltas changed the buffer",
            trace.name
        );
    }
}

/// Traces whose stream never commits. `attach-mid-stream` attaches to a
/// response still in flight: its streamed text has no committed message, so
/// its final buffer legitimately keeps that text. Its golden covers it.
const UNCOMMITTED_STREAM_TRACES: &[&str] = &["attach-mid-stream"];

/// ADR-0007: streamed content is transcript content that the committed
/// message replaces in place by identity. After streaming and commit, the
/// painted buffer must equal the buffer from the committed history alone,
/// so no streamed text is left behind as a duplicate.
#[tokio::test]
async fn amaretto_streamed_content_settles_to_the_committed_history() {
    let traces = replay::amaretto_traces();
    assert!(!traces.is_empty(), "no Amaretto replay fixtures found");
    let names: Vec<&str> = traces.iter().map(|trace| trace.name.as_str()).collect();
    for excluded in UNCOMMITTED_STREAM_TRACES {
        assert!(
            names.contains(excluded),
            "exclusion list names a trace that does not exist: {excluded}"
        );
    }
    for trace in traces
        .iter()
        .filter(|trace| !UNCOMMITTED_STREAM_TRACES.contains(&trace.name.as_str()))
    {
        let streamed = replay::replay_amaretto(trace).await;
        let committed_only = replay::AmarettoTrace {
            name: trace.name.clone(),
            events: trace.events.clone(),
            live: Vec::new(),
        };
        let committed = replay::replay_amaretto(&committed_only).await;
        assert_eq!(
            replay::capture(&streamed.active, false, (120, 35)),
            replay::capture(&committed.active, false, (120, 35)),
            "{}: streamed content differs from the committed history",
            trace.name
        );
    }
}
