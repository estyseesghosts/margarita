//! Shared replay harness: wire trace in, painted buffer out.
//!
//! Each trace is a fixture of wire-level frames. The harness feeds it through
//! the same stages the application uses: the real backend adapter translates,
//! the real conversation store applies, projection builds canonical rows, and
//! [`margarita_transcript::TranscriptView`] paints them into a
//! [`ratatui::backend::TestBackend`] buffer. Goldens are the captured text at
//! the corpus size matrix's two representative sizes.
//!
//! Nothing here reaches a network or a live service: OpenCode traces are
//! recorded event envelopes, and Amaretto traces run against the scriptable
//! fake daemon over a temporary Unix socket.

#![expect(
    dead_code,
    reason = "the replay module is shared by several test binaries, and each one uses a different subset of its helpers"
)]

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(unix)]
use harness_api::Connector;
#[cfg(unix)]
use harness_api::HistoryQuery;
#[cfg(unix)]
use harness_api::HistoryRecord;
#[cfg(unix)]
use harness_api::PageOrder;
#[cfg(unix)]
use harness_api::ServerChange;
use identity::BindingRevision;
use identity::ConnectionEpoch;
use identity::OperationTarget;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use margarita_transcript::TranscriptView;
use projection::Projection;
use projection::TranscriptRows;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use runtime::ActiveConversation;
use serde_json::Value;

/// The corpus size matrix's representative sizes: narrow and wide.
pub(crate) const SIZES: [(u16, u16); 2] = [(80, 24), (120, 35)];

/// Environment variable that rewrites goldens instead of comparing them.
pub(crate) const UPDATE_GOLDENS: &str = "MARGARITA_UPDATE_GOLDENS";

/// The fixture and golden root.
#[must_use]
pub(crate) fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay")
}

/// One fixed session identity shared by every trace, so a golden never
/// depends on a generated id.
#[must_use]
pub(crate) fn session_key() -> SessionKey {
    SessionKey::new(
        ServerId::from_uuid(uuid::Uuid::from_u128(
            0x5e55_1049_0000_0000_0000_0000_0000_0001,
        )),
        SessionId::try_new("ses_replay").expect("fixture session id"),
    )
}

/// The outcome of replaying one trace through the pipeline.
pub(crate) struct Replayed {
    /// Canonical conversation as the application would publish it.
    pub active: ActiveConversation,
    /// Adapter diagnostics, which a clean trace never produces.
    pub diagnostics: Vec<String>,
}

impl Replayed {
    /// Wraps the projected rows in the published conversation shape.
    fn new(key: SessionKey, items: TranscriptRows, diagnostics: Vec<String>) -> Self {
        Self {
            active: ActiveConversation {
                target: OperationTarget::new(
                    key.clone(),
                    BindingRevision::INITIAL,
                    ConnectionEpoch::INITIAL,
                ),
                key,
                items,
                older_available: false,
                usage: Arc::default(),
                responses: Arc::default(),
                requires_reconciliation: false,
            },
            diagnostics,
        }
    }

    /// Projects the store into published rows.
    fn from_store(
        key: SessionKey,
        store: &conversations::ConversationStore,
        diagnostics: Vec<String>,
    ) -> Self {
        let mut projection = Projection::new(key.clone());
        projection.refresh(store);
        let items = TranscriptRows::from_items(projection.items());
        Self::new(key, items, diagnostics)
    }
}

/// Builds a published conversation from explicit canonical items, for
/// referee tests that target a later pipeline stage than an adapter.
#[must_use]
pub(crate) fn conversation(items: &[Arc<projection::TranscriptItem>]) -> ActiveConversation {
    let key = session_key();
    Replayed::new(key.clone(), TranscriptRows::from_items(items), Vec::new()).active
}

/// Paints the view at one size and returns the rows as trimmed text.
///
/// The renderer clock is pinned first, so a spinner phase can never leak
/// into a golden. Elapsed labels are gated on a two-second threshold that a
/// test cannot reach, and no activity line is set, so nothing else reads
/// wall time here.
#[must_use]
pub(crate) fn render(view: &mut TranscriptView, (width, height): (u16, u16)) -> String {
    margarita_ui::throbber::set_now_ms(Some(0));
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("test backend");
    terminal
        .draw(|frame| view.render(frame, frame.area()))
        .expect("replay render");
    let buffer = terminal.backend().buffer();
    let mut lines = Vec::new();
    for row in 0..height {
        let mut line = String::new();
        let mut previous_wide = false;
        for column in 0..width {
            let Some(cell) = buffer.cell((column, row)) else {
                continue;
            };
            let symbol = cell.symbol();
            // TestBackend leaves the second cell of a wide grapheme blank;
            // joining it would insert a phantom space into the golden.
            if previous_wide && symbol == " " {
                previous_wide = false;
                continue;
            }
            line.push_str(symbol);
            previous_wide = unicode_width::UnicodeWidthStr::width(symbol) == 2;
        }
        lines.push(line.trim_end().to_owned());
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// Applies the conversation to a fresh view and paints it at one size.
#[must_use]
pub(crate) fn capture(active: &ActiveConversation, detailed: bool, size: (u16, u16)) -> String {
    let mut view = TranscriptView::new();
    view.apply(
        Some(active),
        if detailed {
            presentation::CallDetail::Itemized
        } else {
            presentation::CallDetail::Grouped
        },
        &[],
    );
    render(&mut view, size)
}

/// Compares one captured buffer against its golden, or rewrites it when
/// [`UPDATE_GOLDENS`] is set.
pub(crate) fn assert_golden(harness: &str, case: &str, size: (u16, u16), actual: &str) {
    let path = fixture_root()
        .join("golden")
        .join(harness)
        .join(format!("{case}.{}x{}.txt", size.0, size.1));
    if std::env::var_os(UPDATE_GOLDENS).is_some() {
        fs::create_dir_all(path.parent().expect("golden parent")).expect("create golden dir");
        fs::write(&path, format!("{actual}\n")).expect("write golden");
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "missing golden {}: {error}; rerun with {UPDATE_GOLDENS}=1",
            path.display()
        )
    });
    let expected = expected.strip_suffix('\n').unwrap_or(&expected);
    assert!(
        expected == actual,
        "golden mismatch for {harness}/{case} at {}x{}:\n{}",
        size.0,
        size.1,
        line_diff(expected, actual)
    );
}

/// Line-by-line difference, enough to see what moved in a golden.
fn line_diff(expected: &str, actual: &str) -> String {
    let expected: Vec<&str> = expected.lines().collect();
    let actual: Vec<&str> = actual.lines().collect();
    let mut out = String::new();
    for index in 0..expected.len().max(actual.len()) {
        let before = expected.get(index).copied().unwrap_or("<missing>");
        let after = actual.get(index).copied().unwrap_or("<missing>");
        let marker = if before == after { ' ' } else { '!' };
        out.push_str(&format!("{marker}{index:03} - {before}\n"));
        if before != after {
            out.push_str(&format!("    + {after}\n"));
        }
    }
    out
}

/// One OpenCode trace: recorded event envelopes plus an optional history
/// snapshot of raw server rows.
pub(crate) struct OpencodeTrace {
    /// Case name, from the fixture file name.
    pub name: String,
    /// Event envelopes in recorded order.
    pub events: Vec<protocol_v2::EventEnvelope>,
    /// Raw server history rows, applied before the events.
    pub history: Vec<Value>,
}

/// Loads every OpenCode trace in the fixture directory, sorted by name.
///
/// `<case>.jsonl` holds one event envelope per line, exactly what
/// `OPENCLIENT_RECORD_EVENTS` writes. `<case>.history.jsonl` is an optional
/// companion with one raw server message row per line, replayed through the
/// real history decoder before the events; recorded envelopes alone cannot
/// materialize a user row, which the server only sends in history.
#[must_use]
pub(crate) fn opencode_traces() -> Vec<OpencodeTrace> {
    let directory = fixture_root().join("opencode");
    let mut names: Vec<String> = fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .map(|entry| entry.expect("fixture entry").path())
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.strip_suffix(".jsonl")?;
            Some(name.strip_suffix(".history").unwrap_or(name).to_owned())
        })
        .collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|name| {
            let events_path = directory.join(format!("{name}.jsonl"));
            let events = if events_path.exists() {
                jsonl(&events_path)
                    .into_iter()
                    .map(|(line, value)| {
                        serde_json::from_value::<protocol_v2::EventEnvelope>(value).unwrap_or_else(
                            |error| panic!("{}:{line}: {error}", events_path.display()),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let history_path = directory.join(format!("{name}.history.jsonl"));
            let history = if history_path.exists() {
                jsonl(&history_path)
                    .into_iter()
                    .map(|(_, value)| value)
                    .collect()
            } else {
                Vec::new()
            };
            OpencodeTrace {
                name,
                events,
                history,
            }
        })
        .collect()
}

/// Parses a JSONL file into (line number, value) pairs.
fn jsonl(path: &Path) -> Vec<(usize, Value)> {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            let value = serde_json::from_str::<Value>(line)
                .unwrap_or_else(|error| panic!("{}:{}: {error}", path.display(), index + 1));
            (index + 1, value)
        })
        .collect()
}

/// Replays an OpenCode trace through the real adapter, store and projection.
#[must_use]
pub(crate) fn replay_opencode(trace: &OpencodeTrace) -> Replayed {
    replay_opencode_events(trace, &trace.events)
}

/// Replays a chosen event order over a trace's history, for property tests.
#[must_use]
pub(crate) fn replay_opencode_events(
    trace: &OpencodeTrace,
    events: &[protocol_v2::EventEnvelope],
) -> Replayed {
    let key = session_key();
    let mut store = conversations::ConversationStore::new(key.clone());
    if !trace.history.is_empty() {
        let decoded = backend_opencode::decode_history(&key, &trace.history)
            .expect("fixture history decodes");
        assert!(
            decoded.diagnostics.is_empty(),
            "fixture history produced diagnostics: {:?}",
            decoded.diagnostics
        );
        store
            .apply_snapshot(store.snapshot_ticket(), decoded.entries)
            .expect("fixture history applies");
    }
    let mut translator = backend_opencode::ServerEventTranslator::new();
    let mut diagnostics = Vec::new();
    for envelope in events {
        for event in translator.server_event(key.server(), envelope) {
            match &event.change {
                harness_api::ServerChange::Undecodable(detail) => {
                    diagnostics.push(format!("undecodable: {detail}"));
                }
                harness_api::ServerChange::Unknown(kind) => {
                    diagnostics.push(format!("unknown: {kind}"));
                }
                _ => {}
            }
            let Some(content) = event.content else {
                continue;
            };
            match content.event {
                Ok(Some(change)) => {
                    store.apply_event(&change).expect("fixture event applies");
                }
                Ok(None) => {}
                Err(error) => panic!("fixture event failed to translate: {}", error.message()),
            }
        }
    }
    Replayed::from_store(key, &store, diagnostics)
}

/// One Amaretto trace: committed daemon events plus broadcast live frames.
///
/// A line that carries `kind` is an [`amaretto_proto::events::Event`] served
/// by the fake daemon's history and attach paths. Any other line is an
/// [`amaretto_proto::live::LiveFrame`] broadcast to the attached client after
/// the history read, which is how a mid-stream attach delivers content with
/// no `stream.start`.
#[cfg(unix)]
pub(crate) struct AmarettoTrace {
    /// Case name, from the fixture file name.
    pub name: String,
    /// Committed events, in sequence order.
    pub events: Vec<amaretto_proto::events::Event>,
    /// Live frames, broadcast after attach.
    pub live: Vec<amaretto_proto::live::LiveFrame>,
}

/// Loads every Amaretto trace in the fixture directory, sorted by name.
#[must_use]
#[cfg(unix)]
pub(crate) fn amaretto_traces() -> Vec<AmarettoTrace> {
    let directory = fixture_root().join("amaretto");
    let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .map(|entry| entry.expect("fixture entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("fixture name")
                .to_owned();
            let mut events = Vec::new();
            let mut live = Vec::new();
            for (line, value) in jsonl(&path) {
                // A committed event carries seq and payload; a live frame
                // carries only its kind-tagged fields.
                if value.get("seq").is_some() {
                    events.push(
                        serde_json::from_value::<amaretto_proto::events::Event>(value)
                            .unwrap_or_else(|error| panic!("{}:{line}: {error}", path.display())),
                    );
                } else {
                    live.push(
                        serde_json::from_value::<amaretto_proto::live::LiveFrame>(value)
                            .unwrap_or_else(|error| panic!("{}:{line}: {error}", path.display())),
                    );
                }
            }
            AmarettoTrace { name, events, live }
        })
        .collect()
}

/// Activity text of the barrier frame that closes a live replay. It is never
/// in a fixture: the harness appends it after the trace's own frames.
#[cfg(unix)]
const REPLAY_BARRIER: &str = "replay-barrier";

/// Replays an Amaretto trace through the real fake daemon, adapter, store
/// and projection.
///
/// Streamed text, thinking, tool input and tool output are transcript
/// content (ADR-0007): they fold into the store as identified parts and
/// paint in the transcript. Activity and task activity stay on the live
/// snapshot. Each live frame is applied when its change is read off the
/// event stream and applied to the store, so the painted buffer reflects
/// it. The harness waits for a barrier frame sent after the trace's frames:
/// the connection delivers live frames in order, so the barrier's arrival
/// proves every earlier frame has been translated and applied, with no
/// timing guess.
#[cfg(unix)]
pub(crate) async fn replay_amaretto(trace: &AmarettoTrace) -> Replayed {
    replay_amaretto_attached(trace, 1).await
}

/// Replays an Amaretto trace as `attaches` attach snapshots: the history is
/// read and applied that many times before the live frames, as a client
/// that re-attaches after a redelivered snapshot would. A snapshot is a
/// full replacement, so applying it twice must paint what applying it once
/// does.
#[cfg(unix)]
pub(crate) async fn replay_amaretto_attached(trace: &AmarettoTrace, attaches: usize) -> Replayed {
    let key = session_key();
    let sid = key.session().as_str().to_owned();
    let mut session = fake_amaretto::SessionScenario::new(fake_amaretto::session_meta(&sid));
    for event in &trace.events {
        session = session.event(event.clone());
    }
    let daemon =
        fake_amaretto::FakeDaemon::start(fake_amaretto::Scenario::default().with_session(session))
            .await
            .expect("bind fake amaretto");
    let connection = backend_amaretto::AmarettoConnector::new(daemon.socket_path().to_path_buf())
        .connect(key.server(), ConnectionEpoch::INITIAL)
        .expect("connect to fake amaretto");
    let query = HistoryQuery {
        limit: None,
        order: Some(PageOrder::Descending),
        cursor: None,
    };
    let mut store = conversations::ConversationStore::new(key.clone());
    let mut diagnostics = Vec::new();
    for _ in 0..attaches {
        let page = connection
            .history(&key, &query)
            .await
            .expect("read fixture history");
        let mut entries = Vec::new();
        for record in page.records {
            match record {
                HistoryRecord::Entry(entry) => entries.push(*entry),
                HistoryRecord::Diagnostic(diagnostic) => {
                    diagnostics.push(format!("history: {diagnostic:?}"));
                }
            }
        }
        // The tail read is descending, and the runtime reverses it into
        // transcript order before applying it (supervisor/history.rs).
        entries.reverse();
        store
            .apply_snapshot(store.snapshot_ticket(), entries)
            .expect("fixture history applies");
    }
    let mut source = connection.events().await.expect("open event stream");
    for frame in &trace.live {
        daemon.broadcast_live(&sid, frame);
    }
    daemon.broadcast_live(
        &sid,
        &amaretto_proto::live::LiveFrame::Activity {
            text: Some(REPLAY_BARRIER.to_owned()),
        },
    );
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), source.next())
            .await
            .expect("the live barrier arrives")
            .expect("the event stream stays open")
            .expect("the live frame decodes");
        let at_barrier = matches!(
            &event.change,
            ServerChange::LiveActivity { text: Some(text), .. } if text == REPLAY_BARRIER
        );
        if let Some(content) = event.content {
            match content.event {
                Ok(Some(change)) => {
                    store.apply_event(&change).expect("fixture event applies");
                }
                Ok(None) => {}
                Err(error) => diagnostics.push(format!("translation: {}", error.message())),
            }
        }
        if at_barrier {
            break;
        }
    }
    Replayed::from_store(key, &store, diagnostics)
}
