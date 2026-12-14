//! Mid-turn `/model` and `/effort` on an Amaretto session are deferred:
//! the choice stays client-side while the turn runs, and reaches the daemon
//! as `session.model.set` only when the next message is sent, ahead of that
//! message.

use std::time::Duration;

use amaretto_proto::client::CorePresence;
use amaretto_proto::client::ModelStatus;
use amaretto_proto::client::ProviderStatus;
use amaretto_proto::client::SessionState;
use amaretto_proto::client::TurnState;
use amaretto_proto::client::SESSION_INPUT;
use amaretto_proto::client::SESSION_MODEL_SET;
use amaretto_proto::client::SESSION_STEER;
use client_core::ServerLocality;
use fake_amaretto::FakeDaemon;
use fake_amaretto::Scenario;
use fake_amaretto::SessionScenario;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use storage_redb::StorageConfig;
use tokio::task::JoinSet;

use super::App;
use crate::service::ClientService;

const SESSION_ID: &str = "ses_defer";
const WAIT: Duration = Duration::from_secs(5);

fn running_state() -> SessionState {
    SessionState {
        core: CorePresence::Ready,
        turn: TurnState::Running,
    }
}

fn idle_state() -> SessionState {
    SessionState {
        core: CorePresence::Ready,
        turn: TurnState::Idle,
    }
}

fn model(id: &str, variants: &[&str]) -> ModelStatus {
    ModelStatus {
        model_ref: format!("fake/{id}"),
        autocompact_at_tokens: Some(400_000),
        prompt_caching: true,
        vision: true,
        pdf: false,
        variants: variants
            .iter()
            .map(|variant| (*variant).to_owned())
            .collect(),
    }
}

/// Registers a saved Amaretto profile against `daemon`, as the service
/// tests do, and returns the service with the session key it lists.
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

async fn submit_text(
    app: &mut App,
    service: &mut ClientService,
    effects: &mut JoinSet<super::Completion>,
    text: &str,
) {
    app.edit(service, |editor| {
        editor.set_text(text.to_owned());
        true
    });
    app.submit(service, effects, false)
        .await
        .expect("submit the composer text");
}

/// The position of the message frame: an ordinary send on Amaretto is
/// delivered as `session.steer` (Send maps to Delivery::Steer), which the
/// daemon takes as the next user message when the session is idle.
fn message_index(daemon: &FakeDaemon) -> Option<usize> {
    frame_index(daemon, SESSION_INPUT).or_else(|| frame_index(daemon, SESSION_STEER))
}

/// The position of the first frame of `wire_type` the daemon received.
fn frame_index(daemon: &FakeDaemon, wire_type: &str) -> Option<usize> {
    daemon
        .received_frames()
        .iter()
        .position(|frame| frame.t == wire_type)
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_turn_model_and_effort_defer_until_the_next_message() {
    let directory = tempfile::tempdir().expect("temporary Amaretto directory");
    let mut meta = fake_amaretto::session_meta(SESSION_ID);
    meta.cwd = directory
        .path()
        .to_str()
        .expect("temporary path is text")
        .to_owned();
    // A turn that never closes keeps the session busy for the whole test.
    let scenario = Scenario::default()
        .with_session(
            SessionScenario::new(meta)
                .event(fake_amaretto::turn_started_event(1, "t-1"))
                .state(running_state()),
        )
        .with_model(model("test-model", &["low", "high"]))
        .with_model(model("other-model", &["low", "high"]))
        .with_provider(ProviderStatus {
            name: "fake".to_owned(),
            auth_configured: true,
        });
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
        .expect("open the busy Amaretto conversation");
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .is_some_and(|active| active.key == session)
            {
                break;
            }
            updates.recv().await.expect("next Amaretto snapshot");
        }
    })
    .await
    .expect("the conversation becomes active");

    let mut effects = JoinSet::new();
    // Both choices are typed while the turn is running.
    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        "/model fake/other-model",
    )
    .await;
    submit_text(&mut app, &mut service, &mut effects, "/effort high").await;
    assert!(
        app.notice.text.contains("Applies to your next message"),
        "the mid-turn choice is reported as pending: {}",
        app.notice.text
    );
    let pending = app
        .pending_models
        .get(&session)
        .expect("the mid-turn choices are kept client-side");
    assert_eq!(pending.id, "other-model");
    assert_eq!(pending.variant.as_deref(), Some("high"));
    assert!(
        frame_index(&daemon, SESSION_MODEL_SET).is_none(),
        "no session.model.set reaches the daemon while the turn runs"
    );

    // The turn closes; the next message is an ordinary send, so the
    // deferred choice goes out first. A message sent while the turn runs
    // would steer into it (Amaretto has no inbox), which is not the next
    // user message this test is about.
    daemon.broadcast_event(
        SESSION_ID,
        &fake_amaretto::turn_ended_event(2, "t-1", "end_turn"),
    );
    daemon.broadcast_state(SESSION_ID, idle_state());
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(&mut service, server).await;
            // A session not yet listed counts as still working.
            let working = app
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.sessions.iter().find(|item| item.key == session))
                .is_none_or(|item| item.activity.is_working());
            if !working {
                break;
            }
            updates.recv().await.expect("next Amaretto snapshot");
        }
    })
    .await
    .expect("the turn closes");
    submit_text(&mut app, &mut service, &mut effects, "next message").await;
    tokio::time::timeout(WAIT, async {
        while message_index(&daemon).is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the next message reaches the daemon; frames: {:?}; notice: {}; pending: {:?}",
            daemon
                .received_frames()
                .iter()
                .map(|frame| frame.t.clone())
                .collect::<Vec<_>>(),
            app.notice.text,
            app.pending_models.get(&session)
        )
    });

    let model_set = frame_index(&daemon, SESSION_MODEL_SET)
        .expect("the deferred selection is sent with the next message");
    let input = message_index(&daemon).expect("the message is sent");
    assert!(
        model_set < input,
        "the selection precedes the message it applies to"
    );
    let frames = daemon.received_frames();
    let body = &frames[model_set].body;
    assert!(
        body["model"]
            .as_str()
            .is_some_and(|model| model.contains("other-model") && model.contains("high")),
        "the deferred model and variant are sent: {body}"
    );
    assert!(
        !app.pending_models.contains_key(&session),
        "the applied selection is no longer pending"
    );
    service.shutdown().await.expect("shut down the fake client");
}

/// Builds a daemon status carrying `mode` as its permission mode.
fn status_with_mode(mode: &str) -> amaretto_proto::client::Status {
    amaretto_proto::client::Status {
        provider: "fake".to_owned(),
        model: "test-model".to_owned(),
        permission_mode: mode.to_owned(),
        context_tokens: 0,
        context_limit: 0,
        cost_usd: None,
        input_tokens_total: 0,
        output_tokens_total: 0,
        background: Default::default(),
        cache: Default::default(),
        autocompact_at: 0,
        settings_provenance: Default::default(),
        agent: String::new(),
        moo: String::new(),
        wait: None,
        checkpoints: String::new(),
        tool_style: String::new(),
        steer_queued: 0,
        variant: None,
        pending_model: None,
        pending_agent: None,
        deferred_queued: 0,
        goal: None,
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_shift_tab_cycles_permissions_and_shift_tab_still_cycles_the_agent() {
    use amaretto_proto::client::SESSION_COMMAND;
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;

    let directory = tempfile::tempdir().expect("temporary Amaretto directory");
    let mut meta = fake_amaretto::session_meta(SESSION_ID);
    meta.cwd = directory
        .path()
        .to_str()
        .expect("temporary path")
        .to_owned();
    let scenario = Scenario::default().with_session(
        SessionScenario::new(meta)
            .state(idle_state())
            .status(status_with_mode("readonly")),
    );
    let daemon = FakeDaemon::start(scenario).await.expect("bind fake daemon");
    let (mut service, server, session) = amaretto_service(directory.path(), daemon.socket_path());
    service
        .ready_snapshot(server)
        .await
        .expect("the Amaretto profile becomes ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    let location =
        identity::LocationKey::try_new(directory.path().to_str().expect("path")).expect("location");
    let mut effects = JoinSet::new();
    // Plain Shift+Tab is the agent cycle and must not touch permissions.
    let plain = app
        .key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
        )
        .await;
    if plain.is_ok() && !effects.is_empty() {
        let done = effects
            .join_next()
            .await
            .expect("plain shift-tab effect")
            .expect("plain shift-tab task");
        app.complete(&mut service, done).await;
    }
    assert!(
        daemon
            .received_frames()
            .iter()
            .all(|frame| frame.t != SESSION_COMMAND),
        "plain Shift+Tab never sends a permission cycle: {:?}",
        daemon
            .received_frames()
            .iter()
            .map(|f| f.t.clone())
            .collect::<Vec<_>>()
    );
    // Ctrl+Shift+Tab sends the daemon-owned cycle, once per press.
    for press in 1..=2 {
        assert!(effects.is_empty(), "no stray effect before press {press}");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(
                KeyCode::BackTab,
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
        )
        .await
        .expect("ctrl+shift+tab cycles permissions");
        assert_eq!(effects.len(), 1, "press {press} dispatches one cycle");
        let done = tokio::time::timeout(WAIT, effects.join_next())
            .await
            .expect("cycle settles")
            .expect("cycle effect")
            .expect("cycle task");
        app.complete(&mut service, done).await;
        let cycles: Vec<String> = daemon
            .received_frames()
            .iter()
            .filter(|frame| frame.t == SESSION_COMMAND)
            .map(|frame| frame.body["text"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            cycles.len(),
            press,
            "each press reaches the daemon once: {cycles:?}"
        );
        assert!(
            cycles.iter().all(|text| text == "/permissions cycle"),
            "the daemon cycle command: {cycles:?}"
        );
    }
    // The re-read after dispatch puts the reported mode on the app,
    // where the footer shows it next to the agent.
    let reported = app
        .permission_policy_now()
        .expect("reported policy after cycling");
    assert_eq!(reported.sandbox, harness_api::SandboxPolicy::ReadOnly);
    assert!(
        app.notice.text.contains("Permissions"),
        "the cycle reports itself: {}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down the fake client");
}
