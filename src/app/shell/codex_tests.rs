//! Codex sessions through the real update path against OpenClient's
//! scripted Codex app-server.
//!
//! OpenClient ships `fake-codex` as a binary only, so Cargo.toml builds it as
//! this package's binary from the same checkout the [patch] table names. The
//! tests spawn that child, exactly as a saved Codex profile reaches a daemon.

use std::sync::Arc;
use std::time::Duration;

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use harness_api::ApprovalPolicy;
use harness_api::PermissionPolicy;
use harness_api::SandboxPolicy;
use identity::LocationKey;
use identity::ServerId;
use storage_redb::StorageConfig;

use super::App;
use super::Route;
use crate::app::shell::effects::Effects;
use crate::app::shell::operations::Steering;
use crate::service::ClientService;

const WAIT: Duration = Duration::from_secs(10);

/// The Codex app-server double Cargo built beside this test executable.
fn fake_codex_program() -> std::path::PathBuf {
    let executable = std::env::current_exe().expect("the test executable path");
    let target = executable
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the cargo target directory");
    let program = target.join(format!("fake-codex{}", std::env::consts::EXE_SUFFIX));
    assert!(
        program.is_file(),
        "fake-codex was not built at {}; run the workspace test build",
        program.display()
    );
    program
}

struct Fixture {
    _state: tempfile::TempDir,
    service: ClientService,
    server: ServerId,
    location: LocationKey,
    updates: tokio::sync::broadcast::Receiver<Arc<runtime::ServerSnapshot>>,
}

fn connect() -> Fixture {
    let state = tempfile::tempdir().expect("isolated Margarita state");
    let mut service = ClientService::try_new(
        state.path().join("margarita.redb"),
        StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let server = ServerId::new();
    service
        .register_connector(
            server,
            Arc::new(backend_codex::CodexConnector(
                backend_codex::CodexSettings::new(fake_codex_program()),
            )),
            None,
            client_core::ServerLocality::Local,
        )
        .expect("register the Codex connector");
    let updates = service.subscribe();
    Fixture {
        _state: state,
        service,
        server,
        location: LocationKey::try_new("/srv/long").expect("fixture directory"),
        updates,
    }
}

async fn app(fixture: &mut Fixture) -> App {
    fixture
        .service
        .ready_snapshot(fixture.server)
        .await
        .expect("codex ready");
    let mut app = App::new(None, None);
    app.catalog.home = Some((fixture.location.clone(), fixture.server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.overview.project = Some((fixture.location.clone(), fixture.server));
    app.overview.focused = true;
    app.screen.route = Route::Overview;
    fixture
        .service
        .coordinator_mut()
        .select_server(fixture.server)
        .expect("select the launch server");
    app.refresh(&mut fixture.service, fixture.server).await;
    app
}

async fn join(effects: &mut Effects) -> super::Completion {
    tokio::time::timeout(WAIT, effects.join_next())
        .await
        .expect("the task settles")
        .expect("an effect was pending")
        .expect("the task succeeds")
}

/// Creates a session from the overview the way F7 or an initial prompt does,
/// completes the dispatch and opens the new session.
async fn create(
    fixture: &mut Fixture,
    app: &mut App,
    effects: &mut Effects,
    key: KeyEvent,
    text: Option<&str>,
) {
    if let Some(text) = text {
        app.overview.edit(|editor| editor.insert(text));
    }
    app.drive_new_location(&fixture.service, effects);
    let read = join(effects).await;
    app.complete(&mut fixture.service, read).await;
    super::update::overview::overview_key(
        &mut app.overview,
        &mut app.conversation,
        &mut app.screen,
        &mut app.catalog,
        &mut app.dispatches,
        &mut fixture.service,
        effects,
        fixture.server,
        &fixture.location,
        key,
    )
    .await
    .expect("request creation");
    let created = join(effects).await;
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(&mut fixture.service, fixture.server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.sessions.is_empty())
            {
                break;
            }
            fixture
                .updates
                .recv()
                .await
                .expect("created session update");
        }
    })
    .await
    .expect("created session publishes");
    app.complete(&mut fixture.service, created).await;
    app.drain_effects(&mut fixture.service, effects).await;
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "created session did not open: {:?}",
        app.notice
    );
}

/// Sends the prompt staged by the overview creation and waits for its turn.
async fn send_initial(fixture: &mut Fixture, app: &mut App, effects: &mut Effects) {
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(&mut fixture.service, fixture.server).await;
            app.drain_effects(&mut fixture.service, effects).await;
            app.send_new_prompt(&mut fixture.service, effects)
                .await
                .expect("initial prompt");
            if !effects.is_empty() {
                break;
            }
            fixture
                .updates
                .recv()
                .await
                .expect("active conversation update");
        }
    })
    .await
    .expect("initial prompt dispatches");
    let prompt = join(effects).await;
    app.complete(&mut fixture.service, prompt).await;
}

/// Submits one prompt in the open conversation and waits for the fake's echo.
async fn prompt(
    fixture: &mut Fixture,
    app: &mut App,
    effects: &mut Effects,
    text: &str,
    echo: &str,
) {
    app.edit(&mut fixture.service, |editor| {
        editor.set_text(text.to_owned());
        true
    });
    app.submit(&mut fixture.service, effects, Steering::Queue)
        .await
        .expect("submit the prompt");
    let prompt = join(effects).await;
    app.complete(&mut fixture.service, prompt).await;
    tokio::time::timeout(WAIT, async {
        loop {
            app.refresh(&mut fixture.service, fixture.server).await;
            if app.conversation.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .active
                    .as_ref()
                    .is_some_and(|active| active.items.iter().any(|item| item.body.contains(echo)))
            }) {
                break;
            }
            fixture.updates.recv().await.expect("turn update");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the turn never echoed {echo:?}"));
}

#[tokio::test]
async fn a_codex_prompt_creates_one_session_and_seeds_the_next_blank() {
    let mut fixture = connect();
    let mut app = app(&mut fixture).await;
    let mut effects = Effects::new();
    create(
        &mut fixture,
        &mut app,
        &mut effects,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        Some("my prompt here"),
    )
    .await;
    send_initial(&mut fixture, &mut app, &mut effects).await;
    assert!(
        !app.notice.text.contains("Prompt kept"),
        "the first prompt was not admitted: {:?}",
        app.notice
    );

    // The next blank at this location inherits the newest session's model.
    // Codex advertises no agent catalog, so waiting for one would block this
    // forever.
    app.screen.route = Route::Overview;
    app.catalog.new_choice = crate::app::catalog::NewChoice::default();
    app.catalog.new_choice_target = None;
    app.catalog
        .sync_new_location(&mut app.overview, &app.screen, &fixture.service);
    assert!(
        app.catalog.new_choice.seeded,
        "a harness without agents seeds once its model catalog is loaded"
    );
    assert_eq!(
        app.catalog
            .new_choice
            .model
            .as_ref()
            .map(|model| model.id.as_str()),
        Some("fake-model"),
        "the newest session's model seeds the blank"
    );
    assert!(matches!(
        app.catalog.new_choice.model_source,
        super::NewModelSource::Inherited
    ));

    fixture
        .service
        .shutdown()
        .await
        .expect("shut down fixture client");
}

#[tokio::test]
async fn codex_permission_cycles_reach_the_next_turn() {
    let mut fixture = connect();
    let mut app = app(&mut fixture).await;
    let mut effects = Effects::new();
    create(
        &mut fixture,
        &mut app,
        &mut effects,
        KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE),
        None,
    )
    .await;
    assert_eq!(
        app.permission_policy_now(),
        Some(PermissionPolicy::new(
            ApprovalPolicy::OnRequest,
            SandboxPolicy::ReadOnly
        )),
        "the footer shows the policy the thread reported"
    );

    app.cycle_permissions(
        &mut fixture.service,
        &mut effects,
        super::operations::PolicyHalf::Approval,
    )
    .expect("cycle the approval policy");
    let set = join(&mut effects).await;
    app.complete(&mut fixture.service, set).await;
    assert!(
        app.notice
            .text
            .contains("next turn: never · sandbox read only"),
        "approval cycle notice: {:?}",
        app.notice
    );
    prompt(
        &mut fixture,
        &mut app,
        &mut effects,
        "first turn",
        "[approval=never sandbox=readOnly]",
    )
    .await;

    app.cycle_permissions(
        &mut fixture.service,
        &mut effects,
        super::operations::PolicyHalf::Sandbox,
    )
    .expect("cycle the sandbox policy");
    let set = join(&mut effects).await;
    app.complete(&mut fixture.service, set).await;
    assert!(
        app.notice
            .text
            .contains("next turn: never · sandbox workspace write"),
        "sandbox cycle builds on the requested approval: {:?}",
        app.notice
    );
    prompt(
        &mut fixture,
        &mut app,
        &mut effects,
        "second turn",
        "[approval=never sandbox=workspaceWrite]",
    )
    .await;

    fixture
        .service
        .shutdown()
        .await
        .expect("shut down fixture client");
}
