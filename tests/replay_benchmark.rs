//! The 10k-row streaming-delta benchmark, in the ignored `measure_*` style.
//!
//! Applying one delta walks the whole pipeline: the store folds it into the
//! part, projection rebuilds canonical rows, and the transcript view
//! re-applies them. At 10k rows the O(n) stages are the ones F4b suspects,
//! so this prints the cost of one delta end to end.

mod replay;

use std::sync::Arc;
use std::time::Instant;

use projection::Projection;
use projection::TranscriptRows;
use runtime::ActiveConversation;

const ROWS: usize = 10_000;
const SAMPLES: usize = 25;
const WARMUP: usize = 3;

fn user_row(index: usize) -> serde_json::Value {
    serde_json::json!({
        "type": "user",
        "id": format!("msg_bench_{index:05}"),
        "time": { "created": 1_730_000_000_000_i64 + index as i64 },
        "text": format!("bench row {index:05}")
    })
}

fn assistant_row() -> serde_json::Value {
    serde_json::json!({
        "type": "assistant",
        "id": "msg_bench_assistant",
        "time": { "created": 1_730_000_100_000_i64 },
        "agent": null,
        "model": null,
        "content": [{ "type": "text", "text": "streaming target" }],
        "rawFinish": null,
        "error": null,
        "cost": null,
        "tokens": null
    })
}

fn delta(index: usize) -> protocol_v2::EventEnvelope {
    serde_json::from_value(serde_json::json!({
        "id": format!("evt_bench_delta_{index:04}"),
        "type": "session.text.delta",
        "data": {
            "sessionID": "ses_replay",
            "assistantMessageID": "msg_bench_assistant",
            "ordinal": 0,
            "delta": " more"
        }
    }))
    .expect("benchmark delta decodes")
}

#[test]
#[ignore = "manual performance measurement on this machine"]
fn measure_streaming_delta_apply_at_10k_rows() {
    let key = replay::session_key();
    let mut history: Vec<serde_json::Value> = (0..ROWS - 1).map(user_row).collect();
    history.push(assistant_row());
    let decoded =
        backend_opencode::decode_history(&key, &history).expect("benchmark history decodes");
    let mut store = conversations::ConversationStore::new(key.clone());
    store
        .apply_snapshot(store.snapshot_ticket(), decoded.entries)
        .expect("benchmark history applies");
    let mut projection = Projection::new(key.clone());
    projection.refresh(&store);
    let mut active = ActiveConversation {
        target: identity::OperationTarget::new(
            key.clone(),
            identity::BindingRevision::INITIAL,
            identity::ConnectionEpoch::INITIAL,
        ),
        key,
        items: TranscriptRows::from_items(projection.items()),
        older_available: false,
        usage: Arc::default(),
        responses: Arc::default(),
        requires_reconciliation: false,
    };
    let mut view = margarita_transcript::TranscriptView::new();
    view.apply(Some(&active), presentation::CallDetail::Grouped, &[]);
    assert_eq!(active.items.len(), ROWS, "benchmark row count");

    let mut translator = backend_opencode::ServerEventTranslator::new();
    let mut apply = |index: usize| {
        let envelope = delta(index);
        for event in translator.server_event(active.key.server(), &envelope) {
            let Some(content) = event.content else {
                continue;
            };
            let Ok(Some(change)) = content.event else {
                continue;
            };
            store.apply_event(&change).expect("benchmark delta applies");
        }
        projection.refresh(&store);
        active.items = TranscriptRows::from_items(projection.items());
        view.apply(Some(&active), presentation::CallDetail::Grouped, &[]);
    };
    for index in 0..WARMUP {
        apply(index);
    }
    let mut samples = Vec::with_capacity(SAMPLES);
    for index in WARMUP..WARMUP + SAMPLES {
        let started = Instant::now();
        apply(index);
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    let mean = samples
        .iter()
        .map(std::time::Duration::as_nanos)
        .sum::<u128>()
        / samples.len() as u128;
    println!(
        "10k rows: one streaming delta through store, projection and view: mean {mean} ns, median {} ns, max {} ns",
        samples[samples.len() / 2].as_nanos(),
        samples[samples.len() - 1].as_nanos()
    );
}
