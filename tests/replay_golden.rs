//! Golden buffers for replayed wire traces.
//!
//! Every fixture under `tests/fixtures/replay/` replays through the real
//! adapter, store, projection and transcript view, and its painted buffer at
//! each corpus size must match the committed golden byte for byte. Regenerate
//! with `MARGARITA_UPDATE_GOLDENS=1 cargo test --test replay_golden` only for a
//! reviewed behavior change.

mod replay;

#[test]
fn opencode_traces_paint_their_goldens() {
    let traces = replay::opencode_traces();
    assert!(!traces.is_empty(), "no OpenCode replay fixtures found");
    for trace in &traces {
        let replayed = replay::replay_opencode(trace);
        assert!(
            replayed.diagnostics.is_empty(),
            "{}: adapter diagnostics: {:?}",
            trace.name,
            replayed.diagnostics
        );
        for size in replay::SIZES {
            let text = replay::capture(&replayed.active, false, size);
            replay::assert_golden("opencode", &trace.name, size, &text);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn amaretto_traces_paint_their_goldens() {
    let traces = replay::amaretto_traces();
    assert!(!traces.is_empty(), "no Amaretto replay fixtures found");
    for trace in &traces {
        let replayed = replay::replay_amaretto(trace).await;
        assert!(
            replayed.diagnostics.is_empty(),
            "{}: adapter diagnostics: {:?}",
            trace.name,
            replayed.diagnostics
        );
        for size in replay::SIZES {
            let text = replay::capture(&replayed.active, false, size);
            replay::assert_golden("amaretto", &trace.name, size, &text);
        }
    }
}
