//! Live streaming and command-output surfaces over the fake Amaretto
//! daemon: frames broadcast on the wire fold into the snapshot live
//! state, paint in the conversation, and clear when the turn ends.
//!
//! Windows waiver (2026-12-15, audit2 #41): every test here drives
//! the fake daemon over a Unix-domain socket, and the Amaretto
//! backend transport is Unix-only, so the whole module is gated to
//! Unix at the top of this file. Windows therefore runs none of
//! these tests. Revisit when fake-amaretto grows a Windows transport.
#![cfg(unix)]

use std::time::Duration;

use amaretto_proto::client::CorePresence;
use amaretto_proto::client::SessionState;
use amaretto_proto::client::TurnState;
use amaretto_proto::client::ViewFrame;
use amaretto_proto::live::LiveFrame;
use client_core::ServerLocality;
use fake_amaretto::FakeDaemon;
use fake_amaretto::Scenario;
use fake_amaretto::SessionScenario;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use storage_redb::StorageConfig;

use super::App;
use crate::service::ClientService;

const SESSION_ID: &str = "ses_live";
// The timeout only bounds failure detection; slow shared CI runners can take
// several seconds to deliver the broadcast frames, and 5s proved too tight.
const WAIT: Duration = Duration::from_secs(30);

fn state(turn: TurnState) -> SessionState {
    SessionState {
        core: CorePresence::Ready,
        turn,
        compacting: false,
    }
}

/// Registers a saved Amaretto profile against `daemon` and returns the
/// service with the session key it lists, as the defer tests do.
fn amaretto_service(
    directory: &std::path::Path,
    socket: &std::path::Path,
) -> (ClientService, ServerId, SessionKey) {
    let store = storage_redb::Store::open(&directory.join("profiles.redb")).expect("profile store");
    let server =
        profiles::add_amaretto_profile(&store, socket, directory).expect("saved Amaretto profile");
    let connector = profiles::amaretto_connector(&store, server)
        .expect("read the Amaretto connector")
        .expect("the saved profile has a connector");
    let session = SessionKey::new(
        server,
        SessionId::try_new(SESSION_ID).expect("valid fake Amaretto session id"),
    );
    let mut service = ClientService::try_new(
        directory.join("margarita.redb"),
        StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    service
        .register_connector(
            server,
            connector,
            Some(session.clone()),
            ServerLocality::Local,
        )
        .expect("register the Amaretto profile");
    (service, server, session)
}

async fn wait_until<F>(
    app: &mut App,
    service: &mut ClientService,
    server: ServerId,
    updates: &mut tokio::sync::broadcast::Receiver<std::sync::Arc<runtime::ServerSnapshot>>,
    what: &str,
    mut found: F,
) where
    F: FnMut(&runtime::ServerSnapshot) -> bool,
{
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(service, server).await;
            if app.conversation.snapshot.as_deref().is_some_and(&mut found) {
                break;
            }
            updates.recv().await.expect("next Amaretto snapshot");
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {what}; live: {:?}; error: {:?}; rows: {:?}",
            app.conversation
                .snapshot
                .as_ref()
                .and_then(|s| s.live.clone()),
            app.conversation
                .snapshot
                .as_ref()
                .and_then(|s| s.last_error.clone()),
            app.conversation.snapshot.as_ref().and_then(|s| {
                s.active.as_ref().map(|active| {
                    active
                        .items
                        .iter()
                        .map(|item| (item.id.clone(), item.body.clone()))
                        .collect::<Vec<_>>()
                })
            })
        )
    })
}

fn painted(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("test backend");
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw conversation");
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .filter_map(|column| buffer.cell((column, row)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn wait_until_painted<F>(
    app: &mut App,
    service: &mut ClientService,
    server: ServerId,
    updates: &mut tokio::sync::broadcast::Receiver<std::sync::Arc<runtime::ServerSnapshot>>,
    what: &str,
    found: F,
) -> String
where
    F: Fn(&str) -> bool,
{
    let outcome = tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(service, server).await;
            let shown = painted(app);
            if found(&shown) {
                break shown;
            }
            updates.recv().await.expect("next Amaretto snapshot");
        }
    })
    .await;
    outcome.unwrap_or_else(|_| panic!("timed out waiting for {what}; painted: {}", painted(app)))
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streamed_amaretto_content_lands_in_the_transcript() {
    let directory = tempfile::tempdir().expect("temporary Amaretto directory");
    let mut meta = fake_amaretto::session_meta(SESSION_ID);
    meta.cwd = directory
        .path()
        .to_str()
        .expect("temporary path")
        .to_owned();
    let scenario = Scenario::default().with_session(
        SessionScenario::new(meta)
            .event(fake_amaretto::turn_started_event(1, "t-1"))
            .state(state(TurnState::Running)),
    );
    let daemon = FakeDaemon::start(scenario).await.expect("bind fake daemon");
    let (mut service, server, session) = amaretto_service(directory.path(), daemon.socket_path());
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("the Amaretto profile becomes ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the conversation to become active",
        |s| s.active.as_ref().is_some_and(|a| a.key == session),
    )
    .await;

    // Streamed deltas are transcript content keyed by the stream's message
    // id. The tool input carries its call id; text and thinking do not.
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamStart {
            message_id: Some("m-1".to_owned()),
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamDelta {
            block_index: 0,
            block_type: "thinking".to_owned(),
            text: "thi".to_owned(),
            tool_name: None,
            tool_call_id: None,
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamDelta {
            block_index: 1,
            block_type: "text".to_owned(),
            text: "hel".to_owned(),
            tool_name: None,
            tool_call_id: None,
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamDelta {
            block_index: 1,
            block_type: "text".to_owned(),
            text: "lo".to_owned(),
            tool_name: None,
            tool_call_id: None,
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamDelta {
            block_index: 2,
            block_type: "tool_use".to_owned(),
            text: "{\"command\": \"cargo test\"}".to_owned(),
            tool_name: Some("shell".to_owned()),
            tool_call_id: Some("call_1".to_owned()),
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::TaskActivity {
            task: "task-9".to_owned(),
            text: Some("running tests".to_owned()),
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::Activity {
            text: Some("reading files".to_owned()),
        },
    );
    // Wait on the asserted state: the streamed answer is one transcript row,
    // and the activity and task lines are on the live snapshot.
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the streamed answer to land in the transcript and the live lines to appear",
        |s| {
            s.active.as_ref().is_some_and(|a| {
                a.items
                    .iter()
                    .filter(|item| item.body.contains("hello"))
                    .count()
                    == 1
            }) && s.live.as_ref().is_some_and(|live| {
                live.activity.as_deref() == Some("reading files")
                    && live
                        .task_activities
                        .iter()
                        .any(|t| t.text == "running tests")
            })
        },
    )
    .await;
    let shown = painted(&mut app);
    assert_eq!(
        shown.matches("hello").count(),
        1,
        "streamed text paints once before commit: {shown}"
    );

    // The commit replaces the streamed parts in place by message id, so the
    // answer stays once and the tool call appears as a committed row.
    daemon
        .append_event(
            SESSION_ID,
            "assistant-message",
            serde_json::json!({
                "provider": "fake",
                "model": "test-model",
                "message_id": "m-1",
                "content": [
                    {
                        "type": "reasoning",
                        "text": "thi",
                        "opaque": {"provider": "fake", "data": {}}
                    },
                    {"type": "text", "text": "hello"},
                    {
                        "type": "tool_call",
                        "id": "call_1",
                        "name": "shell",
                        "input": {"command": "cargo test"}
                    }
                ],
                "stop_reason": "tool_use",
                "usage": {},
                "interrupted": false
            }),
        )
        .expect("the fake session exists");
    daemon
        .append_event(
            SESSION_ID,
            "tool-started",
            serde_json::json!({
                "tool_call_id": "call_1",
                "name": "shell",
                "ui": {"title": "Shell", "summary": "cargo test"}
            }),
        )
        .expect("the fake session exists");
    let committed = wait_until_painted(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the committed tool row to paint",
        |shown| shown.contains("cargo test"),
    )
    .await;
    assert_eq!(
        committed.matches("hello").count(),
        1,
        "commit keeps the answer once: {committed}"
    );

    // Running output lands on the committed tool once both the commit and
    // tool-started have been applied.
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::ToolOutput {
            tool_call_id: "call_1".to_owned(),
            data: "compiling margarita".to_owned(),
        },
    );
    // Painting running shell output inline is Phase 3 (H1). This asserts the
    // published transcript row carries the typed output.
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the tool output to land on the committed tool",
        |s| {
            s.active.as_ref().is_some_and(|a| {
                a.items.iter().any(|item| {
                    item.children
                        .iter()
                        .any(|child| child.body.contains("compiling margarita"))
                })
            })
        },
    )
    .await;

    // Turn end clears the live snapshot whole, and the transcript keeps the
    // committed answer exactly once.
    daemon
        .append_event(
            SESSION_ID,
            "turn-ended",
            serde_json::json!({"turn_id": "t-1", "reason": "end_turn"}),
        )
        .expect("the fake session exists");
    daemon.broadcast_state(SESSION_ID, state(TurnState::Idle));
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the live state to clear at turn end",
        |s| s.live.is_none(),
    )
    .await;
    let cleared = painted(&mut app);
    assert!(
        !cleared.contains("reading files"),
        "turn end clears the activity line: {cleared}"
    );
    assert!(
        !cleared.contains("running tests"),
        "turn end clears the task line: {cleared}"
    );
    assert_eq!(
        cleared.matches("hello").count(),
        1,
        "the answer survives turn end exactly once: {cleared}"
    );
    service.shutdown().await.expect("shut down the fake client");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_command_output_appears_then_retires_at_turn_end() {
    let directory = tempfile::tempdir().expect("temporary Amaretto directory");
    let mut meta = fake_amaretto::session_meta(SESSION_ID);
    meta.cwd = directory
        .path()
        .to_str()
        .expect("temporary path")
        .to_owned();
    let scenario =
        Scenario::default().with_session(SessionScenario::new(meta).state(state(TurnState::Idle)));
    let daemon = FakeDaemon::start(scenario).await.expect("bind fake daemon");
    let (mut service, server, session) = amaretto_service(directory.path(), daemon.socket_path());
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("the Amaretto profile becomes ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the conversation to become active",
        |s| s.active.as_ref().is_some_and(|a| a.key == session),
    )
    .await;

    daemon.broadcast_view(
        SESSION_ID,
        &ViewFrame {
            kind: "text".to_owned(),
            title: "Permissions".to_owned(),
            body: "readonly mode".to_owned(),
            meta: serde_json::json!({}),
        },
    );
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the command output to fold",
        |s| {
            s.live.as_ref().is_some_and(|live| {
                live.command_outputs
                    .iter()
                    .any(|o| o.title == "Permissions")
            })
        },
    )
    .await;
    let shown = painted(&mut app);
    assert!(
        shown.contains("Permissions"),
        "command title paints: {shown}"
    );
    assert!(
        shown.contains("readonly mode"),
        "command body paints: {shown}"
    );

    // A following turn that ends retires the transient output whole.
    daemon.broadcast_event(SESSION_ID, &fake_amaretto::turn_started_event(1, "t-2"));
    daemon.broadcast_event(
        SESSION_ID,
        &fake_amaretto::turn_ended_event(2, "t-2", "end_turn"),
    );
    daemon.broadcast_state(SESSION_ID, state(TurnState::Idle));
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the command output to retire",
        |s| {
            s.live
                .as_ref()
                .is_none_or(|live| live.command_outputs.is_empty())
        },
    )
    .await;
    let cleared = painted(&mut app);
    assert!(
        !cleared.contains("readonly mode"),
        "command output retires at turn end: {cleared}"
    );
    assert!(
        !cleared.contains("Permissions"),
        "the command title retires with its body: {cleared}"
    );
    service.shutdown().await.expect("shut down the fake client");
}
