//! Mid-turn `/model` and `/effort` on an Amaretto session are deferred:
//! the choice stays client-side while the turn runs, and reaches the daemon
//! as `session.model.set` only when the next message is sent, ahead of that
//! message.
//!
//! Windows waiver (2026-12-15, audit2 #41): every test here drives
//! the fake daemon over a Unix-domain socket, and the Amaretto
//! backend transport is Unix-only, so the whole module is gated to
//! Unix at the top of this file. Windows therefore runs none of
//! these tests. Revisit when fake-amaretto grows a Windows transport.
#![cfg(unix)]

use crate::app::shell::operations::Steering;
use std::time::Duration;

use crate::app::shell::effects::Effects;
use amaretto_proto::client::CorePresence;
use amaretto_proto::client::ModelStatus;
use amaretto_proto::client::ProviderStatus;
use amaretto_proto::client::SessionDiffRes;
use amaretto_proto::client::SessionState;
use amaretto_proto::client::TurnState;
use amaretto_proto::client::SESSION_CHECKPOINT_REWIND;
use amaretto_proto::client::SESSION_INPUT;
use amaretto_proto::client::SESSION_MODEL_SET;
use amaretto_proto::client::SESSION_STEER;
use client_core::ServerLocality;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use fake_amaretto::checkpoint_info;
use fake_amaretto::FakeDaemon;
use fake_amaretto::Scenario;
use fake_amaretto::SessionScenario;
use fake_amaretto::SESSION_FORK;
use identity::LocationKey;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use runtime::SessionActivity;
use storage_redb::StorageConfig;

use super::App;
use super::Route;
use crate::service::ClientService;

const SESSION_ID: &str = "ses_defer";
const WAIT: Duration = Duration::from_secs(5);

fn running_state() -> SessionState {
    SessionState {
        core: CorePresence::Ready,
        turn: TurnState::Running,
        compacting: false,
    }
}

fn idle_state() -> SessionState {
    SessionState {
        core: CorePresence::Ready,
        turn: TurnState::Idle,
        compacting: false,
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
    effects: &mut Effects,
    text: &str,
) {
    app.edit(service, |editor| {
        editor.set_text(text.to_owned());
        true
    });
    app.submit(service, effects, Steering::Queue)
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
                .conversation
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

    let mut effects = Effects::new();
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
        .composer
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
    // would steer into the running turn instead, which is not the next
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
                .conversation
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
    app.drain_effects(&mut service, &mut effects).await;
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
            app.composer.pending_models.get(&session)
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
        !app.composer.pending_models.contains_key(&session),
        "the applied selection is no longer pending"
    );
    service.shutdown().await.expect("shut down the fake client");
}

/// A steer typed while a model choice is deferred does not send that model:
/// the steer goes into the running turn, and the choice waits for the next
/// ordinary message.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_turn_steer_leaves_the_deferred_model_pending() {
    let directory = tempfile::tempdir().expect("temporary Amaretto directory");
    let mut meta = fake_amaretto::session_meta(SESSION_ID);
    meta.cwd = directory
        .path()
        .to_str()
        .expect("temporary path is text")
        .to_owned();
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
                .conversation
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

    let mut effects = Effects::new();
    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        "/model fake/other-model",
    )
    .await;
    assert!(
        app.composer.pending_models.contains_key(&session),
        "the mid-turn model choice is pending before the steer"
    );
    submit_text(&mut app, &mut service, &mut effects, "/steer change course").await;
    while let Some(done) = tokio::time::timeout(WAIT, effects.join_next())
        .await
        .expect("the steer settles")
    {
        let done = done.expect("steer task");
        app.complete(&mut service, done).await;
    }
    let steers: Vec<String> = daemon
        .received_of_type(SESSION_STEER)
        .iter()
        .map(|frame| frame.body["text"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        steers,
        vec!["change course".to_owned()],
        "the steer reaches the daemon once, carrying the typed text: {:?}",
        daemon
            .received_frames()
            .iter()
            .map(|frame| frame.t.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        frame_index(&daemon, SESSION_MODEL_SET).is_none(),
        "a steer does not send the deferred model: {:?}",
        daemon
            .received_frames()
            .iter()
            .map(|frame| frame.t.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        app.composer.pending_models.contains_key(&session),
        "the deferred model stays pending after a steer"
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
    meta.agent = Some("build".to_owned());
    let agent = |name: &str, mode: &str| amaretto_proto::client::AgentInfo {
        name: name.to_owned(),
        description: String::new(),
        kind: amaretto_proto::client::AgentKind::Primary,
        mode: mode.to_owned(),
        permission: "readonly".to_owned(),
        model: None,
        tool_restrictions: None,
    };
    let scenario = Scenario::default().with_session(
        SessionScenario::new(meta)
            .state(idle_state())
            .status(status_with_mode("readonly"))
            .agents(vec![agent("build", "build"), agent("plan", "plan")]),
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
    let mut updates = service.subscribe();
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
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
    let location =
        identity::LocationKey::try_new(directory.path().to_str().expect("path")).expect("location");
    let mut effects = Effects::new();
    // Plain Shift+Tab is the agent cycle and must not touch permissions.
    // The key result is propagated and the dispatched effect is required:
    // deleting the agent cycle must fail here, not pass on the absence
    // of a permission frame alone.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
    )
    .await
    .expect("plain shift+tab cycles the agent");
    assert_eq!(
        effects.len(),
        1,
        "plain Shift+Tab dispatches exactly one agent-cycle effect"
    );
    let done = tokio::time::timeout(WAIT, effects.join_next())
        .await
        .expect("agent cycle settles")
        .expect("agent cycle effect")
        .expect("agent cycle task");
    app.complete(&mut service, done).await;
    let agent_sets: Vec<String> = daemon
        .received_of_type(amaretto_proto::client::SESSION_AGENT_SET)
        .iter()
        .map(|frame| frame.body["name"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        agent_sets,
        vec!["plan".to_owned()],
        "plain Shift+Tab cycles build to the next agent exactly once"
    );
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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_permissions_command_reaches_the_daemon_without_a_permissions_entry() {
    use amaretto_proto::client::SESSION_COMMAND;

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
            .status(status_with_mode("ask")),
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
    let mut updates = service.subscribe();
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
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
    let commands = app
        .conversation
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.catalog_for(&session))
        .and_then(|catalog| catalog.commands.loaded());
    assert!(
        commands.is_none_or(|list| !list.iter().any(|command| command.name == "permissions")),
        "the scenario advertises no permissions command"
    );
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/permissions auto").await;
    let done = tokio::time::timeout(WAIT, effects.join_next())
        .await
        .expect("the permissions command settles")
        .expect("permissions effect")
        .expect("permissions task");
    app.complete(&mut service, done).await;
    let texts: Vec<String> = daemon
        .received_frames()
        .iter()
        .filter(|frame| frame.t == SESSION_COMMAND)
        .map(|frame| frame.body["text"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        texts,
        vec!["/permissions auto".to_owned()],
        "the typed argument reaches the daemon verbatim"
    );
    service.shutdown().await.expect("shut down the fake client");
}

/// Two completed turns on an idle session, with a checkpoint at the
/// second turn and an empty scripted diff for the rewind preview.
fn rewind_scenario(directory: &std::path::Path) -> SessionScenario {
    let mut meta = fake_amaretto::session_meta(SESSION_ID);
    meta.cwd = directory
        .to_str()
        .expect("temporary path is text")
        .to_owned();
    SessionScenario::new(meta)
        .event(fake_amaretto::turn_started_event(1, "t-1"))
        .event(fake_amaretto::user_message_event(2, "first"))
        .event(fake_amaretto::assistant_message_event(3, "one"))
        .event(fake_amaretto::turn_ended_event(4, "t-1", "end_turn"))
        .event(fake_amaretto::turn_started_event(5, "t-2"))
        .event(fake_amaretto::user_message_event(6, "second"))
        .event(fake_amaretto::assistant_message_event(7, "two"))
        .event(fake_amaretto::turn_ended_event(8, "t-2", "end_turn"))
        .state(idle_state())
        .checkpoint(checkpoint_info("cp-t2-a", Some("t-2"), Some(6)))
        .diff(SessionDiffRes {
            from_checkpoint: "cp-t2-a".to_owned(),
            to_checkpoint: "working".to_owned(),
            files: Vec::new(),
            file_count: 0,
            additions: 0,
            deletions: 0,
            truncated: false,
        })
}

async fn drain_rewind_effects(app: &mut App, service: &mut ClientService, effects: &mut Effects) {
    while !effects.is_empty() {
        let done = tokio::time::timeout(WAIT, effects.join_next())
            .await
            .expect("rewind effect settles inside the wait budget")
            .expect("rewind effect present")
            .expect("rewind effect task");
        app.complete(service, done).await;
    }
}

async fn open_rewind_picker(
    app: &mut App,
    service: &mut ClientService,
    effects: &mut Effects,
    server: ServerId,
    session: &SessionKey,
    daemon: &FakeDaemon,
) {
    let mut updates = service.subscribe();
    tokio::time::timeout(WAIT, async {
        loop {
            // The list record carries no turn observation; the idle
            // state broadcast is what publishes the session as Idle.
            // Re-broadcast until it lands: one send can precede the
            // backend's subscription.
            daemon.broadcast_state(SESSION_ID, idle_state());
            app.refresh(service, server).await;
            let loaded = app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .is_some_and(|active| {
                    active.key == *session
                        && active
                            .items
                            .iter()
                            .filter(|item| item.kind == projection::ItemKind::UserText)
                            .count()
                            >= 2
                });
            let idle = app.session_activity() == Some(&SessionActivity::Idle);
            if loaded && idle {
                break;
            }
            updates.recv().await.expect("next Amaretto snapshot");
        }
    })
    .await
    .expect("both turns load");
    submit_text(app, service, effects, "/rewind").await;
    assert!(
        matches!(app.screen.route, Route::Rewind(_)),
        "the rewind picker opens (notice: {})",
        app.notice.text
    );
    drain_rewind_effects(app, service, effects).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewind_conflict_retries_with_typed_force_on_amaretto() {
    let directory = tempfile::tempdir().expect("temporary Amaretto directory");
    let scenario = rewind_scenario(directory.path())
        .rewind_conflicts(vec!["src/main.rs".to_owned(), "src/lib.rs".to_owned()]);
    let daemon = FakeDaemon::start(
        Scenario::default()
            .with_session(scenario)
            .with_model(model("test-model", &[]))
            .with_provider(ProviderStatus {
                name: "fake".to_owned(),
                auth_configured: true,
            }),
    )
    .await
    .expect("bind fake daemon");
    let (mut service, server, session) = amaretto_service(directory.path(), daemon.socket_path());
    service
        .ready_snapshot(server)
        .await
        .expect("the Amaretto profile becomes ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open the idle Amaretto conversation");
    let location = LocationKey::try_new(directory.path().to_str().expect("temporary path is text"))
        .expect("fixture directory");
    let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
    let mut effects = Effects::new();
    open_rewind_picker(
        &mut app,
        &mut service,
        &mut effects,
        server,
        &session,
        &daemon,
    )
    .await;

    app.key(&mut service, &mut effects, server, &location, key('s'))
        .await
        .expect("stage rewind");
    drain_rewind_effects(&mut app, &mut service, &mut effects).await;
    let staged = match &app.screen.route {
        Route::Rewind(view) => view.staged().cloned(),
        _ => None,
    };
    assert!(
        staged.is_some(),
        "the stage is confirmed (notice: {})",
        app.notice.text
    );
    app.key(&mut service, &mut effects, server, &location, key('c'))
        .await
        .expect("commit rewind");
    drain_rewind_effects(&mut app, &mut service, &mut effects).await;
    let conflict = match &app.screen.route {
        Route::Rewind(view) => view.conflict().map(<[String]>::to_vec),
        _ => None,
    };
    assert_eq!(
        conflict,
        Some(vec!["src/main.rs".to_owned(), "src/lib.rs".to_owned()]),
        "the typed conflicts reach the picker (notice: {})",
        app.notice.text
    );
    app.key(&mut service, &mut effects, server, &location, key('f'))
        .await
        .expect("retry the commit with force");
    drain_rewind_effects(&mut app, &mut service, &mut effects).await;
    let frames = daemon.received_of_type(SESSION_CHECKPOINT_REWIND);
    assert_eq!(frames.len(), 2, "one conflicting commit, one forced retry");
    assert_eq!(
        frames[0].body["force"],
        serde_json::json!(false),
        "the plain commit reached the daemon unforced"
    );
    assert_eq!(
        frames[1].body["force"],
        serde_json::json!(true),
        "the force retry reached the daemon with force set"
    );
    let conflict = match &app.screen.route {
        Route::Rewind(view) => view.conflict().map(<[String]>::to_vec),
        _ => None,
    };
    assert_eq!(conflict, None, "the forced commit settled the conflict");
    service.shutdown().await.expect("shut down the fake client");
    daemon.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conversation_only_rewind_stages_and_forks_on_amaretto() {
    let directory = tempfile::tempdir().expect("temporary Amaretto directory");
    // Conflicts are armed: a restoring commit would refuse, so only a
    // conversation-only commit can land.
    let scenario =
        rewind_scenario(directory.path()).rewind_conflicts(vec!["src/main.rs".to_owned()]);
    let daemon = FakeDaemon::start(
        Scenario::default()
            .with_session(scenario)
            .with_model(model("test-model", &[]))
            .with_provider(ProviderStatus {
                name: "fake".to_owned(),
                auth_configured: true,
            }),
    )
    .await
    .expect("bind fake daemon");
    let (mut service, server, session) = amaretto_service(directory.path(), daemon.socket_path());
    service
        .ready_snapshot(server)
        .await
        .expect("the Amaretto profile becomes ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open the idle Amaretto conversation");
    let location = LocationKey::try_new(directory.path().to_str().expect("temporary path is text"))
        .expect("fixture directory");
    let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
    let mut effects = Effects::new();
    open_rewind_picker(
        &mut app,
        &mut service,
        &mut effects,
        server,
        &session,
        &daemon,
    )
    .await;

    app.key(&mut service, &mut effects, server, &location, key('o'))
        .await
        .expect("toggle conversation-only scope");
    drain_rewind_effects(&mut app, &mut service, &mut effects).await;
    app.key(&mut service, &mut effects, server, &location, key('s'))
        .await
        .expect("stage conversation-only");
    drain_rewind_effects(&mut app, &mut service, &mut effects).await;
    let staged = match &app.screen.route {
        Route::Rewind(view) => view.staged().cloned(),
        _ => None,
    };
    assert!(
        staged.is_some(),
        "the conversation-only stage is confirmed (notice: {})",
        app.notice.text
    );
    app.key(&mut service, &mut effects, server, &location, key('c'))
        .await
        .expect("commit conversation-only");
    drain_rewind_effects(&mut app, &mut service, &mut effects).await;
    assert_eq!(
        daemon.received_of_type(SESSION_CHECKPOINT_REWIND).len(),
        0,
        "no restoring checkpoint rewind reached the daemon"
    );
    assert_eq!(
        daemon.received_of_type(SESSION_FORK).len(),
        1,
        "the plain fork carried the conversation"
    );
    // Fork landing is parked and lands from refresh, not inline.
    for _ in 0..100 {
        app.refresh(&mut service, server).await;
        if app.conversation.session.as_ref() != Some(&session) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_ne!(
        app.conversation.session.as_ref(),
        Some(&session),
        "a conversation-only rewind lands in the fork (notice: {})",
        app.notice.text
    );
    service.shutdown().await.expect("shut down the fake client");
    daemon.shutdown().await;
}
