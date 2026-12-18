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
const WAIT: Duration = Duration::from_secs(5);

fn state(turn: TurnState) -> SessionState {
    SessionState {
        core: CorePresence::Ready,
        turn,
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
            "timed out waiting for {what}; live: {:?}",
            app.conversation
                .snapshot
                .as_ref()
                .and_then(|s| s.live.clone())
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

fn cell_fg_after(app: &mut App, needle: &str) -> Option<ratatui::style::Color> {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("test backend");
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw conversation");
    let buffer = terminal.backend().buffer();
    for row in 0..buffer.area.height {
        let text: String = (0..buffer.area.width)
            .filter_map(|column| buffer.cell((column, row)))
            .map(|cell| cell.symbol().to_owned())
            .collect();
        if let Some(start) = text.find(needle) {
            let column = u16::try_from(
                text[..start]
                    .chars()
                    .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
                    .sum::<usize>(),
            )
            .ok()?;
            return buffer.cell((column, row)).map(|cell| cell.fg);
        }
    }
    None
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streamed_text_tool_tail_and_tasks_paint_then_clear_at_turn_end() {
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
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamDelta {
            block_index: 1,
            block_type: "text".to_owned(),
            text: "hel".to_owned(),
            tool_name: None,
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamDelta {
            block_index: 1,
            block_type: "text".to_owned(),
            text: "lo".to_owned(),
            tool_name: None,
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::StreamDelta {
            block_index: 2,
            block_type: "tool_use".to_owned(),
            text: "{\"path\": ".to_owned(),
            tool_name: Some("read_file".to_owned()),
        },
    );
    daemon.broadcast_live(
        SESSION_ID,
        &LiveFrame::ToolOutput {
            tool_call_id: "call_1".to_owned(),
            data: "compiling margarita".to_owned(),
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
    wait_until(
        &mut app,
        &mut service,
        server,
        &mut updates,
        "the streamed blocks to fold",
        |s| {
            s.live.as_ref().is_some_and(|live| {
                live.blocks.iter().any(|b| b.text == "hello")
                    && live
                        .blocks
                        .iter()
                        .any(|b| b.tool_name.as_deref() == Some("read_file"))
                    && live.tool_tails.iter().any(|t| t.tail.contains("compiling"))
                    && live
                        .task_activities
                        .iter()
                        .any(|t| t.text == "running tests")
                    && live.activity.as_deref() == Some("reading files")
            })
        },
    )
    .await;

    let live = app
        .conversation
        .snapshot
        .as_ref()
        .and_then(|s| s.live.clone())
        .expect("live state");
    let answer = live
        .blocks
        .iter()
        .find(|b| b.kind == runtime::LiveBlockKind::Text(harness_api::TextKind::Answer))
        .expect("answer block");
    assert_eq!(answer.text, "hello", "deltas accumulate in arrival order");
    let committed: Vec<String> = app
        .conversation
        .snapshot
        .as_ref()
        .and_then(|s| s.active.as_ref())
        .map(|a| a.items.iter().map(|item| item.body.clone()).collect())
        .unwrap_or_default();
    assert!(
        !committed.iter().any(|body| body.contains("hello")),
        "streamed text is never a transcript row: {committed:?}"
    );

    let shown = painted(&mut app);
    assert!(shown.contains("hello"), "streamed answer paints: {shown}");
    assert!(shown.contains("thi"), "streamed reasoning paints: {shown}");
    assert!(
        shown.contains("read_file"),
        "tool input names its tool: {shown}"
    );
    assert!(
        shown.contains("compiling margarita"),
        "tool tail paints: {shown}"
    );
    assert!(shown.contains("running tests"), "task line paints: {shown}");
    assert!(
        shown.contains("reading files"),
        "activity line paints: {shown}"
    );
    assert_eq!(
        cell_fg_after(&mut app, "hello"),
        Some(margarita_ui::theme::TEXT),
        "answer paints in body text"
    );
    assert_eq!(
        cell_fg_after(&mut app, "thi"),
        Some(margarita_ui::theme::DIM),
        "reasoning paints dim, unlike the answer"
    );

    daemon.broadcast_event(
        SESSION_ID,
        &fake_amaretto::turn_ended_event(2, "t-1", "end_turn"),
    );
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
        !cleared.contains("hello"),
        "turn end clears the streamed answer: {cleared}"
    );
    assert!(
        !cleared.contains("compiling margarita"),
        "turn end clears tool tails: {cleared}"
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
