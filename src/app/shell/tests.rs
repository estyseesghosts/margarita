// MA-02#12: service.shutdown().await sits on the success path of
// most async tests, so an earlier panic skips it. That is accepted
// here: on panic the tokio test runtime is dropped, which aborts
// the detached supervisor/storage tasks and the fake server task, so
// teardown relies on runtime drop rather than a shutdown guard (a
// guard cannot await the consuming shutdown(self) from Drop).
use crate::app::shell::operations::Compaction;
use crate::app::shell::operations::Steering;
use crate::app::shell::persist::Flush;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::app::shell::effects::Effects;
use crossterm::event::MouseButton;
use crossterm::event::MouseEventKind;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
#[cfg(unix)]
use fake_amaretto::session_meta;
#[cfg(unix)]
use fake_amaretto::FakeDaemon;
#[cfg(unix)]
use fake_amaretto::Scenario;
#[cfg(unix)]
use fake_amaretto::SessionScenario;
use fake_opencode::server::{FakeConfig, MessageGate};
use fake_opencode::FakeServer;
use identity::{LocationKey, ServerId, SessionId, SessionKey};
#[cfg(unix)]
use profiles::add_amaretto_profile;
#[cfg(unix)]
use profiles::amaretto_connector;
use profiles::{ServerEndpoint, TransportSecurity};
use runtime::SessionActivity;

use super::event_needs_draw;
use super::wheel_rows;
use harness_api::PermissionReply;

use super::{App, Completion, Draft, Route};
use crate::clipboard::ClipboardContent;
use crate::draft_store;
use crate::editor::Editor;
use crate::service::ClientService;

fn connect_fake(fake: &FakeServer) -> (tempfile::TempDir, ClientService, SessionKey) {
    let state = tempfile::tempdir().expect("isolated Margarita state");
    let mut service = ClientService::try_new(
        state.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let server = ServerId::new();
    let session = SessionKey::new(server, SessionId::try_new("ses_long").expect("fixture ID"));
    service
        .register_server(
            server,
            ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                .expect("fake endpoint"),
            None,
            Some(session.clone()),
            client_core::ServerLocality::Local,
        )
        .expect("register fake server");
    (state, service, session)
}

/// Refreshes `app` until `session` is on screen and its catalogs have been
/// read. The catalogs arrive after the conversation does, and a test that acts
/// in between is told that they are not loaded yet.
async fn wait_until_usable(
    app: &mut App,
    service: &mut ClientService,
    updates: &mut tokio::sync::broadcast::Receiver<std::sync::Arc<runtime::ServerSnapshot>>,
    session: &SessionKey,
) {
    let settled = |snapshot: &runtime::ServerSnapshot| {
        snapshot
            .active
            .as_ref()
            .is_some_and(|active| &active.key == session)
            && snapshot.catalog_for(session).is_some_and(|catalog| {
                let pending = |status: &runtime::CatalogStatus| {
                    matches!(
                        status,
                        runtime::CatalogStatus::Unloaded | runtime::CatalogStatus::Loading
                    )
                };
                !pending(&catalog.models.status)
                    && !pending(&catalog.agents.status)
                    && !pending(&catalog.commands.status)
            })
    };
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(service, session.server()).await;
            if app.conversation.snapshot.as_deref().is_some_and(settled) {
                break;
            }
            updates.recv().await.expect("next fake snapshot");
        }
    });
    ready
        .await
        .expect("the conversation opens and its catalogs are read");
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
        .expect("submit local command");
}

fn row_text(buffer: &ratatui::buffer::Buffer, row: u16) -> String {
    (0..buffer.area.width)
        .filter_map(|column| buffer.cell((column, row)))
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

/// Resident bytes of this test process for the manual measurement. No
/// unsafe code or extra dependency is needed.
#[cfg(windows)]
fn resident_bytes() -> Option<u64> {
    let pid = std::process::id();
    let script = format!("(Get-Process -Id {pid}).WorkingSet64");
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

#[cfg(unix)]
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages.saturating_mul(4096))
}

#[cfg(not(any(windows, unix)))]
fn resident_bytes() -> Option<u64> {
    None
}

#[tokio::test]
async fn catalog_popup_keeps_the_conversation_and_restores_it_on_escape() {
    let mut config = FakeConfig::long(1);
    config.models = vec![serde_json::json!({
        "modelID": "deepseek-4.1", "providerID": "opencode", "name": "DeepSeek",
        "type": "chat", "enabled": true, "variants": [{"id": "high"}]
    })];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .load_catalogs(server, location.clone())
        .await
        .expect("load fixture catalogs");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|s| s.active.as_ref())
                .is_some()
            {
                break;
            }
            updates.recv().await.expect("active conversation update");
        }
    })
    .await
    .expect("the active conversation publishes");
    app.edit(&mut service, |editor| {
        editor.set_text("a draft stays behind the popup".to_owned());
        true
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.catalog_for(&session))
                .is_some_and(|catalog| catalog.models.loaded().is_some())
            {
                break;
            }
            updates.recv().await.expect("catalog snapshot");
        }
    })
    .await
    .expect("models publish");

    app.open_catalog(crate::catalog::CatalogKind::Model)
        .expect("open bounded model picker");
    assert_eq!(
        app.screen.overlay_base,
        Some(super::OverlayBase::Conversation)
    );
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).expect("test backend");
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw popup");
    let buffer = terminal.backend().buffer();
    // Pane rule row: exactly one full-width ▔ row, title directly under it.
    let rule_row = (0..24)
        .find(|row| row_text(buffer, *row).trim_end() == "▔".repeat(100))
        .expect("overlay rule row");
    assert!(
        row_text(buffer, rule_row + 1).contains("Select model"),
        "title row: {:?}",
        row_text(buffer, rule_row + 1)
    );
    assert!(
        rule_row == 17,
        "pane height 5+2 body rows at 100x24: rule row {rule_row}"
    );
    assert!(
        row_text(buffer, 23).contains("esc to cancel"),
        "hints byline on last row: {:?}",
        row_text(buffer, 23)
    );
    assert!(
        row_text(buffer, 23).contains("enter to apply"),
        "hints byline on last row: {:?}",
        row_text(buffer, 23)
    );
    assert!(
        (0..24).any(|row| row_text(buffer, row).contains("DeepSeek")),
        "the bounded picker paints its rows"
    );
    assert!(
        app.screen.footer_hits.is_empty(),
        "footer clicks are disabled"
    );

    let mut tiny =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).expect("tiny backend");
    tiny.draw(|frame| app.render(frame)).expect("tiny popup");
    let tiny_buffer = tiny.backend().buffer();
    let tiny_text: String = (0..8)
        .map(|row| row_text(tiny_buffer, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        tiny_text.contains("esc to") || tiny_text.contains("↑/↓ to select"),
        "a tiny terminal keeps an escape hint: {tiny_text}"
    );
    assert_eq!(
        row_text(tiny_buffer, 7).trim_end(),
        "  ↑/↓ to select · enter"
    );

    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let mut effects = Effects::new();
    app.key(&mut service, &mut effects, server, &location, escape)
        .await
        .expect("dismiss picker");
    assert!(matches!(app.screen.route, Route::Conversation));
    assert_eq!(app.screen.overlay_base, None);
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text(),
        "a draft stays behind the popup"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn refusing_a_permission_targets_the_exact_request_without_a_prompt() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child)
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.permission().is_some() {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the child permission publishes");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("focus the permission");
    assert!(
        matches!(app.screen.route, Route::Permission(_)),
        "the request needs deliberate focus"
    );
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    )
    .await
    .expect("refuse the permission");
    assert!(matches!(app.screen.route, Route::Conversation));
    let interaction = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("permission settles")
        .expect("permission effect")
        .expect("permission task");
    app.complete(&mut service, interaction).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(
            state.permission_replies,
            vec![("perm_1".to_owned(), "reject".to_owned())]
        );
        assert!(
            state.admitted_prompts.is_empty(),
            "refusing a permission is not a prompt"
        );
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn dismissing_a_form_sends_no_answer_and_keeps_the_composer() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child)
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.form().is_some() {
                break;
            }
            updates.recv().await.expect("form update");
        }
    })
    .await
    .expect("the child form publishes");
    let form = app.form().cloned().expect("form");
    assert!(!form.stale);
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("focus the form");
    assert!(
        matches!(app.screen.route, Route::Question(_)),
        "the form needs deliberate focus"
    );
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await
    .expect("dismiss the form");
    assert!(matches!(app.screen.route, Route::Conversation));
    assert!(effects.is_empty(), "dismissing sends nothing");
    let state = fake.state();
    let state = state.lock().await;
    assert!(state.form_replies.is_empty());
    assert!(state.admitted_prompts.is_empty());
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_dismissed_form_reopens_from_f4_with_its_edits() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, _session) = connect_fake(&fake);
    let server = _session.server();
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child)
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Question(_)) {
                break;
            }
            updates.recv().await.expect("form update");
        }
    })
    .await
    .expect("the first arrival presents the form");
    if let Route::Question(question) = &mut app.screen.route {
        question.insert_text("kept");
    }
    app.screen.overlay_base = Some(super::OverlayBase::Conversation);
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await
    .expect("dismiss the form");
    assert!(matches!(app.screen.route, Route::Conversation));
    assert_eq!(
        app.screen.overlay_base, None,
        "dismissing a question form must not leak the overlay base"
    );
    assert!(effects.is_empty(), "dismissing sends nothing");

    // The question still waits, so the row above the prompt says so.
    app.notice.clear();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).expect("test backend");
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw the waiting conversation");
    let screen = terminal.backend().to_string();
    assert!(screen.contains("aiting for your answer"), "{screen}");
    assert!(!screen.contains("Waiting for permission"), "{screen}");
    assert!(
        app.next_wakeup()
            .is_some_and(|wait| wait <= Duration::from_secs(60)),
        "the age of the wait keeps up without a key press"
    );

    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("open the request picker");
    assert!(matches!(app.screen.route, Route::Requests));
    let form_index = app
        .permissions
        .requests
        .pending()
        .iter()
        .position(|request| {
            request.session.session().as_str() == "ses_child_idle"
                && request.kind == crate::requests::RequestKind::Form
        })
        .expect("the child form is in the picker");
    app.permissions.requests.select(form_index);
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("reopen the dismissed form");
    let Route::Question(question) = &app.screen.route else {
        panic!("the dismissed form reopens");
    };
    assert_eq!(
        question.text_input("reason"),
        "kept",
        "a dismissal is presentation-only and keeps safe edits"
    );
    assert!(effects.is_empty(), "reopening sends nothing");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn f4_lists_a_child_permission_and_dismissal_is_per_instance() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, _session) = connect_fake(&fake);
    let server = _session.server();
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child)
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Permission(_)) {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the first arrival presents the permission");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await
    .expect("dismiss the permission");
    assert!(matches!(app.screen.route, Route::Conversation));
    let permission_index = app
        .permissions
        .requests
        .pending()
        .iter()
        .position(|request| request.kind == crate::requests::RequestKind::Permission)
        .expect("the child permission is in the inbox");
    assert!(
        app.permissions.requests.pending()[permission_index].child,
        "the request is identified with its child owner"
    );

    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("the picker keeps a dismissed request actionable");
    assert!(matches!(app.screen.route, Route::Requests));
    app.permissions.requests.select(permission_index);
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("reopen the dismissed permission");
    assert!(matches!(app.screen.route, Route::Permission(_)));
    assert!(effects.is_empty(), "reviewing sends nothing");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn ctrl_x_cancels_the_exact_form_without_sending_an_answer() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, _session) = connect_fake(&fake);
    let server = _session.server();
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child.clone())
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Question(_)) {
                break;
            }
            updates.recv().await.expect("form update");
        }
    })
    .await
    .expect("the first arrival presents the form");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
    )
    .await
    .expect("cancel the form");
    assert!(matches!(app.screen.route, Route::Conversation));
    assert!(app.permissions.interaction_pending.contains(&child));
    let interaction = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("the cancel settles")
        .expect("one interaction effect")
        .expect("the interaction task");
    app.complete(&mut service, interaction).await;
    let state = fake.state();
    let state = state.lock().await;
    assert_eq!(
        state.form_cancels,
        vec![("ses_child_idle".to_owned(), "form_1".to_owned())],
        "the exact form is cancelled"
    );
    assert!(state.form_replies.is_empty(), "cancelling is not an answer");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_failed_shell_stop_is_reported_not_claimed_as_killed() {
    let mut config = FakeConfig::long(1);
    config.session_jobs.insert(
        "ses_long".to_owned(),
        vec![serde_json::json!({
            "id": "job_1", "sessionID": "ses_long", "kind": "shell", "status": "running",
            "command": "cargo test", "shellID": "sh_live"
        })],
    );
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session)
        .await
        .expect("open the fixture conversation");
    app.screen.route = Route::Jobs;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.jobs.selected_job().is_some() {
                break;
            }
            updates.recv().await.expect("job update");
        }
    })
    .await
    .expect("the shell job publishes");
    let job = app
        .conversation
        .jobs
        .selected_job()
        .cloned()
        .expect("running shell");
    fake.shutdown();
    let mut effects = Effects::new();
    app.kill_shell(&service, &mut effects, &job)
        .expect("dispatch the stop");
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("stop settles")
        .expect("stop effect")
        .expect("stop task");
    app.complete(&mut service, completion).await;
    assert_eq!(
        app.notice.tone,
        super::Tone::Error,
        "a failed stop reports an error notice, not silence"
    );
    assert!(
        !app.notice.text.is_empty() && app.notice.text != "Shell killed",
        "a failed stop names its failure instead of claiming success: {:?}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_catalog_completion_for_an_old_epoch_is_ignored() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.refresh(&mut service, server).await;
    app.catalog.new_choice.model = None;
    app.catalog.new_choice.model_source = super::NewModelSource::ServerDefault;
    app.catalog.new_choice.seeded = false;
    let model = harness_api::ModelRef {
        provider_id: "opencode".to_owned(),
        id: "deepseek-4.1".to_owned(),
        variant: None,
    };
    let epoch = service.snapshot(server).expect("ready snapshot").epoch;
    app.complete(
        &mut service,
        super::Completion::NewLocationRead {
            scope: super::NewLocationRead {
                server,
                location: location.clone(),
                epoch: identity::ConnectionEpoch::new(epoch.get().saturating_add(1)),
            },
            result: Ok(super::NewLocationDefaults {
                server_default: Some(model.clone()),
                project_pin: None,
                application_pin: None,
            }),
        },
    )
    .await;
    assert!(
        app.catalog.new_choice.model.is_none(),
        "an old epoch must not seed the blank session"
    );
    app.complete(
        &mut service,
        super::Completion::NewLocationRead {
            scope: super::NewLocationRead {
                server,
                location,
                epoch,
            },
            result: Ok(super::NewLocationDefaults {
                server_default: Some(model.clone()),
                project_pin: None,
                application_pin: None,
            }),
        },
    )
    .await;
    assert_eq!(
        app.catalog.new_choice.model,
        Some(model),
        "the current epoch still applies the server default"
    );
    service.shutdown().await.expect("shut down fixture client");
}

/// A settled revert that committed and forked into `fork`.
fn revert_forking(fork: SessionKey) -> runtime::RevertOutcome {
    let mut outcome = runtime::RevertOutcome::new(runtime::CommandOutcome::Succeeded);
    outcome.forked = Some(fork);
    outcome
}

#[tokio::test]
async fn a_committed_fork_rewind_lands_in_the_fork() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the source");
    let fork = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("fork session"),
    );
    let boundary = identity::MessageId::try_new("msg_boundary").expect("boundary message");

    app.complete(
        &mut service,
        Completion::Revert {
            session: session.clone(),
            step: super::RevertStep::Commit(boundary),
            result: client_core::OperationOutcome::new(
                client_core::OperationId::new(1),
                client_core::OperationKind::Revert,
                Some(session.clone()),
                Ok(revert_forking(fork.clone())),
            ),
        },
    )
    .await;
    // Parking lands on the next refresh, never inline in complete.
    assert_eq!(app.conversation.session, Some(session.clone()));
    app.refresh(&mut service, server).await;
    assert_eq!(
        app.conversation.session,
        Some(fork),
        "a committed rewind that forked lands in the fork"
    );
    assert_eq!(app.notice.text, "Forked into a new session");
}

#[tokio::test]
async fn a_revert_fork_does_not_steal_a_newer_navigation() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the source");
    let other = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("other session"),
    );
    app.open(&mut service, other.clone())
        .await
        .expect("navigate away before the rewind settles");
    let boundary = identity::MessageId::try_new("msg_boundary").expect("boundary message");
    let fork = SessionKey::new(server, SessionId::try_new("ses_fork").expect("fork"));

    app.complete(
        &mut service,
        Completion::Revert {
            session: session.clone(),
            step: super::RevertStep::Commit(boundary),
            result: client_core::OperationOutcome::new(
                client_core::OperationId::new(2),
                client_core::OperationKind::Revert,
                Some(session),
                Ok(revert_forking(fork)),
            ),
        },
    )
    .await;
    assert_eq!(
        app.conversation.session,
        Some(other),
        "the later navigation keeps the visible session"
    );
    assert_ne!(app.notice.text, "Forked into a new session");
}

#[tokio::test]
async fn a_fork_completion_does_not_open_over_a_newer_navigation() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    config.request_delay = Some(Duration::from_millis(200));
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the source conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .any(|summary| summary.key.session().as_str() == "ses_second")
            }) {
                break;
            }
            updates.recv().await.expect("second session update");
        }
    })
    .await
    .expect("both sessions publish");
    app.edit(&mut service, |editor| {
        editor.insert("/fork");
        true
    });
    let mut effects = Effects::new();
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("dispatch the fork");
    let second = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("second session"),
    );
    app.open(&mut service, second.clone())
        .await
        .expect("navigate to the other conversation");
    let mutation = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("fork settles")
        .expect("fork effect")
        .expect("fork task");
    app.complete(&mut service, mutation).await;
    assert_eq!(
        app.conversation.session,
        Some(second),
        "the later navigation owns the visible session"
    );
    assert_ne!(
        app.notice.text, "Forked into a new session",
        "a stale fork must not claim navigation"
    );
    let state = fake.state();
    let state = state.lock().await;
    assert_eq!(state.config.sessions.len(), 3, "the server still forked");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn queue_mutation_refuses_a_row_that_is_no_longer_pending() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let accept = SessionKey::new(
        server,
        SessionId::try_new("ses_accept").expect("acceptance session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, accept)
        .await
        .expect("open the acceptance conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.snapshot.as_ref().is_some_and(|snapshot| {
                !snapshot.inbox.is_empty()
                    && snapshot.active.as_ref().is_some_and(|active| {
                        Some(&active.key) == app.conversation.session.as_ref()
                    })
            }) {
                break;
            }
            updates.recv().await.expect("inbox update");
        }
    })
    .await
    .expect("the queue publishes");
    app.open_queue();
    assert!(matches!(app.screen.route, Route::Queue));
    let stale = crate::queues::QueueIdentity::Server(
        identity::MessageId::try_new("msg_gone").expect("stale id"),
    );
    app.queue.select(Some(stale.clone()));
    let mut effects = Effects::new();
    let steal = app.queue_key(
        &mut service,
        &mut effects,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
    );
    assert!(steal.is_err(), "a vanished row cannot be steered");
    assert!(effects.is_empty(), "nothing was dispatched");
    assert!(!app.queue.pending());
    app.queue.confirm(Some(stale));
    let cancel = app.queue_key(
        &mut service,
        &mut effects,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
    );
    assert!(cancel.is_err(), "a vanished row cannot be cancelled");
    assert!(effects.is_empty(), "nothing was dispatched");
    assert!(!app.queue.pending());
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty());
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn busy_enter_queues_and_f6_steers_explicitly() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let snapshot = service
        .ready_snapshot(server)
        .await
        .expect("ready fake session");
    let mut snapshot = (*snapshot).clone();
    let summary = Arc::make_mut(&mut snapshot.sessions)
        .iter_mut()
        .find(|summary| summary.key == session)
        .expect("fixture session summary");
    summary.activity = SessionActivity::Busy;

    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app.composer
        .drafts
        .insert(session.clone(), Draft::default());
    let mut effects = Effects::new();

    submit_text(&mut app, &mut service, &mut effects, "queued follow-up").await;
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("the queued prompt settles")
        .expect("one prompt task")
        .expect("prompt completion");
    app.complete(&mut service, completion).await;

    if let Some(draft) = app.composer.drafts.get_mut(&session) {
        draft.editor.set_text("steer this now".to_owned());
        draft.pending = false;
    }
    app.submit(&mut service, &mut effects, Steering::Steer)
        .await
        .expect("submit explicit steer");
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("the steered prompt settles")
        .expect("one prompt task")
        .expect("prompt completion");
    app.complete(&mut service, completion).await;

    let state = fake.state();
    let state = state.lock().await;
    let deliveries: Vec<&str> = state
        .admitted_prompts
        .iter()
        .filter_map(|prompt| prompt["delivery"].as_str())
        .collect();
    assert_eq!(
        deliveries,
        ["queue", "steer"],
        "a busy Enter queues while the explicit steer key steers"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_dead_dispatch_releases_its_draft_so_enter_sends_again() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let snapshot = service
        .ready_snapshot(session.server())
        .await
        .expect("ready fake session");

    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(snapshot);
    app.composer
        .drafts
        .insert(session.clone(), Draft::default());
    let mut effects: Effects = Effects::new();

    // A dispatch that dies never sends its completion.
    let task = effects.spawn(async move { panic!("dispatch died before settling") });
    app.track_settling(task.id(), &session, Compaction::Inactive);
    assert!(
        app.composer.drafts[&session].pending,
        "the dispatch holds the draft"
    );

    let Some(Err(error)) = effects.join_next_with_id().await else {
        panic!("the panicking dispatch fails its join");
    };
    app.task_failed(&error);
    assert!(
        !app.composer.drafts[&session].pending,
        "a dead dispatch must not hold the draft pending"
    );
    assert!(app.dispatches.is_empty(), "the failed task is forgotten");
    assert_eq!(
        app.notice.text, "An operation failed unexpectedly · details in margarita.log",
        "the failure surfaces through the existing notice"
    );

    if let Some(draft) = app.composer.drafts.get_mut(&session) {
        draft.editor.set_text("send after the failure".to_owned());
    }
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("submit after the failure");
    assert_eq!(
        effects.len(),
        1,
        "Enter dispatches again instead of silently doing nothing"
    );
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("the retried prompt settles")
        .expect("one prompt task")
        .expect("prompt completion");
    app.complete(&mut service, completion).await;
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn busy_server_command_takes_the_composer_delivery_and_client_commands_run_now() {
    let mut config = FakeConfig::long(1);
    config.commands = vec![serde_json::json!({
        "name": "review",
        "description": "Review the change"
    })];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .load_catalogs(server, location)
        .await
        .expect("request precise location catalog");
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if snapshot
                    .catalog_for(&session)
                    .is_some_and(|catalog| catalog.commands.loaded().is_some())
                {
                    break snapshot;
                }
            }
            updates.recv().await.expect("next fake server snapshot");
        }
    })
    .await
    .expect("location catalog publishes");
    let mut snapshot = (*snapshot).clone();
    let summary = Arc::make_mut(&mut snapshot.sessions)
        .iter_mut()
        .find(|summary| summary.key == session)
        .expect("fixture session summary");
    summary.activity = SessionActivity::Busy;

    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app.composer
        .drafts
        .insert(session.clone(), Draft::default());
    let mut effects = Effects::new();

    // A busy Enter on a server command queues it behind the turn.
    submit_text(&mut app, &mut service, &mut effects, "/review now").await;
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("the queued command settles")
        .expect("one command task")
        .expect("command completion");
    app.complete(&mut service, completion).await;

    // The explicit steer key steers the same command into the turn.
    if let Some(draft) = app.composer.drafts.get_mut(&session) {
        draft.editor.set_text("/review later".to_owned());
        draft.pending = false;
    }
    app.submit(&mut service, &mut effects, Steering::Steer)
        .await
        .expect("submit explicit steer of a command");
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("the steered command settles")
        .expect("one command task")
        .expect("command completion");
    app.complete(&mut service, completion).await;

    // A client-side command never reaches the server, busy or not.
    let detailed_before = app.screen.detailed;
    if let Some(draft) = app.composer.drafts.get_mut(&session) {
        draft.editor.set_text("/transcript".to_owned());
        draft.pending = false;
    }
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("submit a client-side command while busy");
    assert_ne!(
        app.screen.detailed, detailed_before,
        "/transcript toggles at once"
    );

    let state = fake.state();
    let state = state.lock().await;
    let runs: Vec<(&str, &str)> = state
        .command_runs
        .iter()
        .map(|body| {
            (
                body["delivery"].as_str().unwrap_or("none"),
                body["name"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        runs,
        [("queue", "review"), ("steer", "review")],
        "a busy Enter queues the command and the steer key steers it"
    );
    assert!(
        state.admitted_prompts.is_empty(),
        "client-side and server commands are not prompts"
    );
    drop(state);
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn pending_permission_never_replaces_a_typed_draft() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, _session) = connect_fake(&fake);
    let server = _session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child.clone())
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Permission(_)) {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the first arrival presents the permission");

    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &identity::LocationKey::try_new("/home/terezi/workdir/acceptance")
            .expect("fixture directory"),
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await
    .expect("dismiss the permission");
    assert!(matches!(app.screen.route, Route::Conversation));
    if let Some(draft) = app.composer.drafts.get_mut(&child) {
        draft.editor.set_text("half-written prompt".to_owned());
    }

    for _ in 0..3 {
        app.refresh(&mut service, server).await;
    }
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "a typed draft keeps the request out of the foreground"
    );
    assert_eq!(
        app.composer
            .drafts
            .get(&child)
            .expect("draft")
            .editor
            .text(),
        "half-written prompt",
        "the request never overwrites the draft"
    );
    assert!(app.permissions.requests.needs_input(Some(&child)));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn child_permission_auto_presents_while_parent_is_displayed() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let parent = SessionKey::new(
        server,
        SessionId::try_new("ses_accept").expect("parent session"),
    );
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child session"),
    );
    let mut app = App::new(None, None);
    // Seed the child's request into the inbox the way a live
    // PermissionAsked event would: visit the child with a typed draft
    // held, so the request is known but not yet presented, then go
    // back to the parent and let the draft go.
    app.open(&mut service, child.clone())
        .await
        .expect("open the child conversation");
    if let Some(draft) = app.composer.drafts.get_mut(&child) {
        draft.editor.set_text("hold the prompt".to_owned());
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.permissions.requests.needs_input(Some(&child)) {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the child's permission publishes");
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "a typed draft keeps the request out of the foreground"
    );
    if let Some(draft) = app.composer.drafts.get_mut(&child) {
        draft.editor.set_text(String::new());
    }
    app.open(&mut service, parent.clone())
        .await
        .expect("open the parent conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Permission(_)) {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the child's permission presents over the parent");
    assert_eq!(app.conversation.session, Some(parent.clone()));
    assert!(app.permissions.requests.needs_input(Some(&parent)));
    assert!(app.permissions.requests.needs_input(Some(&child)));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn child_permission_auto_presents_while_child_is_displayed() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let parent = SessionKey::new(
        server,
        SessionId::try_new("ses_accept").expect("parent session"),
    );
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, parent)
        .await
        .expect("open the parent conversation");
    app.open_child_session(&mut service, &child)
        .await
        .expect("open the child conversation");
    assert_eq!(app.conversation.session, Some(child.clone()));
    assert!(
        app.conversation.parent.is_some(),
        "viewing the child keeps its parent"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Permission(_)) {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the child's permission presents over the child");
    assert_eq!(app.conversation.session, Some(child));
    service.shutdown().await.expect("shut down fixture client");
}

/// Visits `session` with a typed draft held so its pending request is
/// known to the inbox but never presented, then clears the draft.
/// The fake server only reads pending lists for the active session,
/// so this is how a request enters the inbox the way a live event
/// would deliver it.
async fn seed_request_for(
    app: &mut App,
    service: &mut ClientService,
    server: identity::ServerId,
    session: &SessionKey,
) {
    app.open(service, session.clone())
        .await
        .expect("open the seeding session");
    if let Some(draft) = app.composer.drafts.get_mut(session) {
        draft.editor.set_text("hold the prompt".to_owned());
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        app.refresh(service, server).await;
        if app
            .permissions
            .requests
            .pending()
            .iter()
            .any(|request| &request.session == session)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out seeding a request for {session}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if let Some(draft) = app.composer.drafts.get_mut(session) {
        draft.editor.set_text(String::new());
    }
}

fn acceptance_without_tree_prompts() -> FakeConfig {
    let mut config = FakeConfig::acceptance(1_700_000_000_000);
    config.permissions.remove("ses_child_running");
    config.forms.remove("ses_child_idle");
    config
}

fn add_permission(config: &mut FakeConfig, session: &str, id: &str) {
    config.permissions.insert(
        session.to_owned(),
        vec![serde_json::json!({
            "id": id, "sessionID": session,
            "action": "shell", "resources": ["/tmp"],
            "save": ["once"], "message": "Proceed?"
        })],
    );
}

#[tokio::test]
async fn parent_permission_auto_presents_while_a_child_is_displayed() {
    let mut config = acceptance_without_tree_prompts();
    add_permission(&mut config, "ses_accept", "perm_parent");
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let parent = SessionKey::new(server, SessionId::try_new("ses_accept").expect("parent"));
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child"),
    );
    let mut app = App::new(None, None);
    seed_request_for(&mut app, &mut service, server, &parent).await;
    app.open_child_session(&mut service, &child)
        .await
        .expect("open the child");
    let mut updates = service.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Permission(_)) {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the parent permission presents over the child");
    assert_eq!(app.conversation.session, Some(child));
    let Route::Permission(screen) = &app.screen.route else {
        panic!("a permission is presented")
    };
    assert_eq!(screen.view.request.session_id.as_str(), "ses_accept");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn sibling_form_auto_presents_while_a_child_is_displayed() {
    let mut config = acceptance_without_tree_prompts();
    config.forms.insert(
            "ses_child_idle".to_owned(),
            vec![serde_json::json!({
                "id": "form_1", "sessionID": "ses_child_idle",
                "title": "Which cache should the workflow keep?",
                "fields": [
                    {"key": "reason", "type": "string", "title": "Reason", "required": true},
                    {"key": "include_target", "type": "boolean", "title": "Cache target/"},
                    {"key": "scope", "type": "string", "title": "Scope", "required": true,
                     "options": [{"value": "lock", "label": "Lockfile"}, {"value": "all", "label": "Whole workspace"}, {"value": "none", "label": "No cache"}]},
                    {"key": "notes", "type": "multiselect", "title": "Notes",
                     "options": [{"value": "linux", "label": "Linux"}, {"value": "windows", "label": "Windows"}, {"value": "macos", "label": "macOS"}]}
                ]
            })],
        );
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let idle = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("sibling"),
    );
    let running = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child"),
    );
    let mut app = App::new(None, None);
    seed_request_for(&mut app, &mut service, server, &idle).await;
    app.open(&mut service, running.clone())
        .await
        .expect("open the running child");
    let mut updates = service.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Question(_)) {
                break;
            }
            updates.recv().await.expect("form update");
        }
    })
    .await
    .expect("the sibling form presents over the child");
    assert_eq!(app.conversation.session, Some(running));
    let Route::Question(question) = &app.screen.route else {
        panic!("a form is presented")
    };
    assert_eq!(question.form().session_id.as_str(), "ses_child_idle");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn sibling_form_double_submit_dispatches_once() {
    let mut config = acceptance_without_tree_prompts();
    config.forms.insert(
            "ses_child_idle".to_owned(),
            vec![serde_json::json!({
                "id": "form_1", "sessionID": "ses_child_idle",
                "title": "Which cache should the workflow keep?",
                "fields": [
                    {"key": "reason", "type": "string", "title": "Reason", "required": true},
                    {"key": "include_target", "type": "boolean", "title": "Cache target/"},
                    {"key": "scope", "type": "string", "title": "Scope", "required": true,
                     "options": [{"value": "lock", "label": "Lockfile"}, {"value": "all", "label": "Whole workspace"}, {"value": "none", "label": "No cache"}]},
                    {"key": "notes", "type": "multiselect", "title": "Notes",
                     "options": [{"value": "linux", "label": "Linux"}, {"value": "windows", "label": "Windows"}, {"value": "macos", "label": "macOS"}]}
                ]
            })],
        );
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let idle = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("sibling"),
    );
    let running = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child"),
    );
    let mut app = App::new(None, None);
    seed_request_for(&mut app, &mut service, server, &idle).await;
    app.open(&mut service, running.clone())
        .await
        .expect("open the running child");
    let mut updates = service.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Question(_)) {
                break;
            }
            updates.recv().await.expect("form update");
        }
    })
    .await
    .expect("the sibling form presents over the child");
    assert_eq!(app.conversation.session, Some(running.clone()));
    let Route::Question(question) = &mut app.screen.route else {
        panic!("a form is presented");
    };
    question.insert_text("because cache");
    // Tab past the boolean to the scope select, then pick an option.
    question.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    question.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    question.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let mut effects = Effects::new();
    let submit = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
    super::update::permissions::question_key(
        &mut app.screen,
        &mut app.permissions,
        &app.conversation,
        &mut app.dispatches,
        &mut app.notice,
        &mut service,
        &mut effects,
        submit,
    )
    .expect("first submit dispatches");
    assert!(
        app.permissions.interaction_pending.contains(&idle),
        "the form session is pending after the first submit"
    );
    super::update::permissions::question_key(
        &mut app.screen,
        &mut app.permissions,
        &app.conversation,
        &mut app.dispatches,
        &mut app.notice,
        &mut service,
        &mut effects,
        submit,
    )
    .expect("second submit is a no-op while pending");
    assert_eq!(
        effects.len(),
        1,
        "a second submit while the first is in flight dispatches nothing"
    );
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("reply settles")
        .expect("one interaction effect")
        .expect("the interaction task");
    app.complete(&mut service, completion).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(
            state.form_replies.len(),
            1,
            "exactly one form reply is sent"
        );
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn foreign_tree_request_never_presents_or_counts_for_this_tree() {
    let mut config = acceptance_without_tree_prompts();
    add_permission(&mut config, "ses_old_one", "perm_foreign");
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let foreign = SessionKey::new(server, SessionId::try_new("ses_old_one").expect("foreign"));
    let parent = SessionKey::new(server, SessionId::try_new("ses_accept").expect("parent"));
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child"),
    );
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut app = App::new(None, None);
    seed_request_for(&mut app, &mut service, server, &foreign).await;
    app.open(&mut service, child.clone())
        .await
        .expect("open the child");
    for _ in 0..10 {
        app.refresh(&mut service, server).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "the foreign prompt never presents"
    );
    assert!(!app.permissions.requests.needs_input(Some(&child)));
    assert!(!app.permissions.requests.needs_input(Some(&parent)));
    assert!(app.permissions.requests.needs_input(Some(&foreign)));
    assert!(
        app.permissions.requests.needs_input(None),
        "retained for the overview"
    );
    assert!(app.permissions.requests.first_visible_for(&child).is_none());
    assert!(app
        .permissions
        .requests
        .pending_for_tree(Some(&child))
        .is_empty());
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("f4 with only a foreign request");
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "f4 does not list another tree"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn f4_lists_only_the_displayed_trees_requests() {
    let mut config = FakeConfig::acceptance(1_700_000_000_000);
    add_permission(&mut config, "ses_old_one", "perm_foreign");
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let foreign = SessionKey::new(server, SessionId::try_new("ses_old_one").expect("foreign"));
    let running = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("running child"),
    );
    let idle = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("idle child"),
    );
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut app = App::new(None, None);
    seed_request_for(&mut app, &mut service, server, &foreign).await;
    seed_request_for(&mut app, &mut service, server, &running).await;
    seed_request_for(&mut app, &mut service, server, &idle).await;
    app.open(&mut service, running.clone())
        .await
        .expect("open the running child");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("open the picker");
    assert!(matches!(app.screen.route, Route::Requests));
    let listed: Vec<SessionKey> = app
        .permissions
        .requests
        .pending_for_tree(app.conversation.session.as_ref())
        .iter()
        .map(|r| r.session.clone())
        .collect();
    assert_eq!(listed.len(), 3, "only this tree is listed: {listed:?}");
    assert!(listed.contains(&running) && listed.contains(&idle));
    assert!(!listed.contains(&foreign));
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .await
    .expect("move within the tree list");
    let selected = app
        .permissions
        .requests
        .selected_request(app.conversation.session.as_ref())
        .expect("a tree row is selected");
    assert!(
        selected.session == running || selected.session == idle,
        "selection stays in the tree"
    );
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("open the selected tree request");
    assert!(
        matches!(app.screen.route, Route::Permission(_) | Route::Question(_)),
        "a tree request opens"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn queue_overlay_cancels_the_exact_second_entry() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let accept = SessionKey::new(
        server,
        SessionId::try_new("ses_accept").expect("acceptance session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, accept)
        .await
        .expect("open the acceptance conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.inbox.len() == 2
                    && snapshot.active.as_ref().is_some_and(|active| {
                        Some(&active.key) == app.conversation.session.as_ref()
                    })
            }) {
                break;
            }
            updates.recv().await.expect("inbox update");
        }
    })
    .await
    .expect("both queued prompts publish");

    app.open_queue();
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &identity::LocationKey::try_new("/home/terezi/workdir/acceptance")
            .expect("fixture directory"),
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .await
    .expect("select the second entry");
    assert_eq!(
        app.queue.selection().cloned(),
        Some(crate::queues::QueueIdentity::Server(
            identity::MessageId::try_new("msg_queue_2").expect("second id")
        )),
        "navigation selects the second row exactly"
    );
    let location = identity::LocationKey::try_new("/home/terezi/workdir/acceptance")
        .expect("fixture directory");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
    )
    .await
    .expect("ask to cancel");
    assert!(app.queue.confirmation().is_some());
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
    )
    .await
    .expect("cancel the selected entry");
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("the cancel settles")
        .expect("one queue task")
        .expect("queue completion");
    app.complete(&mut service, completion).await;

    let state = fake.state();
    let state = state.lock().await;
    let remaining: Vec<&str> = state
        .config
        .inbox
        .get("ses_accept")
        .expect("fixture inbox")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        remaining,
        ["msg_queue_1"],
        "only the selected second entry was cancelled"
    );
    assert!(app.queue.confirmation().is_none());
    assert!(!app.queue.pending());
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_refused_goal_change_puts_the_typed_command_back() {
    let state = tempfile::tempdir().expect("isolated state");
    let mut service = ClientService::try_new(
        state.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let session = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_goal").expect("session"),
    );
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.composer
        .drafts
        .insert(session.clone(), Draft::default());
    // The composer was cleared when `/goal` was sent; the refusal comes back.
    app.complete(
        &mut service,
        super::Completion::GoalChange {
            session: session.clone(),
            text: super::Notice::error("Goal not changed · rejected".to_owned()),
            restore: Some("/goal ship it".to_owned()),
            echo: None,
        },
    )
    .await;
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text(),
        "/goal ship it",
        "the refused command is back in the composer"
    );
    assert!(app.notice.text.contains("Goal not changed"));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_confirmed_goal_change_echoes_and_a_refused_one_does_not() {
    let state = tempfile::tempdir().expect("isolated state");
    let mut service = ClientService::try_new(
        state.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let session = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_echo_app").expect("session"),
    );
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.complete(
        &mut service,
        super::Completion::GoalChange {
            session: session.clone(),
            text: super::Notice::info("Goal updated".to_owned()),
            restore: None,
            echo: Some("Goal set: ship it".to_owned()),
        },
    )
    .await;
    let echoed = app
        .conversation
        .goal_echoes
        .merge(&session, &projection::TranscriptRows::new(), true)
        .expect("a confirmed change is echoed");
    assert_eq!(echoed.len(), 1);
    assert_eq!(
        echoed.first().expect("row").body,
        "Goal set: ship it",
        "the echo is the user-message row"
    );

    let mut refused = App::new(None, None);
    refused.conversation.session = Some(session.clone());
    refused
        .complete(
            &mut service,
            super::Completion::GoalChange {
                session: session.clone(),
                text: super::Notice::error("Goal not changed · rejected".to_owned()),
                restore: Some("/goal ship it".to_owned()),
                echo: None,
            },
        )
        .await;
    assert!(
        refused
            .conversation
            .goal_echoes
            .merge(&session, &projection::TranscriptRows::new(), true)
            .is_none(),
        "a refused change leaves no row"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_recall_updates_the_captured_session_after_a_route_switch() {
    let state = tempfile::tempdir().expect("isolated state");
    let mut service = ClientService::try_new(
        state.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let server = ServerId::new();
    let visible = SessionKey::new(server, SessionId::try_new("ses_visible").expect("session"));
    let captured = SessionKey::new(server, SessionId::try_new("ses_captured").expect("session"));
    let mut app = App::new(None, None);
    app.conversation.session = Some(visible.clone());
    app.composer
        .drafts
        .insert(visible.clone(), Draft::default());
    app.composer
        .drafts
        .insert(captured.clone(), Draft::default());
    app.complete(
        &mut service,
        super::Completion::Queue {
            session: captured.clone(),
            text: super::Notice::info("Recalled the queued prompt".to_owned()),
            recalled: Some("held prompt".to_owned()),
        },
    )
    .await;
    assert_eq!(
        app.composer
            .drafts
            .get(&captured)
            .expect("captured draft")
            .editor
            .text(),
        "held prompt",
        "the capture, not the visible route, owns the recalled text"
    );
    assert_eq!(
        app.composer
            .drafts
            .get(&visible)
            .expect("visible draft")
            .editor
            .text(),
        "",
        "switching routes never borrow another session's recall"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_stale_permission_policy_never_replaces_the_visible_session() {
    let state = tempfile::tempdir().expect("isolated state");
    let mut service = ClientService::try_new(
        state.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let server = ServerId::new();
    let visible = SessionKey::new(server, SessionId::try_new("ses_visible").expect("session"));
    let child = SessionKey::new(server, SessionId::try_new("ses_child").expect("session"));
    let mut app = App::new(None, None);
    app.conversation.session = Some(visible.clone());
    app.complete(
        &mut service,
        super::Completion::PermissionPolicy {
            session: child,
            location: "/srv/child".to_owned(),
            result: Ok(harness_api::PermissionPolicy::new(
                harness_api::ApprovalPolicy::Never,
                harness_api::SandboxPolicy::DangerFullAccess,
            )),
        },
    )
    .await;
    assert!(
        app.permissions.policy.is_none(),
        "a child read never describes the visible session"
    );
    app.complete(
        &mut service,
        super::Completion::PermissionPolicy {
            session: visible,
            location: "/srv/visible".to_owned(),
            result: Ok(harness_api::PermissionPolicy::new(
                harness_api::ApprovalPolicy::OnRequest,
                harness_api::SandboxPolicy::WorkspaceWrite,
            )),
        },
    )
    .await;
    let policy = app.permissions.policy.as_ref().expect("visible policy");
    assert_eq!(policy.location, "/srv/visible");
    assert!(matches!(
        policy.result,
        Ok(harness_api::PermissionPolicy {
            approval: harness_api::ApprovalPolicy::OnRequest,
            sandbox: harness_api::SandboxPolicy::WorkspaceWrite,
            ..
        })
    ));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn an_unsupported_native_review_explains_itself() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let snapshot = service
        .ready_snapshot(server)
        .await
        .expect("ready fake session");
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(snapshot);
    app.composer.drafts.insert(
        session,
        Draft {
            editor: Editor::with_text("/review".to_owned()),
            ..Draft::default()
        },
    );
    let mut effects = Effects::new();
    let error = app
        .submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect_err("native review is refused");
    assert!(
        error.to_string().contains("native review is unavailable"),
        "{error}"
    );
    assert!(effects.is_empty());
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn review_falls_back_to_an_advertised_server_command() {
    let mut config = FakeConfig::long(1);
    config.commands = vec![serde_json::json!({"name": "review", "description": "Review"})];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .load_catalogs(server, location)
        .await
        .expect("request precise location catalog");
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if snapshot
                    .catalog_for(&session)
                    .is_some_and(|catalog| catalog.commands.loaded().is_some())
                {
                    break snapshot;
                }
            }
            updates.recv().await.expect("next fake server snapshot");
        }
    })
    .await
    .expect("location catalog publishes");
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(snapshot);
    app.composer.drafts.insert(
        session,
        Draft {
            editor: Editor::with_text("/review".to_owned()),
            ..Draft::default()
        },
    );
    let mut effects = Effects::new();
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("fall through to the advertised command");
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("review command settles")
        .expect("one command effect")
        .expect("command task");
    app.complete(&mut service, completion).await;
    let state = fake.state();
    let state = state.lock().await;
    assert!(state.admitted_prompts.is_empty());
    assert_eq!(state.command_runs.len(), 1);
    assert_eq!(state.command_runs[0]["name"], "review");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn two_pending_interactions_settle_out_of_order_by_session() {
    let mut config = acceptance_without_tree_prompts();
    add_permission(&mut config, "ses_child_running", "perm_1");
    config.permissions.insert(
        "ses_child_idle".to_owned(),
        vec![serde_json::json!({
            "id": "perm_2", "sessionID": "ses_child_idle",
            "action": "shell", "resources": ["/tmp"],
            "save": ["once"], "message": "Second request?"
        })],
    );
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let running = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("running child"),
    );
    let idle = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("idle child"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, running.clone())
        .await
        .expect("open the running child");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.permission().is_some() {
                break;
            }
            updates.recv().await.expect("first permission");
        }
    })
    .await
    .expect("the first permission publishes");
    let Route::Permission(first_permission) = &app.screen.route else {
        panic!("the first permission is presented");
    };
    let first_key = crate::requests::permission_key(&first_permission.view);
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("focus the first permission");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    )
    .await
    .expect("refuse the first permission");
    assert!(app.permissions.interaction_pending.contains(&running));
    // The answered request stays listed until its reply settles; keep the
    // inbox from presenting it again over the idle child.
    app.permissions.requests.dismiss_key(first_key);
    app.open(&mut service, idle.clone())
        .await
        .expect("open the idle child");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.permission().is_some() {
                break;
            }
            updates.recv().await.expect("second permission");
        }
    })
    .await
    .expect("the second permission publishes");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("focus the second permission");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    )
    .await
    .expect("refuse the second permission");
    assert!(app.permissions.interaction_pending.contains(&idle));
    let mut completions = Vec::new();
    for _ in 0..2 {
        completions.push(
            tokio::time::timeout(Duration::from_secs(5), effects.join_next())
                .await
                .expect("interaction settles")
                .expect("interaction effect")
                .expect("interaction task"),
        );
    }
    let mut idle_completion = None;
    let mut running_completion = None;
    for completion in completions {
        match &completion {
            super::Completion::Interaction { session, .. } if *session == idle => {
                idle_completion = Some(completion);
            }
            super::Completion::Interaction { session, .. } if *session == running => {
                running_completion = Some(completion);
            }
            _ => panic!("unexpected interaction completion"),
        }
    }
    let idle_completion = idle_completion.expect("idle completion");
    let running_completion = running_completion.expect("running completion");
    app.notice.clear();
    app.complete(&mut service, idle_completion).await;
    assert_eq!(app.notice.text, "Reply recorded");
    assert!(
        app.permissions.interaction_pending.contains(&running),
        "the other session's reply is still pending"
    );
    app.complete(&mut service, running_completion).await;
    assert!(
        app.permissions.interaction_pending.is_empty(),
        "both replies have settled"
    );
    assert_eq!(
        app.notice.text, "Reply recorded",
        "the later completion for another session does not clear this notice"
    );
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.permission_replies.len(), 2);
        for id in ["perm_1", "perm_2"] {
            assert!(
                state
                    .permission_replies
                    .contains(&(id.to_owned(), "reject".to_owned())),
                "{id} was answered"
            );
        }
        assert!(state.admitted_prompts.is_empty());
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_cross_host_child_is_refused_rather_than_opened_on_the_wrong_host() {
    let mut config_a = FakeConfig::long(1);
    config_a.session_jobs.insert(
        "ses_long".to_owned(),
        vec![serde_json::json!({
            "id": "job_cross", "sessionID": "ses_long", "kind": "subagent",
            "status": "running", "title": "child on the other host",
            "childSessionID": "ses_cross"
        })],
    );
    let mut config_b = FakeConfig::long(1);
    config_b.sessions[0]["id"] = serde_json::json!("ses_cross");
    config_b.sessions[0]["title"] = serde_json::json!("Cross-host child");
    let first_fake = FakeServer::start(config_a)
        .await
        .expect("first fake server");
    let second_fake = FakeServer::start(config_b)
        .await
        .expect("second fake server");
    let state = tempfile::tempdir().expect("temporary Margarita state");
    let mut service = ClientService::try_new(
        state.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let first_server = ServerId::new();
    let second_server = ServerId::new();
    for (server, fake) in [(first_server, &first_fake), (second_server, &second_fake)] {
        service
            .register_server(
                server,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("fake endpoint"),
                None,
                None,
                client_core::ServerLocality::Local,
            )
            .expect("register fake server");
        service
            .ready_snapshot(server)
            .await
            .expect("fake server ready");
    }
    let parent = SessionKey::new(
        first_server,
        SessionId::try_new("ses_long").expect("parent session"),
    );
    let cross = SessionKey::new(
        second_server,
        SessionId::try_new("ses_cross").expect("cross-host child"),
    );
    let mut updates = service.subscribe();
    let mut app = App::new(None, None);
    app.open(&mut service, parent.clone())
        .await
        .expect("open the parent");
    app.screen.route = Route::Jobs;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, first_server).await;
            if app.conversation.jobs.selected_job().is_some() {
                break;
            }
            updates.recv().await.expect("job update");
        }
    })
    .await
    .expect("the cross-host job publishes");
    let error = app
        .open_child(&mut service)
        .await
        .expect_err("a child on another host is not silently opened here");
    let message = format!("{error:#}");
    assert!(
        message.contains("not in the server snapshot"),
        "the refusal names the missing local session: {message}"
    );
    assert_eq!(
        app.conversation.session,
        Some(parent),
        "the parent stays visible"
    );
    assert!(
        service.snapshot(second_server).is_some_and(|snapshot| {
            snapshot.sessions.iter().any(|summary| summary.key == cross)
        }),
        "the child really exists on the other host"
    );
    assert!(
        service.snapshot(first_server).is_some_and(|snapshot| {
            !snapshot
                .sessions
                .iter()
                .any(|summary| summary.key.session() == cross.session())
        }),
        "the parent host does not list the child"
    );
    service.shutdown().await.expect("shut down fixture client");
    first_fake.shutdown();
    second_fake.shutdown();
}

/// Amaretto subagents over the fake daemon: they appear in the jobs
/// panel with their lifecycle word, open as their own session, and
/// follow spawn, progress, failure and cancel through the same
/// re-read the OpenCode subagents use.
#[cfg(unix)]
mod amaretto_subagents {
    use std::time::Duration;

    use crate::app::shell::effects::Effects;
    use amaretto_proto::client::CorePresence;
    use amaretto_proto::client::SessionMeta;
    use amaretto_proto::client::SessionState;
    use amaretto_proto::client::TurnState;
    use fake_amaretto::assistant_message_event;
    use fake_amaretto::session_meta;
    use fake_amaretto::turn_ended_event;
    use fake_amaretto::user_message_event;
    use fake_amaretto::FakeDaemon;
    use fake_amaretto::Scenario;
    use fake_amaretto::SessionScenario;
    use identity::{ServerId, SessionId, SessionKey};
    use serde_json::json;

    use super::{App, Route};
    use crate::service::ClientService;

    const PARENT: &str = "ses_amaretto_parent";
    /// Spawned mid-session, after the parent is already open.
    const SPAWNED: &str = "ses_child_spawned";
    const CANCEL: &str = "ses_child_cancel";
    const DONE: &str = "ses_child_done";
    const FAILED: &str = "ses_child_failed";
    const CUT: &str = "ses_child_cut";
    const FINAL_ANSWER: &str = "The log has three errors.";

    /// The parent and five children, one per lifecycle the panel shows:
    /// two still running, one completed with a final answer, one failed,
    /// and one interrupted.
    fn scenario() -> Scenario {
        Scenario::default()
            .with_session(
                SessionScenario::new(session_meta(PARENT))
                    .event(user_message_event(
                        1,
                        "index the docs and summarize the log",
                    ))
                    .event(assistant_message_event(2, "Two agents are working.")),
            )
            .with_session(
                SessionScenario::new(child_meta(CANCEL, "scan the cache"))
                    .state(state(TurnState::Running))
                    .active_turn("t-cancel"),
            )
            .with_session(
                SessionScenario::new(child_meta(DONE, "summarize the log"))
                    .event(user_message_event(1, "summarize the log"))
                    .event(assistant_message_event(2, FINAL_ANSWER))
                    .event(turn_ended_event(3, "t-done", "end_turn")),
            )
            .with_session(
                SessionScenario::new(child_meta(FAILED, "run the migration"))
                    .event(user_message_event(1, "run the migration"))
                    .event(turn_ended_event(2, "t-failed", "error")),
            )
            .with_session(
                SessionScenario::new(child_meta(CUT, "walk the tree"))
                    .event(user_message_event(1, "walk the tree"))
                    .event(turn_ended_event(2, "t-cut", "interrupted")),
            )
    }

    fn child_meta(id: &str, label: &str) -> SessionMeta {
        let mut meta = session_meta(id);
        meta.kind = "subagent".to_owned();
        meta.parent_id = Some(PARENT.to_owned());
        meta.label = Some(label.to_owned());
        meta
    }

    fn state(turn: TurnState) -> SessionState {
        SessionState {
            core: CorePresence::Ready,
            turn,
            compacting: false,
        }
    }

    /// A parent with a registered Amaretto profile, the same way the
    /// service tests register one.
    fn service_for(
        directory: &std::path::Path,
        socket: &std::path::Path,
    ) -> (ClientService, ServerId, SessionKey) {
        let store =
            storage_redb::Store::open(&directory.join("profiles.redb")).expect("profile store");
        let server = profiles::add_amaretto_profile(&store, socket, directory)
            .expect("saved Amaretto profile");
        let connector = profiles::amaretto_connector(&store, server)
            .expect("read the Amaretto connector")
            .expect("the saved profile has a connector");
        let parent = SessionKey::new(
            server,
            SessionId::try_new(PARENT).expect("valid fake Amaretto session id"),
        );
        let mut service = ClientService::try_new(
            directory.join("margarita.redb"),
            storage_redb::StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        service
            .register_connector(
                server,
                connector,
                Some(parent.clone()),
                client_core::ServerLocality::Local,
            )
            .expect("register the Amaretto profile");
        (service, server, parent)
    }

    fn child_key(server: ServerId, child: &str) -> SessionKey {
        SessionKey::new(server, SessionId::try_new(child).expect("child session id"))
    }

    /// Reads the jobs panel until `ready` accepts it, refreshing after
    /// each snapshot. Fails after five seconds with what was listed.
    async fn jobs_until(
        app: &mut App,
        service: &mut ClientService,
        server: ServerId,
        ready: impl Fn(&[runtime::JobInfo]) -> bool,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            app.refresh(service, server).await;
            if ready(app.conversation.jobs.jobs()) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the jobs panel: {:?}",
                app.conversation
                    .jobs
                    .jobs()
                    .iter()
                    .map(|job| (job.id.as_str(), job.status.as_str()))
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Refreshes the app until the server snapshot lists `key`, as the event
    /// loop does on each update. Fails after five seconds.
    async fn wait_for_session(
        app: &mut App,
        service: &mut ClientService,
        server: ServerId,
        key: &SessionKey,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut effects = Effects::new();
        loop {
            app.refresh(service, server).await;
            app.drain_effects(service, &mut effects).await;
            app.refresh(service, server).await;
            let listed = service.snapshot(server).is_some_and(|snapshot| {
                snapshot.sessions.iter().any(|summary| summary.key == *key)
            });
            if listed {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {key} in the server snapshot"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn lists_status(jobs: &[runtime::JobInfo], id: &str, status: &str) -> bool {
        jobs.iter()
            .any(|job| job.id == id && job.kind == "subagent" && job.status == status)
    }

    /// A child the parent starts while it is open: running from its first read.
    fn spawned_child() -> SessionScenario {
        SessionScenario::new(child_meta(SPAWNED, "index the docs"))
            .state(state(TurnState::Running))
            .active_turn("t-spawn")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subagents_list_as_jobs_and_open_their_child() {
        let directory = tempfile::tempdir().expect("temporary Margarita state");
        let daemon = FakeDaemon::start(scenario())
            .await
            .expect("bind fake daemon");
        let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
        service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        let mut app = App::new(None, None);
        app.open(&mut service, parent.clone())
            .await
            .expect("open the parent");
        app.screen.route = Route::Jobs;

        jobs_until(&mut app, &mut service, server, |jobs| {
            lists_status(jobs, CANCEL, "running")
                && lists_status(jobs, DONE, "completed")
                && lists_status(jobs, FAILED, "error")
                && lists_status(jobs, CUT, "cancelled")
        })
        .await;
        let listed = app.conversation.jobs.jobs();
        let done = listed.iter().find(|job| job.id == DONE).expect("done");
        assert_eq!(done.title.as_deref(), Some("summarize the log"));
        assert_eq!(done.child_session_id.as_deref(), Some(DONE));
        assert_eq!(done.shell_id, None);

        // The child reaches the session catalog through the parent watch,
        // which is a separate read from the jobs list.
        wait_for_session(&mut app, &mut service, server, &child_key(server, DONE)).await;

        // Opening the completed child moves into the child's own session,
        // whose transcript holds its final answer.
        app.conversation.jobs.select(DONE);
        app.open_child(&mut service)
            .await
            .expect("open the completed child");
        assert_eq!(app.conversation.session, Some(child_key(server, DONE)));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let answered = service.snapshot(server).is_some_and(|snapshot| {
                snapshot.active.as_ref().is_some_and(|active| {
                    active.key == child_key(server, DONE)
                        && active.items.iter().any(|item| item.body == FINAL_ANSWER)
                })
            });
            if answered {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the opened child never showed its final answer"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subagent_spawn_progress_and_cancel_reach_the_jobs_panel() {
        let directory = tempfile::tempdir().expect("temporary Margarita state");
        let daemon = FakeDaemon::start(scenario())
            .await
            .expect("bind fake daemon");
        let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
        service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        let mut app = App::new(None, None);
        app.open(&mut service, parent.clone())
            .await
            .expect("open the parent");
        app.screen.route = Route::Jobs;
        jobs_until(&mut app, &mut service, server, |jobs| {
            lists_status(jobs, CANCEL, "running")
        })
        .await;

        // Spawn: the parent starts a child mid-session. The child exists
        // only from here on, and the parent's child-start event is what
        // makes the adapter re-read the parent's jobs.
        daemon.add_session(&spawned_child());
        daemon
            .append_event(
                PARENT,
                amaretto_proto::events::RESOURCE_STARTED,
                json!({"kind": "child", "id": SPAWNED, "name": "index the docs"}),
            )
            .expect("child spawn event");
        jobs_until(&mut app, &mut service, server, |jobs| {
            lists_status(jobs, SPAWNED, "running")
        })
        .await;

        // Progress: the spawned child finishes and the panel follows.
        daemon
            .append_event(
                SPAWNED,
                amaretto_proto::events::TURN_ENDED,
                json!({"turn_id": "t-spawn", "reason": "end_turn"}),
            )
            .expect("child turn ends");
        daemon.broadcast_state(SPAWNED, state(TurnState::Idle));
        daemon
            .append_event(
                PARENT,
                amaretto_proto::events::RESOURCE_ENDED,
                json!({"kind": "child", "id": SPAWNED}),
            )
            .expect("child end event");
        jobs_until(&mut app, &mut service, server, |jobs| {
            lists_status(jobs, SPAWNED, "completed")
        })
        .await;

        // Cancel: stopping the selected running child interrupts that
        // child session, and the panel shows it cancelled.
        wait_for_session(&mut app, &mut service, server, &child_key(server, CANCEL)).await;
        app.conversation.jobs.select(CANCEL);
        let mut effects = Effects::new();
        app.stop_selected_child(&service, &mut effects)
            .expect("stop the selected child");
        effects
            .join_next()
            .await
            .expect("the stop was started")
            .expect("the stop task finishes");
        let interrupted = daemon
            .received_of_type(amaretto_proto::client::SESSION_INTERRUPT)
            .iter()
            .any(|frame| frame.sid.as_deref() == Some(CANCEL));
        assert!(interrupted, "the child received an interrupt");
        jobs_until(&mut app, &mut service, server, |jobs| {
            lists_status(jobs, CANCEL, "cancelled")
        })
        .await;
        service.shutdown().await.expect("shut down fixture client");
    }

    /// Opens the running CANCEL child from its parent, with the parent
    /// jobs panel read first, the way the agent list is reached.
    async fn open_running_child(
        app: &mut App,
        service: &mut ClientService,
        server: ServerId,
        parent: &SessionKey,
    ) -> SessionKey {
        let child = child_key(server, CANCEL);
        app.open(service, parent.clone())
            .await
            .expect("open the parent");
        app.screen.route = Route::Jobs;
        jobs_until(app, service, server, |jobs| {
            lists_status(jobs, CANCEL, "running")
        })
        .await;
        wait_for_session(app, service, server, &child).await;
        app.open_child_session(service, &child)
            .await
            .expect("open the running child");
        assert_eq!(app.conversation.session, Some(child.clone()));
        child
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn esc_stops_a_busy_child_without_returning() {
        let directory = tempfile::tempdir().expect("temporary Margarita state");
        let daemon = FakeDaemon::start(scenario())
            .await
            .expect("bind fake daemon");
        let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
        service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        let mut app = App::new(None, None);
        let child = open_running_child(&mut app, &mut service, server, &parent).await;
        // The child must be working, or Esc would take the idle path
        // and return to the parent.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            app.refresh(&mut service, server).await;
            if app
                .session_activity()
                .is_some_and(runtime::SessionActivity::is_working)
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the child to report busy"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let location = identity::LocationKey::try_new("/srv/child-esc").expect("fixture directory");
        let mut effects = Effects::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Esc,
                crossterm::event::KeyModifiers::NONE,
            ),
        )
        .await
        .expect("esc in the busy child");
        assert_eq!(
            app.conversation.session,
            Some(child.clone()),
            "esc in a working child stops it and stays in the child"
        );
        assert!(
            app.conversation.parent.is_some(),
            "the parent is still retained"
        );
        let completion = effects
            .join_next()
            .await
            .expect("the interrupt was started")
            .expect("the interrupt task finishes");
        let super::Completion::Notice { session, text } = completion else {
            panic!("the child's esc completes as the child interrupt notice");
        };
        assert_eq!(session, Some(child.clone()), "the notice names the child");
        assert_eq!(text.text, "Child interrupt requested");
        let interrupted = daemon
            .received_of_type(amaretto_proto::client::SESSION_INTERRUPT)
            .iter()
            .any(|frame| frame.sid.as_deref() == Some(CANCEL));
        assert!(interrupted, "the working child received an interrupt");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn esc_returns_from_an_idle_child_to_its_parent() {
        let directory = tempfile::tempdir().expect("temporary Margarita state");
        let daemon = FakeDaemon::start(scenario())
            .await
            .expect("bind fake daemon");
        let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
        service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        let mut app = App::new(None, None);
        app.open(&mut service, parent.clone())
            .await
            .expect("open the parent");
        app.screen.route = Route::Jobs;
        jobs_until(&mut app, &mut service, server, |jobs| {
            lists_status(jobs, DONE, "completed")
        })
        .await;
        let child = child_key(server, DONE);
        wait_for_session(&mut app, &mut service, server, &child).await;
        app.open_child_session(&mut service, &child)
            .await
            .expect("open the idle child");
        assert_eq!(app.conversation.session, Some(child));
        let location =
            identity::LocationKey::try_new("/srv/child-idle-esc").expect("fixture directory");
        let mut effects = Effects::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Esc,
                crossterm::event::KeyModifiers::NONE,
            ),
        )
        .await
        .expect("esc in the idle child");
        assert_eq!(
            app.conversation.session,
            Some(parent),
            "esc in an idle child returns to the parent"
        );
        assert!(
            app.conversation.parent.is_none(),
            "no longer viewing a child"
        );
        app.drain_effects(&mut service, &mut effects).await;
        assert!(effects.is_empty(), "an idle child dispatches no interrupt");
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn down_in_a_child_shows_the_agent_menu_with_its_main_row() {
        let directory = tempfile::tempdir().expect("temporary Margarita state");
        let daemon = FakeDaemon::start(scenario())
            .await
            .expect("bind fake daemon");
        let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
        service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        let mut app = App::new(None, None);
        let child = open_running_child(&mut app, &mut service, server, &parent).await;
        let location =
            identity::LocationKey::try_new("/srv/child-menu").expect("fixture directory");
        let mut effects = Effects::new();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Down,
                crossterm::event::KeyModifiers::NONE,
            ),
        )
        .await
        .expect("down in the child");
        assert_eq!(
            app.catalog.agent_focus,
            Some(0),
            "down focuses the agent list"
        );
        let rows = crate::app::draw::agent_rows(&app.conversation);
        assert!(
            matches!(rows.first(), Some(crate::app::draw::AgentRowData::Main)),
            "the menu renders with its Main row: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| matches!(
                row,
                crate::app::draw::AgentRowData::Child { child_key, .. } if *child_key == child
            )),
            "the menu still lists the running child: {rows:?}"
        );
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            ),
        )
        .await
        .expect("enter on the Main row");
        assert_eq!(
            app.conversation.session,
            Some(parent),
            "Main returns to the parent"
        );
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn parent_jobs_reconcile_while_a_child_is_displayed() {
        let directory = tempfile::tempdir().expect("temporary Margarita state");
        let daemon = FakeDaemon::start(scenario())
            .await
            .expect("bind fake daemon");
        let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
        service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        let mut app = App::new(None, None);
        let viewed = open_running_child(&mut app, &mut service, server, &parent).await;
        assert!(
            app.conversation.parent.is_some(),
            "the retained parent view must exist while viewing a child"
        );

        // A new sibling starts while the first child is displayed.
        // The retained parent jobs must pick it up instead of
        // staying frozen at the moment the child was opened.
        daemon.add_session(&spawned_child());
        daemon
            .append_event(
                PARENT,
                amaretto_proto::events::RESOURCE_STARTED,
                json!({"kind": "child", "id": SPAWNED, "name": "index the docs"}),
            )
            .expect("child spawn event");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut effects = Effects::new();
        loop {
            app.refresh(&mut service, server).await;
            app.drain_effects(&mut service, &mut effects).await;
            app.refresh(&mut service, server).await;
            let spawned_running = app.conversation.root_jobs().jobs().iter().any(|job| {
                job.child_session_id.as_deref() == Some(SPAWNED) && job.status == "running"
            });
            if spawned_running {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the new sibling never appeared in the retained parent jobs: {:?}",
                app.conversation
                    .root_jobs()
                    .jobs()
                    .iter()
                    .map(|job| (job.id.as_str(), job.status.as_str()))
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            crate::app::draw::agent_rows(&app.conversation)
                .iter()
                .any(|row| matches!(
                    row,
                    crate::app::draw::AgentRowData::Child { child_key, .. }
                        if child_key.session().as_str() == SPAWNED
                )),
            "the agent list shows the new sibling"
        );

        // Both children finish while the first is still displayed:
        // neither may keep showing as running or offer stop.
        for (child, turn) in [(CANCEL, "t-cancel"), (SPAWNED, "t-spawn")] {
            daemon
                .append_event(
                    child,
                    amaretto_proto::events::TURN_ENDED,
                    json!({"turn_id": turn, "reason": "end_turn"}),
                )
                .expect("child turn ends");
            daemon.broadcast_state(child, state(TurnState::Idle));
            daemon
                .append_event(
                    PARENT,
                    amaretto_proto::events::RESOURCE_ENDED,
                    json!({"kind": "child", "id": child}),
                )
                .expect("child end event");
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            app.refresh(&mut service, server).await;
            let still_running = app
                .conversation
                .root_jobs()
                .jobs()
                .iter()
                .filter(|job| {
                    matches!(
                        job.child_session_id.as_deref(),
                        Some(CANCEL) | Some(SPAWNED)
                    )
                })
                .any(|job| job.status == "running");
            if !still_running {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "finished children still show running in the retained parent jobs: {:?}",
                app.conversation
                    .root_jobs()
                    .jobs()
                    .iter()
                    .map(|job| (job.id.as_str(), job.status.as_str()))
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !crate::app::draw::agent_rows(&app.conversation)
                .iter()
                .any(|row| matches!(
                    row,
                    crate::app::draw::AgentRowData::Child { child_key, .. }
                        if child_key.session().as_str() == CANCEL
                            || child_key.session().as_str() == SPAWNED
                )),
            "finished children leave the agent list: {:?}",
            crate::app::draw::agent_rows(&app.conversation)
        );
        // And the finished child's row no longer offers stop.
        app.conversation.root_jobs_mut().select(CANCEL);
        let mut effects = Effects::new();
        app.stop_selected_child(&service, &mut effects)
            .expect("stop on a finished child is a no-op");
        assert!(
            effects.is_empty(),
            "a finished child spawns no stop dispatch"
        );
        assert_eq!(app.conversation.session, Some(viewed));
        service.shutdown().await.expect("shut down fixture client");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn switching_away_expires_a_pending_interrupt() {
        let directory = tempfile::tempdir().expect("temporary Margarita state");
        let daemon = FakeDaemon::start(scenario())
            .await
            .expect("bind fake daemon");
        let (mut service, server, parent) = service_for(directory.path(), daemon.socket_path());
        service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        let mut app = App::new(None, None);
        app.open(&mut service, parent.clone())
            .await
            .expect("open the parent");
        app.screen.route = Route::Jobs;
        jobs_until(&mut app, &mut service, server, |jobs| {
            lists_status(jobs, DONE, "completed") && lists_status(jobs, CANCEL, "running")
        })
        .await;
        wait_for_session(&mut app, &mut service, server, &child_key(server, DONE)).await;

        // An interrupt press on the parent is in flight when the
        // user switches away to a child and back. The press must
        // expire at the switch, not announce the parent's next
        // turn whenever it happens to end.
        app.track_pending_interrupt(parent.clone());
        app.conversation.jobs.select(DONE);
        app.open_child(&mut service)
            .await
            .expect("open the completed child");
        assert_eq!(app.conversation.session, Some(child_key(server, DONE)));
        assert!(
            app.permissions.pending_interrupts.is_empty(),
            "switching away expires the parent press"
        );
        app.return_to_parent(&mut service)
            .await
            .expect("return to the parent");
        assert_eq!(app.conversation.session, Some(parent));
        app.notice.clear();
        app.refresh(&mut service, server).await;
        assert!(
            app.permissions.pending_interrupts.is_empty(),
            "switching back does not resurrect the press"
        );
        assert_ne!(
            app.notice.text, "Interrupted",
            "an expired press announces nothing on return"
        );
        service.shutdown().await.expect("shut down fixture client");
    }
}

#[tokio::test]
async fn usage_popup_reads_the_subscribed_detail_over_the_conversation() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.usage_now().is_some() {
                break;
            }
            updates.recv().await.expect("detail snapshot");
        }
    })
    .await
    .expect("usage detail publishes");
    let mut effects = Effects::new();
    app.open_usage(&service, &mut effects)
        .expect("open usage popup");
    while let Some(completion) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("usage limits settle")
    {
        app.complete(&mut service, completion.expect("usage limit task"))
            .await;
    }
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).expect("test backend");
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw usage");
    let buffer = terminal.backend().buffer();
    let painted: String = (0..24)
        .map(|row| row_text(buffer, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(painted.contains("Context"), "usage context: {painted}");
    assert!(
        painted.contains("Input") && painted.contains("Cost"),
        "usage totals: {painted}"
    );
    assert!(
        painted.contains("Limits"),
        "usage windows are read and named: {painted}"
    );
    assert!(
        painted.contains("esc to close"),
        "hints byline visible: {painted}"
    );
    let mut tiny = ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8))
        .expect("tiny usage backend");
    tiny.draw(|frame| app.render(frame)).expect("tiny usage");
    let tiny_text: String = (0..8)
        .map(|row| row_text(tiny.backend().buffer(), row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        tiny_text.contains("Usage"),
        "tiny usage keeps a title: {tiny_text}"
    );
    assert!(
        tiny_text.contains("esc to close"),
        "tiny usage keeps an escape hint: {tiny_text}"
    );
    assert_eq!(
        row_text(tiny.backend().buffer(), 7).trim_end(),
        "  esc to close"
    );
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let mut effects = Effects::new();
    app.key(&mut service, &mut effects, server, &location, escape)
        .await
        .expect("dismiss usage");
    assert!(matches!(app.screen.route, Route::Conversation));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
#[ignore = "manual performance measurement on this machine"]
async fn measure_long_session_draw_latency() {
    let fake = FakeServer::start(FakeConfig::long(300))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open long conversation");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .is_some_and(|active| active.items.len() > 100)
            {
                break;
            }
            updates.recv().await.expect("long history update");
        }
    })
    .await
    .expect("long history loads");
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36))
        .expect("benchmark backend");
    for _ in 0..5 {
        terminal.draw(|frame| app.render(frame)).expect("warmup");
    }
    // Streaming samples: mutate the scroll position between draws so
    // every sample paints changed rows instead of re-presenting the
    // identical frame through warm caches.
    let mut samples = Vec::with_capacity(100);
    for index in 0..100 {
        let shift = if index % 2 == 0 { 3 } else { -3 };
        app.conversation.transcript.scroll(
            shift,
            app.conversation.transcript_area.width,
            app.conversation.transcript_area.height,
        );
        let started = std::time::Instant::now();
        terminal
            .draw(|frame| app.render(frame))
            .expect("benchmark draw");
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    let at = |percent: usize| samples[samples.len() * percent / 100];
    // Cold samples: a fresh backend per draw, first paint included.
    let mut cold_samples = Vec::with_capacity(20);
    for index in 0..20 {
        let shift = if index % 2 == 0 { -3 } else { 3 };
        app.conversation.transcript.scroll(
            shift,
            app.conversation.transcript_area.width,
            app.conversation.transcript_area.height,
        );
        let mut fresh = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36))
            .expect("cold benchmark backend");
        let started = std::time::Instant::now();
        fresh.draw(|frame| app.render(frame)).expect("cold draw");
        cold_samples.push(started.elapsed());
    }
    cold_samples.sort_unstable();
    let cold_at = |percent: usize| cold_samples[cold_samples.len() * percent / 100];
    let row_count = app
        .conversation
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.active.as_ref())
        .map_or(0, |active| active.items.len());
    // Key+draw together: the latency a keystroke actually costs,
    // repaint included.
    let mut input_samples = Vec::with_capacity(80);
    let mut effects = Effects::new();
    let location = LocationKey::try_new("/srv/long").expect("location");
    for _ in 0..80 {
        let started = std::time::Instant::now();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        )
        .await
        .expect("benchmark key");
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        )
        .await
        .expect("benchmark backspace");
        terminal
            .draw(|frame| app.render(frame))
            .expect("benchmark key draw");
        input_samples.push(started.elapsed());
    }
    input_samples.sort_unstable();
    let input_at = |percent: usize| input_samples[input_samples.len() * percent / 100];
    println!(
        "margarita long-session streaming draw ({row_count} rows, 120x36): p50={:?} p95={:?}",
        at(50),
        at(95)
    );
    println!(
        "margarita long-session cold draw ({row_count} rows, 120x36): p50={:?} p95={:?}",
        cold_at(50),
        cold_at(95)
    );
    println!(
        "margarita long-session key+draw latency: p50={:?} p95={:?}",
        input_at(50),
        input_at(95)
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn expand_pastes_keeps_unknown_placeholders_literal() {
    let mut pastes = std::collections::BTreeMap::new();
    pastes.insert(1, "stored text".to_owned());
    assert_eq!(
        super::expand_pastes("[Pasted text #1 · 11 chars] rest", &pastes),
        "stored text rest"
    );
    assert_eq!(
        super::expand_pastes("[Pasted text #99 · 11 chars]", &pastes),
        "[Pasted text #99 · 11 chars]",
        "a hand-typed placeholder with an unknown number is sent literally"
    );
    assert_eq!(
        super::expand_pastes(
            "[Pasted text #x later [Pasted text #1 · 11 chars] end",
            &pastes
        ),
        "[Pasted text #x later stored text end",
        "a malformed fragment is literal and scanning continues to a real paste"
    );
    assert_eq!(
        super::expand_pastes(
            "[Pasted text #7 unfinished [Pasted text #1 · 11 chars]",
            &pastes
        ),
        "[Pasted text #7 unfinished stored text",
        "digits with no closing bracket of their own do not swallow a later paste"
    );
}

#[tokio::test]
async fn a_service_stop_exit_flushes_the_outstanding_draft() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.paste(&mut service, "draft kept by the exit flush")
        .await;
    assert!(
        !app.persistence.draft_saves.is_empty(),
        "the paste schedules a draft save that is not yet due"
    );
    // Drive the real event loop with a never-yielding input stream
    // and an update channel whose sender is already dropped: the
    // closed channel is the service-stop error exit, taken while
    // the draft save is still outstanding. A fixed-size viewport
    // keeps the terminal off the real stdout and its size query.
    let mut terminal = ratatui::Terminal::with_options(
        ratatui::backend::CrosstermBackend::new(std::io::sink()),
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 100, 24)),
        },
    )
    .expect("test terminal");
    let (sender, mut updates) = tokio::sync::broadcast::channel::<Arc<runtime::ServerSnapshot>>(1);
    drop(sender);
    let mut events = futures_util::stream::pending::<std::io::Result<crossterm::event::Event>>();
    let mut effects = Effects::new();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        super::run_loop(
            &mut app,
            &mut terminal,
            &mut service,
            session.server(),
            location,
            None,
            &mut events,
            &mut updates,
            &mut effects,
            None,
        ),
    )
    .await
    .expect("the loop exits when the update channel closes");
    let error = result.expect_err("a closed update channel is an error exit");
    assert!(
        error.to_string().contains("client service stopped"),
        "the exit is the service-stop error, not a clean quit: {error}"
    );
    let scope = draft_store::scope(&session);
    let stored = service
        .storage()
        .read_draft(session.server(), scope.key())
        .await
        .expect("read stored draft")
        .expect("the error exit from the loop stores the outstanding draft");
    assert_eq!(stored.text, "draft kept by the exit flush");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_large_paste_shows_a_placeholder_and_submits_the_full_text() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let big = "x".repeat(50_000);
    app.paste(&mut service, &big).await;
    let shown = app
        .composer
        .drafts
        .get(&session)
        .expect("session draft")
        .editor
        .text()
        .to_owned();
    assert_eq!(shown, "[Pasted text #1 · 50,000 chars]");
    // The stored draft holds the full text, not the placeholder.
    let mut effects = Effects::new();
    super::persist::flush_due(
        &mut app.persistence,
        &mut app.composer,
        &mut effects,
        Flush::All,
    );
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("draft save settles")
    {
        app.complete(&mut service, done.expect("draft save effect"))
            .await;
    }
    let scope = draft_store::scope(&session);
    let stored = service
        .storage()
        .read_draft(session.server(), scope.key())
        .await
        .expect("read stored draft")
        .expect("stored draft");
    assert_eq!(stored.text, big, "the stored draft holds the full text");
    // Submitting sends the full text whole.
    let mut effects = Effects::new();
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("submit the collapsed paste");
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("prompt settles")
    {
        app.complete(&mut service, done.expect("prompt effect"))
            .await;
    }
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.admitted_prompts.len(), 1);
        assert_eq!(state.admitted_prompts[0]["payload"]["text"], big);
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn the_overview_scrolls_with_the_wheel_and_opens_what_is_clicked() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.screen.route = Route::Overview;
    app.screen.fresh = false;
    app.overview.focused = true;
    app.refresh(&mut service, server).await;
    let mut effects = Effects::new();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).expect("test backend");
    terminal.draw(|frame| app.render(frame)).expect("overview");
    let row = (0..24)
        .find(|row| row_text(terminal.backend().buffer(), *row).contains("●"))
        .expect("a session row");
    let mouse = |kind, row| crossterm::event::MouseEvent {
        kind,
        column: 12,
        row,
        modifiers: KeyModifiers::NONE,
    };
    for kind in [MouseEventKind::ScrollDown, MouseEventKind::ScrollUp] {
        app.mouse(&mut service, &mut effects, mouse(kind, row))
            .await;
        terminal.draw(|frame| app.render(frame)).expect("scrolled");
    }
    assert!(matches!(app.screen.route, Route::Overview));
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.mouse(&mut service, &mut effects, mouse(kind, row))
            .await;
    }
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "the click opens the session"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn mouse_motion_does_not_need_a_redraw() {
    use crossterm::event::Event;
    use crossterm::event::MouseEvent;
    let moved = MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: 3,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!event_needs_draw(&Event::Mouse(moved)));
    let down = MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert!(event_needs_draw(&Event::Mouse(down)));
    let drag = MouseEvent {
        kind: crossterm::event::MouseEventKind::Drag(MouseButton::Left),
        column: 5,
        row: 6,
        modifiers: KeyModifiers::NONE,
    };
    assert!(event_needs_draw(&Event::Mouse(drag)));
    let wheel = MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    };
    assert!(event_needs_draw(&Event::Mouse(wheel)));
    assert!(event_needs_draw(&Event::Resize(80, 24)));
    let mut release = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    release.kind = crossterm::event::KeyEventKind::Release;
    assert!(!event_needs_draw(&Event::Key(release)));
}

#[tokio::test]
async fn a_panicking_task_sets_a_notice_instead_of_exiting() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    let mut effects = Effects::new();
    effects.spawn(async {
        panic!("intentional task panic for the failure-handling test");
        #[expect(unreachable_code, reason = "panic! diverges, so the value after it is unreachable; it keeps the async block typed as a Completion for spawn")]
        Completion::DraftSaved {
            session: SessionKey::new(ServerId::new(), SessionId::try_new("ses_x").expect("id")),
            result: Ok(()),
        }
    });
    let failed = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("task settles")
        .expect("task result");
    let Err(error) = failed else {
        panic!("the task panicked")
    };
    app.task_failed(&error);
    assert!(
        app.notice.text.contains("details in margarita.log"),
        "notice: {:?}",
        app.notice
    );
    // A cancelled task is expected and stays silent.
    let mut effects = Effects::new();
    // The effects set owns the task; its AbortHandle is discarded on
    // purpose because dropping a handle does not abort the task.
    // `abort_all` below is what cancels it.
    effects.spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Completion::DraftSaved {
            session: session.clone(),
            result: Ok(()),
        }
    });
    effects.abort_all();
    let cancelled = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("cancel settles")
        .expect("cancel result");
    let before = app.notice.clone();
    app.task_failed(&match cancelled {
        Ok(_) => panic!("the task was aborted"),
        Err(e) => e,
    });
    assert_eq!(app.notice, before, "cancellation sets no notice");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_draft_save_error_for_another_session_keeps_the_visible_notice() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.conversation.session = Some(session.clone());
    app.notice_error("visible notice".to_owned());
    let other = SessionKey::new(
        session.server(),
        SessionId::try_new("ses_other").expect("session id"),
    );
    app.complete(
        &mut service,
        Completion::DraftSaved {
            session: other,
            result: Err("disk full".to_owned()),
        },
    )
    .await;
    assert_eq!(app.notice.text, "visible notice");
    app.complete(
        &mut service,
        Completion::DraftSaved {
            session: session.clone(),
            result: Err("disk full".to_owned()),
        },
    )
    .await;
    assert!(
        app.notice.text.contains("Draft could not be saved"),
        "{}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_failed_agent_switch_keeps_the_typed_command() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.conversation.session = Some(session.clone());
    let mut draft = Draft::default();
    draft.editor.set_text("/agent plan".to_owned());
    draft.revision = 7;
    draft.pending = true;
    app.composer.drafts.insert(session.clone(), draft);
    app.complete(
        &mut service,
        Completion::AgentSwitch {
            session: session.clone(),
            revision: 7,
            text: super::Notice::error("no such agent".to_owned()),
            succeeded: false,
        },
    )
    .await;
    let kept = app.composer.drafts.get(&session).expect("draft");
    assert_eq!(kept.editor.text(), "/agent plan");
    assert!(!kept.pending);
    app.complete(
        &mut service,
        Completion::AgentSwitch {
            session: session.clone(),
            revision: 7,
            text: super::Notice::info("Selection applied".to_owned()),
            succeeded: true,
        },
    )
    .await;
    let kept = app.composer.drafts.get(&session).expect("draft");
    assert_eq!(
        kept.editor.text(),
        "",
        "a successful switch clears the command"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_revert_completion_for_another_session_leaves_the_open_picker_alone() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the source");
    let boundary = identity::MessageId::try_new("msg_boundary").expect("boundary");
    let review = client_core::RewindReview::new(
        session.clone(),
        vec![client_core::Boundary {
            session: session.clone(),
            message: boundary.clone(),
            text: "turn".to_owned(),
            created_ms: 1,
        }],
    )
    .expect("review");
    let mut view = crate::rewind::RewindView::new(review, crate::rewind::RewindMode::Staged);
    view.confirm_staged(boundary.clone());
    view.begin_commit();
    app.screen.overlay_base = Some(super::OverlayBase::Conversation);
    app.screen.route = Route::Rewind(Box::new(view));
    let other = SessionKey::new(server, SessionId::try_new("ses_other").expect("session id"));
    app.complete(
        &mut service,
        Completion::Revert {
            session: other.clone(),
            step: super::RevertStep::Commit(boundary.clone()),
            result: client_core::OperationOutcome::new(
                client_core::OperationId::new(3),
                client_core::OperationKind::Revert,
                Some(other),
                Ok(runtime::RevertOutcome::new(
                    runtime::CommandOutcome::Rejected {
                        reason: "foreign refund".to_owned(),
                    },
                )),
            ),
        },
    )
    .await;
    let Route::Rewind(view) = &app.screen.route else {
        panic!("the picker stays open");
    };
    assert!(
        view.committing(),
        "a foreign commit must not re-arm the keys"
    );
    assert_eq!(view.staged(), Some(&boundary));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_settled_question_clears_the_overlay_base() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child.clone())
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Question(_)) {
                break;
            }
            updates.recv().await.expect("form update");
        }
    })
    .await
    .expect("the form presents");
    app.screen.overlay_base = Some(super::OverlayBase::Conversation);
    app.complete(
        &mut service,
        Completion::Interaction {
            session: child.clone(),
            form: Some(interactions::FormKey::new(
                child.clone(),
                identity::FormId::try_new("form_1").expect("form id"),
            )),
            result: client_core::OperationOutcome::new(
                client_core::OperationId::new(4),
                client_core::OperationKind::FormReply,
                Some(child.clone()),
                Ok(runtime::InteractionReplyOutcome::Settled),
            ),
        },
    )
    .await;
    assert!(
        app.screen.overlay_base.is_none(),
        "settling must leave no overlay base"
    );
    assert!(matches!(app.screen.route, Route::Conversation));
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn exit_flush_grace_scales_with_flushed_writes() {
    assert_eq!(super::exit_flush_grace(0), Duration::from_secs(2));
    assert_eq!(super::exit_flush_grace(20), Duration::from_secs(3));
    assert_eq!(
        super::exit_flush_grace(usize::MAX),
        Duration::from_secs(10),
        "the grace is capped so a quick exit still cannot hang"
    );
}

#[test]
fn child_listing_failures_are_counted_and_reset() {
    let session = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_listing").expect("fixture id"),
    );
    let mut app = App::new(None, None);
    app.record_child_listing(&session, Err("boom".to_owned()));
    app.record_child_listing(&session, Err("boom".to_owned()));
    assert_eq!(app.connection.child_listing_failures, 2);
    app.record_child_listing(&session, Ok(()));
    assert_eq!(
        app.connection.child_listing_failures, 0,
        "success resets the count"
    );
}

#[tokio::test]
async fn a_closed_update_channel_is_reported_not_silent() {
    // Drive the real update channel closed: subscribe on the
    // fixture service, then shut it down. Dropping the registry
    // drops its broadcast sender, so `recv` must eventually yield
    // `Closed` (after any buffered snapshots) rather than hanging
    // or staying silently open. The event loop maps exactly that
    // `Closed` outcome to `service_stopped_error`.
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    let mut updates = service.subscribe();
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    service.shutdown().await.expect("shut down fixture client");
    let drained = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match updates.recv().await {
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            }
        }
    })
    .await;
    assert!(
        drained.is_ok(),
        "the service update channel closes after shutdown instead of hanging"
    );
    let error = super::service_stopped_error();
    assert_eq!(error.to_string(), "the client service stopped unexpectedly");
}

#[tokio::test]
async fn opening_a_then_b_quickly_ignores_the_late_completion() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let other = SessionKey::new(server, SessionId::try_new("ses_second").expect("id"));
    let mut app = App::new(None, Some(service.storage()));
    let mut effects = Effects::new();
    // Open A, then B before A's background work finishes.
    app.begin_open(&mut service, &mut effects, session.clone())
        .expect("begin open A");
    assert_eq!(
        app.persistence.opening,
        Some(session.clone()),
        "opening A is in flight"
    );
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("A draft")
            .editor
            .text(),
        ""
    );
    // Typing is not blocked while opening.
    app.edit(&mut service, |editor| {
        editor.insert("typed during open");
        true
    });
    app.begin_open(&mut service, &mut effects, other.clone())
        .expect("begin open B");
    while !effects.is_empty() {
        match tokio::time::timeout(Duration::from_secs(5), effects.join_next()).await {
            Ok(Some(Ok(completion))) => app.complete(&mut service, completion).await,
            Ok(Some(Err(error))) => app.task_failed(&error),
            Ok(None) => break,
            Err(_) => panic!("open effects settle"),
        }
    }
    assert_eq!(app.conversation.session.as_ref(), Some(&other));
    assert_eq!(
        app.persistence.opening, None,
        "no open remains in flight after completions"
    );
    service.shutdown().await.expect("shut down fixture client");
}

/// The idle transition the fixture's summary names, once it is ready.
fn idle_of(service: &ClientService, session: &SessionKey) -> Option<f64> {
    service.snapshot(session.server()).and_then(|snapshot| {
        snapshot
            .sessions
            .iter()
            .find(|summary| &summary.key == session)
            .and_then(|summary| summary.idle_ms)
    })
}

#[tokio::test]
async fn opening_an_idle_session_sends_one_read_receipt() {
    let mut config = FakeConfig::long(1);
    config.sessions[0]["time"]["idle"] = serde_json::json!(60.0);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    let idle = idle_of(&service, &session).expect("the fixture reports an idle transition");
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    assert_eq!(
        fake.state().lock().await.last_view_idle,
        Some(idle),
        "the open presents exactly the idle transition the summary named"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn the_same_idle_transition_is_never_marked_twice() {
    let mut config = FakeConfig::long(1);
    config.sessions[0]["time"]["idle"] = serde_json::json!(60.0);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    // Clear the observed receipt so a second dispatch would show again.
    fake.state().lock().await.last_view_idle = None;
    // Repainting reads the snapshot again; it must not send anything.
    app.refresh(&mut service, server).await;
    app.refresh(&mut service, server).await;
    assert_eq!(
        fake.state().lock().await.last_view_idle,
        None,
        "re-renders send no receipt"
    );
    // Reopening the same idle transition is another view of the same
    // transition, not a new one.
    app.open(&mut service, session.clone())
        .await
        .expect("reopen fixture conversation");
    assert_eq!(
        fake.state().lock().await.last_view_idle,
        None,
        "one receipt per idle transition"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn opening_a_session_without_an_idle_transition_sends_no_receipt() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    assert_eq!(
        fake.state().lock().await.last_view_idle,
        None,
        "a session with no idle transition cannot produce a receipt"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn an_already_viewed_session_sends_no_receipt() {
    let mut config = FakeConfig::long(1);
    config.sessions[0]["time"]["idle"] = serde_json::json!(60.0);
    config.sessions[0]["time"]["viewed"] = serde_json::json!(3.0);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    assert_eq!(
        fake.state().lock().await.last_view_idle,
        None,
        "an already viewed session is refused locally"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn up_moves_within_the_draft_before_recalling_history() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.composer.composer_width = 80;
    app.edit(&mut service, |editor| {
        editor.set_text("first\nsecond\nthird".to_owned());
        true
    });
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    let draft = |app: &App| {
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .clone()
    };
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    app.key(&mut service, &mut effects, server, &location, up)
        .await
        .expect("up once");
    assert_eq!(draft(&app).text(), "first\nsecond\nthird");
    assert_eq!(draft(&app).cursor(), 11, "column 5 kept on the second line");
    app.key(&mut service, &mut effects, server, &location, up)
        .await
        .expect("up twice");
    assert_eq!(draft(&app).cursor(), "first".len());
    // Third Up is at the first row: falls through to history (the
    // fixture has no user prompts loaded, so the text stays).
    app.key(&mut service, &mut effects, server, &location, up)
        .await
        .expect("up at first row");
    assert_eq!(draft(&app).text(), "first\nsecond\nthird");
    // Up on an empty composer still recalls (no crash, text stays empty
    // when nothing is queued or in history).
    app.edit(&mut service, |editor| {
        editor.set_text(String::new());
        true
    });
    app.key(&mut service, &mut effects, server, &location, up)
        .await
        .expect("up on empty");
    assert_eq!(draft(&app).text(), "");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn readline_keys_edit_and_move_by_word() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    let press = |code: KeyCode, modifiers: KeyModifiers| KeyEvent::new(code, modifiers);
    let text = |app: &App| {
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text()
            .to_owned()
    };
    app.edit(&mut service, |editor| {
        editor.set_text("hello brave world".to_owned());
        true
    });
    // Ctrl+A / Ctrl+E move within the line.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('a'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+a");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .cursor(),
        0
    );
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('e'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+e");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .cursor(),
        17
    );
    // Ctrl+W deletes the last word.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('w'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+w");
    assert_eq!(text(&app), "hello brave ");
    // Alt+B moves by word; Alt+D deletes forward.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('b'), KeyModifiers::ALT),
    )
    .await
    .expect("alt+b");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('d'), KeyModifiers::ALT),
    )
    .await
    .expect("alt+d");
    assert_eq!(text(&app), "hello  ", "Alt+D deletes the word at the caret");
    // Ctrl+K kills to line end, Ctrl+U kills to line start.
    app.edit(&mut service, |editor| {
        editor.set_text("abc def".to_owned());
        true
    });
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('k'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+k");
    assert_eq!(text(&app), "abc def", "caret at end: nothing to kill");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('a'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+a again");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('u'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+u");
    assert_eq!(text(&app), "abc def", "caret at start: nothing to kill");
    // Ctrl+Left must not fall through to the overview on an empty draft.
    app.edit(&mut service, |editor| {
        editor.set_text(String::new());
        true
    });
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Left, KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+left");
    assert!(matches!(app.screen.route, Route::Conversation));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn shift_letter_types_uppercase_without_disturbing_other_shift_keys() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    let press = |code: KeyCode, modifiers: KeyModifiers| KeyEvent::new(code, modifiers);
    let text = |app: &App| {
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text()
            .to_owned()
    };
    // An enhanced terminal reports Shift+a as lowercase 'a' plus SHIFT.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('a'), KeyModifiers::SHIFT),
    )
    .await
    .expect("shift+a");
    assert_eq!(
        text(&app),
        "A",
        "Shift+letter inserts the uppercase character"
    );
    // Caps Lock already delivers the uppercase character.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('B'), KeyModifiers::NONE),
    )
    .await
    .expect("caps lock b");
    assert_eq!(text(&app), "AB", "Caps Lock is unchanged");
    // Shift+punctuation is already the shifted character.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('!'), KeyModifiers::SHIFT),
    )
    .await
    .expect("shift+1");
    assert_eq!(text(&app), "AB!", "Shift+punctuation is unchanged");
    // Ctrl+A still moves the caret home instead of typing.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('a'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+a");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Char('z'), KeyModifiers::SHIFT),
    )
    .await
    .expect("shift+z");
    assert_eq!(
        text(&app),
        "ZAB!",
        "Ctrl+A moved the caret, then Shift+Z typed"
    );
    // Shift+Enter still inserts a newline instead of a capital 'N'.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        press(KeyCode::Enter, KeyModifiers::SHIFT),
    )
    .await
    .expect("shift+enter");
    assert_eq!(
        text(&app),
        "Z\nAB!",
        "Shift+Enter still inserts a newline at the caret"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn space_is_never_swallowed_by_a_focused_group() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.conversation
        .transcript
        .move_focus(margarita_transcript::FocusStep::Previous, 80, 24);
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
    )
    .await
    .expect("type space");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text(),
        " ",
        "the space lands in the draft instead of toggling the group"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn double_esc_clears_the_draft_within_the_window() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let text = |app: &App| {
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text()
            .to_owned()
    };
    // One Esc arms only.
    app.edit(&mut service, |editor| {
        editor.set_text("long draft".to_owned());
        true
    });
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("first esc");
    assert_eq!(text(&app), "long draft");
    assert_eq!(app.notice.text, "Esc again to clear the draft");
    // A second Esc within 800 ms clears.
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("second esc");
    assert_eq!(text(&app), "");
    // Two Esc presses 1 s apart do not clear.
    app.edit(&mut service, |editor| {
        editor.set_text("keep me".to_owned());
        true
    });
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("arm again");
    app.composer.esc_armed = Some(Instant::now() - Duration::from_secs(1));
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("stale second esc");
    assert_eq!(text(&app), "keep me");
    // Any other key disarms.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
    )
    .await
    .expect("type x");
    assert!(app.composer.esc_armed.is_none(), "typing disarms the esc");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn question_help_requests_alias_and_ctrl_b_bindings() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    // `?` on an empty draft opens help.
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
    )
    .await
    .expect("question mark help");
    assert!(matches!(app.screen.route, Route::Help));
    app.screen.route = Route::Conversation;
    // `?` on a non-empty draft types a question mark.
    app.edit(&mut service, |editor| {
        editor.set_text("draft".to_owned());
        true
    });
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
    )
    .await
    .expect("question mark typed");
    assert!(matches!(app.screen.route, Route::Conversation));
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text(),
        "draft?"
    );
    // `/requests` with nothing pending explains instead of opening.
    app.edit(&mut service, |editor| {
        editor.set_text("/requests".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("requests alias");
    assert!(matches!(app.screen.route, Route::Conversation));
    assert!(
        app.notice.text.contains("No request is waiting"),
        "{}",
        app.notice.text
    );
    assert!(effects.is_empty(), "nothing dispatched");
    assert!(fake.state().lock().await.admitted_prompts.is_empty());

    // Ctrl+B backgrounds tools like Shift+F12 (spawns one effect).
    app.edit(&mut service, |editor| {
        editor.set_text(String::new());
        true
    });
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+b");
    assert_eq!(effects.len(), 1, "Ctrl+B spawns the background effect");
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("background settles")
    {
        app.complete(&mut service, done.expect("background effect"))
            .await;
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn permission_choices_follow_the_requests_decisions() {
    let mut request = harness_api::PermissionRequest {
        id: identity::PermissionId::try_new("perm_x").expect("permission id"),
        session_id: SessionId::try_new("ses_a").expect("session id"),
        action: "Run".to_owned(),
        resources: Vec::new(),
        save: vec!["cargo test".to_owned()],
        message: None,
        decisions: vec![
            PermissionReply::Once,
            PermissionReply::Always,
            PermissionReply::Reject,
        ],
        remember_scope: None,
    };
    let choices = super::permission_choices(&request);
    assert_eq!(choices.len(), 3);
    assert_eq!(choices[0].label, "Yes");
    assert_eq!(choices[1].key, 'a');
    assert!(
        choices[1]
            .label
            .contains("Yes, and don't ask again for: cargo test"),
        "{}",
        choices[1].label
    );
    assert_eq!(choices[2].label, "No");

    request.decisions = vec![PermissionReply::Once, PermissionReply::Reject];
    request.save = Vec::new();
    let choices = super::permission_choices(&request);
    assert_eq!(choices.len(), 2, "the shape in requests.rs tests");
    assert!(choices.iter().all(|choice| choice.key != 'a'));
}

#[tokio::test]
async fn a_long_permission_can_be_answered_at_tiny_sizes() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location =
        LocationKey::try_new("/home/terezi/workdir/acceptance").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child session"),
    );
    let mut app = App::new(None, None);
    app.open(&mut service, child)
        .await
        .expect("open the child conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.permission().is_some() {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the child permission publishes");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    )
    .await
    .expect("focus the permission");
    // Force the screen's request body long, then answer at 40x12: the
    // old fits-gate refused every key; choices stay answerable.
    // The screen is keyed to the snapshot request; keep the screen's
    // view in sync with the (long) snapshot request it mirrors.
    let long_action: String = (0..200)
        .map(|index| format!("line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let snapshot = app
        .conversation
        .snapshot
        .as_mut()
        .expect("a permission snapshot exists to mutate");
    let snapshot = std::sync::Arc::make_mut(snapshot);
    let mut mutated = 0usize;
    for permission in Arc::make_mut(&mut snapshot.permissions).iter_mut() {
        permission.request.action = long_action.clone();
        mutated += 1;
    }
    assert!(mutated > 0, "at least one permission request was mutated");
    let Route::Permission(screen) = &mut app.screen.route else {
        panic!("the permission screen is open");
    };
    screen.view.request.action = long_action;
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
    )
    .await
    .expect("scroll the body");
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12)).expect("tiny backend");
    terminal.draw(|frame| app.render(frame)).expect("draw tiny");
    let painted: String = (0..12)
        .map(|row| row_text(terminal.backend().buffer(), row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(painted.contains("1. Yes"), "choices visible: {painted}");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    )
    .await
    .expect("refuse at tiny size");
    assert!(matches!(app.screen.route, Route::Conversation));
    let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("reply settles")
        .expect("reply effect");
    app.complete(&mut service, done.expect("reply task")).await;
    assert_eq!(
        fake.state().lock().await.permission_replies,
        vec![("perm_1".to_owned(), "reject".to_owned())]
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn accepting_a_mention_mid_draft_keeps_the_caret_after_the_token() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    // Seed mention files for query "sr" as the server would return.
    app.composer.mention_files = (
        "sr".to_owned(),
        "sr".to_owned(),
        vec![harness_api::FsEntry {
            path: "src/".to_owned(),
            kind: "directory".to_owned(),
        }],
    );
    app.edit(&mut service, |editor| {
        editor.set_text("fix @sr now".to_owned());
        editor.set_cursor("fix @sr".len());
        true
    });
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
    )
    .await
    .expect("accept mention");
    let draft = app.composer.drafts.get(&session).expect("draft");
    assert_eq!(
        draft.editor.text(),
        "fix @src/ now",
        "the token replaces the typed prefix in place"
    );
    assert_eq!(
        draft.editor.cursor(),
        "fix @src/".len(),
        "caret sits right after the inserted token"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_failed_mention_lookup_shows_a_failure_row() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.composer.mention_files.1 = "zz".to_owned();
    app.complete(
        &mut service,
        Completion::MentionFiles {
            session: session.clone(),
            query: "zz".to_owned(),
            result: Err("boom".to_owned()),
        },
    )
    .await;
    app.edit(&mut service, |editor| {
        editor.set_text("see @zz".to_owned());
        true
    });
    let items = app.composer.completion_items(&app.conversation);
    assert!(
        items
            .iter()
            .any(|item| item.label.contains("File search failed: boom")),
        "failure row: {items:?}"
    );
    // Selectable rows are mention tokens or the breadcrumb that goes up.
    assert!(items.iter().all(|item| !item.selectable
        || item.label.starts_with('@')
        || item.label.starts_with('↑')));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_mention_completion_from_another_session_is_ignored() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.composer.mention_files.1 = "zz".to_owned();
    let foreign = SessionKey::new(server, SessionId::try_new("ses_other").expect("fixture id"));
    app.complete(
        &mut service,
        Completion::MentionFiles {
            session: foreign,
            query: "zz".to_owned(),
            result: Err("boom".to_owned()),
        },
    )
    .await;
    assert!(
        app.composer.mention_error.is_none(),
        "another session's lookup must not surface here"
    );
    assert!(
        app.composer.mention_files.2.is_empty(),
        "another session's entries must not be accepted here"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_stale_open_completion_keeps_the_newer_opening_indicator() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let other = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("fixture id"),
    );
    let mut app = App::new(None, None);
    app.conversation.session = Some(other.clone());
    app.persistence.opening = Some(other.clone());
    app.complete_opened(
        &mut service,
        Completion::Opened {
            session: session.clone(),
            detail: None,
            detail_error: None,
            stored: Ok(super::StoredComposer {
                draft: None,
                submissions: Vec::new(),
            }),
            captured: super::ComposerCapture::new(session.clone(), 0, &String::new()),
            awaiting: Vec::new(),
        },
    )
    .await;
    assert_eq!(
        app.persistence.opening,
        Some(other.clone()),
        "a stale open must not hide the newer open still in flight"
    );
    app.complete_opened(
        &mut service,
        Completion::Opened {
            session: other.clone(),
            detail: None,
            detail_error: None,
            stored: Ok(super::StoredComposer {
                draft: None,
                submissions: Vec::new(),
            }),
            captured: super::ComposerCapture::new(other.clone(), 0, &String::new()),
            awaiting: Vec::new(),
        },
    )
    .await;
    assert_eq!(
        app.persistence.opening, None,
        "the matching open clears the flag"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_failed_detail_subscription_surfaces_a_notice() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.persistence.opening = Some(session.clone());
    app.complete_opened(
        &mut service,
        Completion::Opened {
            session: session.clone(),
            detail: None,
            detail_error: Some("supervisor stopped".to_owned()),
            stored: Ok(super::StoredComposer {
                draft: None,
                submissions: Vec::new(),
            }),
            captured: super::ComposerCapture::new(session.clone(), 0, &String::new()),
            awaiting: Vec::new(),
        },
    )
    .await;
    assert!(
        app.notice.text.contains("Session details unavailable"),
        "notice: {:?}",
        app.notice
    );
    assert!(
        app.notice.text.contains("supervisor stopped"),
        "notice: {:?}",
        app.notice
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_dead_guarded_task_releases_its_flag() {
    let mut app = App::new(None, None);
    let session = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_guard").expect("fixture id"),
    );
    // Each guard flag, released by a panicking task registered in
    // the settling ledger the way the dispatch sites register it.
    let cases: [(
        &str,
        crate::app::dispatches::SettlingKind,
        Option<SessionKey>,
    ); 4] = [
        (
            "creating",
            crate::app::dispatches::SettlingKind::Creating,
            None,
        ),
        ("queue", crate::app::dispatches::SettlingKind::Queue, None),
        (
            "interaction",
            crate::app::dispatches::SettlingKind::Interaction,
            Some(session.clone()),
        ),
        (
            "older",
            crate::app::dispatches::SettlingKind::LoadingOlder,
            None,
        ),
    ];
    for (name, kind, case_session) in cases {
        app.dispatches.set_creating(true);
        app.queue.set_pending(true);
        app.conversation.loading_older = true;
        if let Some(case_session) = &case_session {
            app.permissions
                .interaction_pending
                .insert(case_session.clone());
        }
        let mut effects: Effects = Effects::new();
        let task = effects.spawn(async move {
            panic!("guarded dispatch died");
            #[expect(unreachable_code, reason = "panic! diverges, so the value after it is unreachable; it keeps the async block typed as a Completion for spawn")]
            Completion::OlderLoaded {
                session: SessionKey::new(
                    ServerId::new(),
                    SessionId::try_new("ses_guard").expect("fixture id"),
                ),
                text: super::Notice::info(String::new()),
            }
        });
        app.dispatches.track(
            task.id(),
            crate::app::dispatches::Settling {
                session: case_session,
                kind,
            },
        );
        let Some(Err(error)) = effects.join_next_with_id().await else {
            panic!("the panicking task fails its join");
        };
        app.task_failed(&error);
        match name {
            "creating" => {
                assert!(!app.dispatches.creating(), "creating released");
                assert!(
                    app.queue.pending() && app.conversation.loading_older,
                    "creating failure releases no other flag"
                );
            }
            "queue" => {
                assert!(!app.queue.pending(), "queue_pending released");
                assert!(
                    app.dispatches.creating() && app.conversation.loading_older,
                    "queue failure releases no other flag"
                );
            }
            "interaction" => {
                assert!(
                    !app.permissions.interaction_pending.contains(&session),
                    "interaction_pending released"
                );
                assert!(
                    app.dispatches.creating()
                        && app.queue.pending()
                        && app.conversation.loading_older,
                    "interaction failure releases no other flag"
                );
            }
            _ => {
                assert!(!app.conversation.loading_older, "loading_older released");
                assert!(
                    app.dispatches.creating() && app.queue.pending(),
                    "older-history failure releases no other flag"
                );
            }
        }
        assert!(app.dispatches.is_empty(), "the failed task is forgotten");
    }
}

#[tokio::test]
async fn a_saved_background_draft_is_evicted_after_a_switch() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let other = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("fixture id"),
    );
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.edit(&mut service, |editor| {
        editor.set_text("background draft".to_owned());
        true
    });
    app.catalog
        .greetings
        .insert(session.clone(), "hello".to_owned());
    let mut effects = Effects::new();
    app.begin_open(&mut service, &mut effects, other.clone())
        .expect("begin open second");
    while !effects.is_empty() {
        match tokio::time::timeout(Duration::from_secs(5), effects.join_next()).await {
            Ok(Some(Ok(completion))) => app.complete(&mut service, completion).await,
            Ok(Some(Err(error))) => app.task_failed(&error),
            Ok(None) => break,
            Err(_) => panic!("open effects settle"),
        }
    }
    assert_eq!(app.conversation.session.as_ref(), Some(&other));
    assert!(
        !app.composer.drafts.contains_key(&session),
        "the saved background draft is evicted once storage owns it"
    );
    assert!(
        !app.catalog.greetings.contains_key(&session),
        "the background greeting is evicted with its draft"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn footer_counts_click_opens_jobs() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;
    app.conversation.jobs.update(
        &session,
        &runtime::JobsState::Confirmed(vec![runtime::JobInfo {
            id: "job_footer".to_owned(),
            session_id: None,
            kind: "shell".to_owned(),
            status: "running".to_owned(),
            title: None,
            description: None,
            shell_id: Some("shell_footer".to_owned()),
            command: Some("cargo test".to_owned()),
            child_session_id: None,
        }]),
        &[],
    );
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24)).expect("test backend");
    terminal.draw(|frame| app.render(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..24).map(|y| row_text(buffer, y)).collect();
    assert!(
        rows.iter().any(|row| row.contains("1 shell")),
        "running shell count painted: {rows:?}"
    );
    assert!(
        app.screen
            .footer_hits
            .iter()
            .any(|(_, action)| *action == crate::footer::FooterAction::Jobs),
        "a footer hit rect routes to jobs: {:?}",
        app.screen.footer_hits
    );
    let mut effects = Effects::new();
    app.footer_click(
        &mut service,
        &mut effects,
        crate::footer::FooterAction::Jobs,
    )
    .expect("footer jobs click");
    assert!(
        matches!(app.screen.route, Route::Jobs),
        "clicking the counts segment opens jobs"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_failed_pending_model_load_clears_the_guard_and_can_retry() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut app = App::new(None, Some(service.storage()));
    app.conversation.session = Some(session.clone());
    app.composer.pending_model_loads.insert(session.clone());
    app.complete(
        &mut service,
        Completion::PendingModelLoaded {
            session: session.clone(),
            result: Err("storage unavailable".to_owned()),
        },
    )
    .await;
    assert!(
        !app.composer.pending_model_loads.contains(&session),
        "a finished load leaves the set even on failure"
    );
    assert!(
        app.notice.text.contains("could not be loaded"),
        "the failure surfaces instead of vanishing: {}",
        app.notice.text
    );
    let mut effects = Effects::new();
    super::persist::schedule_pending_model_load(
        &app.persistence,
        &mut app.composer,
        &mut effects,
        &session,
    );
    assert_eq!(effects.len(), 1, "the next open may retry the load");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_second_pending_model_flush_waits_for_the_write_in_flight() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    let mut app = App::new(None, Some(service.storage()));
    let first = harness_api::ModelRef {
        provider_id: "p".to_owned(),
        id: "model-a".to_owned(),
        variant: None,
    };
    let second = harness_api::ModelRef {
        provider_id: "p".to_owned(),
        id: "model-b".to_owned(),
        variant: None,
    };
    app.composer.pending_models.insert(session.clone(), first);
    app.composer.pending_model_saves.insert(session.clone());
    let mut effects = Effects::new();
    super::persist::flush_pending_models(&app.persistence, &mut app.composer, &mut effects);
    assert_eq!(effects.len(), 1, "first flush spawns one write");
    // A newer choice lands while that write is in flight.
    app.composer.pending_models.insert(session.clone(), second);
    app.composer.pending_model_saves.insert(session.clone());
    super::persist::flush_pending_models(&app.persistence, &mut app.composer, &mut effects);
    assert_eq!(effects.len(), 1, "no second write races the one in flight");
    assert!(
        app.composer.pending_model_saves.contains(&session),
        "the newer choice stays dirty until the first write lands"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_sessionless_compaction_completion_releases_the_tracked_guard() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.dispatches.begin_compaction(session.clone());
    app.composer
        .drafts
        .insert(session.clone(), Draft::default());
    app.composer
        .drafts
        .get_mut(&session)
        .expect("draft")
        .pending = true;
    let outcome = client_core::OperationOutcome::new(
        client_core::OperationId::new(91),
        client_core::OperationKind::Revert,
        None,
        Ok(runtime::CommandOutcome::Succeeded),
    );
    app.finish_compaction(&mut service, outcome, 0, &session)
        .await;
    assert!(
        !app.dispatches.compaction_in_flight(&session),
        "the tracked guard is released even without a session on the outcome"
    );
    assert!(
        !app.composer.drafts[&session].pending,
        "the draft pending flag is cleared too"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn failed_rejected_and_unknown_compaction_completions_release_the_guard() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let outcomes = [
        Err(runtime::RuntimeError::SupervisorStopped),
        Ok(runtime::CommandOutcome::Rejected {
            reason: "offline".to_owned(),
        }),
        Ok(runtime::CommandOutcome::NotAdmitted {
            reason: "busy".to_owned(),
        }),
        Ok(runtime::CommandOutcome::Unknown {
            reason: "lost".to_owned(),
        }),
    ];
    for (index, result) in outcomes.into_iter().enumerate() {
        app.dispatches.begin_compaction(session.clone());
        app.composer
            .drafts
            .insert(session.clone(), Draft::default());
        app.composer
            .drafts
            .get_mut(&session)
            .expect("draft")
            .pending = true;
        let outcome = client_core::OperationOutcome::new(
            client_core::OperationId::new(100 + index as u64),
            client_core::OperationKind::Revert,
            Some(session.clone()),
            result,
        );
        app.finish_compaction(&mut service, outcome, 0, &session)
            .await;
        assert!(
            !app.dispatches.compaction_in_flight(&session),
            "case {index} releases the session guard"
        );
        assert!(
            !app.composer.drafts[&session].pending,
            "case {index} clears the draft pending flag"
        );
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_compaction_completion_naming_another_session_still_releases_the_tracked_guard() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.dispatches.begin_compaction(session.clone());
    let other = SessionKey::new(
        session.server(),
        SessionId::try_new("ses_other").expect("other session"),
    );
    let outcome = client_core::OperationOutcome::new(
        client_core::OperationId::new(92),
        client_core::OperationKind::Revert,
        Some(other),
        Ok(runtime::CommandOutcome::Succeeded),
    );
    app.finish_compaction(&mut service, outcome, 0, &session)
        .await;
    assert!(
        !app.dispatches.compaction_in_flight(&session),
        "the tracked session is authoritative for releasing the guard"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn switching_sessions_keeps_the_guard_until_its_compaction_settles() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open the source conversation");
    app.dispatches.begin_compaction(session.clone());
    let other = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("second session"),
    );
    app.open(&mut service, other.clone())
        .await
        .expect("switch sessions while the request is in flight");
    assert!(
        app.dispatches.compaction_in_flight(&session),
        "the guard stays with its own session while another is visible"
    );
    let outcome = client_core::OperationOutcome::new(
        client_core::OperationId::new(93),
        client_core::OperationKind::Revert,
        Some(session.clone()),
        Ok(runtime::CommandOutcome::Succeeded),
    );
    app.finish_compaction(&mut service, outcome, 0, &session)
        .await;
    assert!(
        !app.dispatches.compaction_in_flight(&session),
        "settling after a session switch still releases the original session"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_panicking_or_cancelled_compaction_task_releases_the_guard() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");

    let mut effects = Effects::new();
    let task = effects.spawn(async {
        panic!("compaction dispatch panicked");
        #[expect(unreachable_code, reason = "panic! diverges, so the value after it is unreachable; it keeps the async block typed as a Completion for spawn")]
        Completion::DraftSaved {
            session: SessionKey::new(
                ServerId::new(),
                SessionId::try_new("ses_panicked").expect("session id"),
            ),
            result: Ok(()),
        }
    });
    app.dispatches.begin_compaction(session.clone());
    app.composer
        .drafts
        .insert(session.clone(), Draft::default());
    app.track_settling(task.id(), &session, Compaction::Active);
    let Some(Err(error)) = effects.join_next_with_id().await else {
        panic!("the panicking compaction task fails its join");
    };
    app.task_failed(&error);
    assert!(
        !app.dispatches.compaction_in_flight(&session),
        "a panicking task releases the compaction guard"
    );
    assert!(
        !app.composer.drafts[&session].pending,
        "a panicking task releases the pending draft"
    );

    let mut effects = Effects::new();
    let cancel_session = session.clone();
    let task = effects.spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Completion::DraftSaved {
            session: cancel_session,
            result: Ok(()),
        }
    });
    app.dispatches.begin_compaction(session.clone());
    app.track_settling(task.id(), &session, Compaction::Active);
    effects.abort_all();
    let Some(Err(error)) = effects.join_next_with_id().await else {
        panic!("the cancelled compaction task fails its join");
    };
    app.task_failed(&error);
    assert!(
        !app.dispatches.compaction_in_flight(&session),
        "a cancelled task releases the compaction guard"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn an_unknown_compaction_notice_is_announced_once_and_not_on_every_refresh() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_compaction_started", "created": 10.0,
            "type": "session.compaction.started",
            "data": {"sessionID": "ses_long", "reason": "manual"}
        }))
        .await
        .expect("emit compaction started");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if super::compaction::phase(app.conversation.snapshot.as_deref(), &session)
                == Some(&runtime::CompactionPhase::Running)
            {
                break;
            }
            updates.recv().await.expect("running compaction update");
        }
    })
    .await
    .expect("running phase publishes");
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_compaction_idle", "created": 11.0,
            "type": "session.idle",
            "data": {"sessionID": "ses_long"}
        }))
        .await
        .expect("emit idle while running");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if super::compaction::phase(app.conversation.snapshot.as_deref(), &session)
                == Some(&runtime::CompactionPhase::Unknown)
            {
                break;
            }
            updates.recv().await.expect("unknown compaction update");
        }
    })
    .await
    .expect("stale running settles to unknown");
    assert!(
        app.notice.text.contains("Compaction result unknown"),
        "the unknown phase is announced once: {:?}",
        app.notice
    );
    app.notice.clear();
    app.refresh(&mut service, server).await;
    assert!(
        app.notice.text.is_empty(),
        "the unknown notice does not return on refresh: {:?}",
        app.notice
    );
    app.refresh(&mut service, server).await;
    assert!(
        app.notice.text.is_empty(),
        "the unknown notice stays gone: {:?}",
        app.notice
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn the_daemon_pending_model_shows_when_no_local_choice_exists() {
    let server = ServerId::new();
    let session = SessionKey::new(
        server,
        SessionId::try_new("ses_pending").expect("fixture id"),
    );
    let daemon_pending = harness_api::ModelRef {
        provider_id: "daemon".to_owned(),
        id: "daemon-model".to_owned(),
        variant: None,
    };
    let mut summary = pending_summary(&session, runtime::SessionActivity::Idle, None);
    summary.pending_model = Some(daemon_pending.clone());
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![summary],
    ));
    assert_eq!(
        app.effective_pending_model(&session),
        Some(daemon_pending.clone()),
        "the daemon-reported pending model is read"
    );
    let local = harness_api::ModelRef {
        provider_id: "local".to_owned(),
        id: "local-model".to_owned(),
        variant: None,
    };
    app.composer
        .pending_models
        .insert(session.clone(), local.clone());
    assert_eq!(
        app.effective_pending_model(&session),
        Some(local),
        "a local deferred choice outranks the daemon record"
    );
}

#[test]
fn the_daemon_pending_agent_is_read() {
    let server = ServerId::new();
    let session = SessionKey::new(
        server,
        SessionId::try_new("ses_pending_agent").expect("fixture id"),
    );
    let mut summary = pending_summary(&session, runtime::SessionActivity::Idle, None);
    summary.agent = Some("build".to_owned());
    summary.pending_agent = Some("plan".to_owned());
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![summary],
    ));
    assert_eq!(
        app.effective_pending_agent(&session),
        Some("plan".to_owned()),
        "the daemon-reported pending agent is read"
    );
}

#[tokio::test]
async fn a_failed_launch_server_selection_is_surfaced() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, _session) = connect_fake(&fake);
    let mut app = App::new(None, None);
    super::select_launch_server(&mut app, &mut service, ServerId::new());
    assert!(
        app.notice
            .text
            .contains("Could not select the launch server"),
        "notice: {:?}",
        app.notice
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn a_failed_child_watch_disable_keeps_the_old_root() {
    let root = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_root").expect("fixture id"),
    );
    let mut watched = Some(root.clone());
    assert!(
        !super::settle_child_watch_disable(
            &mut watched,
            &root,
            Err("supervisor stopped".to_owned()),
        ),
        "a failed disable stops the caller from proceeding"
    );
    assert_eq!(
        watched,
        Some(root.clone()),
        "the old root stays recorded for the next refresh"
    );
    assert!(
        super::settle_child_watch_disable(&mut watched, &root, Ok(())),
        "a successful disable lets the caller proceed"
    );
    assert_eq!(watched, None, "a successful disable clears the root");
}

#[tokio::test]
async fn help_scrolls_and_lists_generated_rows() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE),
    )
    .await
    .expect("open help");
    assert!(matches!(app.screen.route, Route::Help));
    assert_eq!(
        app.screen.overlay_base,
        Some(super::OverlayBase::Conversation)
    );
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).expect("test backend");
    terminal.draw(|frame| app.render(frame)).expect("draw help");
    let buffer = terminal.backend().buffer();
    // C1-05 overlay geometry at 80x24: pane clamped to 22 rows
    // (height-2), rule at row 2, title row 3, hints on last row 23.
    assert_eq!(row_text(buffer, 2).trim_end(), "▔".repeat(80));
    assert_eq!(
        buffer.cell((0, 2)).expect("rule cell").fg,
        margarita_ui::theme::PERMISSION
    );
    assert!(
        row_text(buffer, 3).contains("Help"),
        "{}",
        row_text(buffer, 3)
    );
    assert!(
        row_text(buffer, 5).contains("/compact"),
        "{}",
        row_text(buffer, 5)
    );
    assert_eq!(
        row_text(buffer, 23).trim_end(),
        "  ↑/↓ to scroll · esc to close"
    );
    assert!(
        app.screen.overlay_area.y == 2 && app.screen.overlay_area.height == 22,
        "{:?}",
        app.screen.overlay_area
    );
    assert!(
        app.conversation.transcript_area.height <= 3,
        "transcript keeps only its clamped rows above the pane: {:?}",
        app.conversation.transcript_area
    );
    let first: String = (0..24)
        .map(|row| row_text(buffer, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(first.contains("/compact"), "generated rows: {first}");
    assert!(first.contains("esc to close"), "{first}");
    for _ in 0..80 {
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        )
        .await
        .expect("scroll help");
    }
    assert!(app.screen.help_scroll > 0);
    assert_eq!(
        app.screen.help_scroll,
        super::overlay::help_scroll_max(&app.conversation, &app.screen),
        "down keys clamp at the last useful offset"
    );
    let below_max =
        super::overlay::help_scroll_max(&app.conversation, &app.screen).saturating_sub(10);
    app.screen.help_scroll = below_max;
    let wheel = crossterm::event::MouseEvent {
        // Wheel down moves down the help list by the wheel step and
        // clamps at the same maximum as the Down key.
        kind: MouseEventKind::ScrollDown,
        column: 5,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    app.mouse(&mut service, &mut effects, wheel).await;
    assert_eq!(
        app.screen.help_scroll,
        (below_max + 3).min(super::overlay::help_scroll_max(
            &app.conversation,
            &app.screen
        )),
        "wheel scrolling advances by the wheel step from below the maximum"
    );
    app.screen.help_scroll = super::overlay::help_scroll_max(&app.conversation, &app.screen);
    app.mouse(&mut service, &mut effects, wheel).await;
    assert_eq!(
        app.screen.help_scroll,
        super::overlay::help_scroll_max(&app.conversation, &app.screen),
        "wheel scrolling clamps at the same offset"
    );
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw scrolled help");
    let scrolled: String = (0..24)
        .map(|row| row_text(terminal.backend().buffer(), row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        scrolled.contains("Ctrl+W") || scrolled.contains("Esc Esc"),
        "{scrolled}"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn help_overlay_at_40x12_paints_rule_title_hints_and_nothing_below() {
    let mut app = App::new(
        Some(&SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_help").expect("session"),
        )),
        None,
    );
    app.screen.route = Route::Conversation;
    app.screen.open_help();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12)).expect("test backend");
    terminal.draw(|frame| app.render(frame)).expect("draw help");
    let buffer = terminal.backend().buffer();
    // Pane clamped to height-2 = 10 rows: rule row 2, title 3, hints 11.
    assert_eq!(row_text(buffer, 2).trim_end(), "▔".repeat(40));
    assert!(
        row_text(buffer, 3).contains("Help"),
        "{}",
        row_text(buffer, 3)
    );
    assert!(
        row_text(buffer, 11).contains("esc to close"),
        "{}",
        row_text(buffer, 11)
    );
    // Transcript's last painted line sits directly above the rule:
    // row 1 is transcript content (welcome), never overlay chrome.
    assert!(!row_text(buffer, 1).contains("Help"));
    // Nothing paints below the hint row: the product pane ends at
    // the last screen row.
    assert_eq!(
        app.screen.overlay_area.y + app.screen.overlay_area.height,
        buffer.area.height,
        "the help pane ends at the last row, below which nothing paints"
    );
}

#[tokio::test]
async fn notice_tone_decides_the_colour_not_the_words() {
    fn notice_fg(
        terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
        app: &mut App,
    ) -> ratatui::style::Color {
        terminal.draw(|frame| app.render(frame)).expect("draw");
        let buffer = terminal.backend().buffer();
        // The notice row is the one carrying either palette colour for
        // the notice text; the footer hint is dim too, so scan every
        // cell for the first ERROR/DIM run that spells the notice.
        for row in 0..buffer.area.height {
            let line: String = (0..buffer.area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect();
            let color = buffer[(1, row)].fg;
            if line.contains(&app.notice.text)
                && (color == margarita_ui::theme::ERROR || color == margarita_ui::theme::DIM)
            {
                return color;
            }
        }
        panic!("notice not painted: {:?}", app.notice.text);
    }
    let fake = FakeServer::start(FakeConfig::long(6))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).expect("test backend");
    // Info text that merely contains error-ish words stays dim.
    app.notice_info("No errors found");
    assert_eq!(
        notice_fg(&mut terminal, &mut app),
        margarita_ui::theme::DIM,
        "info notice containing 'errors' must not be red"
    );
    assert_eq!(app.notice.tone, super::Tone::Info);
    // A failed operation's notice is red whatever its wording.
    app.notice_error("An operation failed unexpectedly");
    assert_eq!(
        notice_fg(&mut terminal, &mut app),
        margarita_ui::theme::ERROR,
        "error notice must be red"
    );
    assert_eq!(app.notice.tone, super::Tone::Error);
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn interrupt_notice_waits_for_the_confirmed_outcome() {
    // Esc must not claim success at daemon ack time. The
    // notice appears only when a snapshot confirms the
    // turn ended interrupted; any other outcome is an
    // error, and a still-working session says nothing.
    let server = ServerId::new();
    let key = SessionKey::new(server, SessionId::try_new("ses_cut").expect("fixture id"));
    let mut app = App::new(None, None);
    app.conversation.session = Some(key.clone());
    app.track_pending_interrupt(key.clone());
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(
            &key,
            runtime::SessionActivity::Busy,
            Some(runtime::ExecutionResult::Interrupted),
        )],
    ));
    app.note_pending_interrupts();
    assert!(
        app.notice.is_empty(),
        "no success claim while the turn still runs: {:?}",
        app.notice
    );
    assert!(
        app.permissions.pending_interrupts.contains_key(&key),
        "still pending while working"
    );
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(
            &key,
            runtime::SessionActivity::Idle,
            Some(runtime::ExecutionResult::Interrupted),
        )],
    ));
    app.note_pending_interrupts();
    assert_eq!(app.notice.text, "Interrupted");
    assert_eq!(app.notice.tone, super::Tone::Info);
    assert!(
        app.permissions.pending_interrupts.is_empty(),
        "confirmed outcome clears the pending entry"
    );
    app.notice.clear();
    app.track_pending_interrupt(key.clone());
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(
            &key,
            runtime::SessionActivity::Idle,
            Some(runtime::ExecutionResult::Succeeded),
        )],
    ));
    app.note_pending_interrupts();
    assert_eq!(app.notice.text, "Interrupt not confirmed");
    assert_eq!(app.notice.tone, super::Tone::Error);
    assert!(app.permissions.pending_interrupts.is_empty());
}

fn pending_summary(
    key: &SessionKey,
    activity: runtime::SessionActivity,
    last: Option<runtime::ExecutionResult>,
) -> runtime::SessionSummary {
    runtime::SessionSummary {
        permission_mode: None,
        permission_policy: None,
        revert: None,
        key: key.clone(),
        title: "fixture".to_owned(),
        project_id: identity::ProjectId::try_new("project").expect("project"),
        location: "/work".to_owned(),
        parent: None,
        updated_ms: 1,
        agent: None,
        pending_agent: None,
        pending_model: None,
        model: None,
        cost: None,
        tokens: harness_api::Usage::default(),
        outcome: None,
        viewed: false,
        idle_ms: None,
        activity,
        last_execution: last,
        status_observed_ms: 0,
        busy: false,
        busy_ms: None,
        archived: false,
        binding: identity::BindingRevision::INITIAL,
    }
}

fn pending_snapshot(
    server: ServerId,
    epoch: identity::ConnectionEpoch,
    sessions: Vec<runtime::SessionSummary>,
) -> Arc<runtime::ServerSnapshot> {
    Arc::new(runtime::ServerSnapshot {
        server,
        epoch,
        status: runtime::ConnectionStatus::Ready,
        version: None,
        server_now_ms: 0,
        sessions: Arc::from(sessions),
        resources: Arc::from(Vec::new()),
        models: Arc::from(Vec::new()),
        agents: Arc::from(Vec::new()),
        commands: Arc::from(Vec::new()),
        mcp_servers: Arc::from(Vec::new()),
        location_catalogs: Arc::from(Vec::new()),
        capabilities: runtime::Capabilities::default(),
        prompt_policy: harness_api::PromptPolicy::default(),
        inbox: Arc::from(Vec::new()),
        compaction: None,
        goal: Default::default(),
        revert_phase: None,
        jobs: Default::default(),
        queue: None,
        turn_work: None,
        live: None,
        live_revision: 0,
        active: None,
        permissions: Arc::from(Vec::new()),
        forms: Arc::from(Vec::new()),
        location_forms: Arc::from(Vec::new()),
        shell_outputs: Arc::from(Vec::new()),
        last_error: None,
        transcript_revision: 0,
        sessions_revision: 0,
        resources_revision: 0,
        interactions_revision: 0,
        inbox_revision: 0,
        catalog_revision: 0,
        child_activity: Default::default(),
        diagnostics: Arc::from(Vec::new()),
        shell_output_revision: 0,
        connection_revision: 0,
        publication_revision: 0,
    })
}

#[test]
fn pending_interrupt_expires_when_its_session_is_absent() {
    let server = ServerId::new();
    let key = SessionKey::new(server, SessionId::try_new("ses_gone").expect("fixture id"));
    let mut app = App::new(None, None);
    app.conversation.session = Some(key.clone());
    app.track_pending_interrupt(key.clone());
    // A ready snapshot that no longer lists the session: the press
    // must expire silently instead of waiting to announce whatever
    // a later turn does.
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![],
    ));
    app.note_pending_interrupts();
    assert!(
        app.permissions.pending_interrupts.is_empty(),
        "absent session expires the pending press"
    );
    assert!(app.notice.is_empty(), "absent expiry claims nothing");
}

#[test]
fn pending_interrupt_expires_on_its_deadline() {
    let server = ServerId::new();
    let key = SessionKey::new(server, SessionId::try_new("ses_slow").expect("fixture id"));
    let mut app = App::new(None, None);
    app.conversation.session = Some(key.clone());
    app.track_pending_interrupt(key.clone());
    app.permissions
        .pending_interrupts
        .get_mut(&key)
        .expect("tracked press")
        .deadline = Instant::now() - Duration::from_secs(1);
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
    ));
    app.note_pending_interrupts();
    assert!(
        app.permissions.pending_interrupts.is_empty(),
        "an overdue press expires even while the turn still runs"
    );
    assert_eq!(app.notice.text, "Interrupt not confirmed");
    assert_eq!(app.notice.tone, super::Tone::Error);
}

#[test]
fn pending_interrupt_expires_on_epoch_change() {
    let server = ServerId::new();
    let key = SessionKey::new(server, SessionId::try_new("ses_epoch").expect("fixture id"));
    let mut app = App::new(None, None);
    app.conversation.session = Some(key.clone());
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
    ));
    app.track_pending_interrupt(key.clone());
    // Reconnect on a new epoch, then a snapshot that would have
    // confirmed against the old connection: the press must expire
    // silently, never announce "Interrupted" from stale facts.
    let next_epoch = identity::ConnectionEpoch::INITIAL
        .checked_next()
        .expect("next epoch");
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        next_epoch,
        vec![pending_summary(
            &key,
            runtime::SessionActivity::Idle,
            Some(runtime::ExecutionResult::Interrupted),
        )],
    ));
    app.note_pending_interrupts();
    assert!(app.permissions.pending_interrupts.is_empty());
    assert!(
        app.notice.is_empty(),
        "a press from the old epoch confirms nothing: {:?}",
        app.notice
    );
}

#[test]
fn pending_interrupt_confirmed_after_deadline_still_announces_interrupted() {
    let server = ServerId::new();
    let key = SessionKey::new(server, SessionId::try_new("ses_late").expect("fixture id"));
    let mut app = App::new(None, None);
    app.conversation.session = Some(key.clone());
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
    ));
    app.track_pending_interrupt(key.clone());
    app.permissions
        .pending_interrupts
        .get_mut(&key)
        .expect("tracked press")
        .deadline = Instant::now() - Duration::from_secs(1);
    // The deadline passed during a disconnect gap, but the ready
    // snapshot on the same epoch shows the turn did end
    // Interrupted: that confirmation wins over the deadline.
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(
            &key,
            runtime::SessionActivity::Idle,
            Some(runtime::ExecutionResult::Interrupted),
        )],
    ));
    app.note_pending_interrupts();
    assert_eq!(app.notice.text, "Interrupted");
    assert_eq!(app.notice.tone, super::Tone::Info);
    assert!(app.permissions.pending_interrupts.is_empty());
}

#[test]
fn pending_interrupt_deadline_after_epoch_change_expires_silently() {
    let server = ServerId::new();
    let key = SessionKey::new(
        server,
        SessionId::try_new("ses_reconnect").expect("fixture id"),
    );
    let mut app = App::new(None, None);
    app.conversation.session = Some(key.clone());
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(&key, runtime::SessionActivity::Busy, None)],
    ));
    app.track_pending_interrupt(key.clone());
    app.permissions
        .pending_interrupts
        .get_mut(&key)
        .expect("tracked press")
        .deadline = Instant::now() - Duration::from_secs(1);
    // Reconnected on a new epoch with a passed deadline: the
    // stale press expires silently instead of announcing a
    // false "Interrupt not confirmed" for the new connection.
    let next_epoch = identity::ConnectionEpoch::INITIAL
        .checked_next()
        .expect("next epoch");
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        next_epoch,
        vec![pending_summary(
            &key,
            runtime::SessionActivity::Idle,
            Some(runtime::ExecutionResult::Interrupted),
        )],
    ));
    app.note_pending_interrupts();
    assert!(app.permissions.pending_interrupts.is_empty());
    assert!(
        app.notice.is_empty(),
        "a stale-epoch press past its deadline claims nothing: {:?}",
        app.notice
    );
}

#[test]
fn painted_change_detects_prompt_policy_only_change() {
    let server = ServerId::new();
    let key = SessionKey::new(
        server,
        SessionId::try_new("ses_policy").expect("fixture id"),
    );
    let base = pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(&key, runtime::SessionActivity::Idle, None)],
    );
    assert!(
        !super::snapshot_painted_changed(Some(&base), Some(&base)),
        "identical snapshots paint no change"
    );
    let mut changed: runtime::ServerSnapshot = (*base).clone();
    changed.prompt_policy = harness_api::PromptPolicy {
        mention_dialect: harness_api::MentionDialect::OpenCodeUri,
        ..harness_api::PromptPolicy::default()
    };
    assert!(
        super::snapshot_painted_changed(Some(&base), Some(&Arc::new(changed))),
        "a prompt-policy-only change must repaint (Help reads it)"
    );
}

#[test]
fn create_baseline_without_a_snapshot_is_an_error_not_empty() {
    let location = LocationKey::try_new("/work").expect("fixture directory");
    assert!(
        super::create_baseline_from(None, &location).is_err(),
        "no snapshot must not guess an empty baseline"
    );
    let server = ServerId::new();
    let here = SessionKey::new(server, SessionId::try_new("ses_here").expect("fixture id"));
    let mut other_summary = pending_summary(
        &SessionKey::new(server, SessionId::try_new("ses_there").expect("fixture id")),
        runtime::SessionActivity::Idle,
        None,
    );
    other_summary.location = "/elsewhere".to_owned();
    let snapshot = pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![
            pending_summary(&here, runtime::SessionActivity::Idle, None),
            other_summary,
        ],
    );
    let baseline = super::create_baseline_from(Some(&snapshot), &location)
        .expect("baseline from a ready snapshot");
    assert_eq!(baseline, std::collections::BTreeSet::from([here]));
}

#[tokio::test]
async fn a_failed_interrupt_prepare_leaves_no_pending_entry() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, _session) = connect_fake(&fake);
    service
        .ready_snapshot(_session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    let foreign = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_foreign").expect("fixture id"),
    );
    let mut effects = Effects::new();
    let result = app.interrupt(&mut service, &mut effects, foreign);
    assert!(result.is_err(), "preparing an unknown server must fail");
    assert!(
        app.permissions.pending_interrupts.is_empty(),
        "a prepare failure leaves nothing pending to fire later"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_dispatch_error_settles_only_its_own_press() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    let first = app.track_pending_interrupt(session.clone());
    let second = app.track_pending_interrupt(session.clone());
    // The first press fails after the second replaced it: the
    // newer press's entry and outcome stay untouched.
    app.complete(
        &mut service,
        Completion::Interrupt {
            session: session.clone(),
            press: first,
            result: Err("dispatch failed".to_owned()),
        },
    )
    .await;
    assert_eq!(
        app.permissions
            .pending_interrupts
            .get(&session)
            .map(|pending| pending.press),
        Some(second),
        "a superseded press must not remove the newer entry"
    );
    assert!(
        app.notice.is_empty(),
        "a superseded press claims nothing: {:?}",
        app.notice
    );
    // Confirmation lands, then the same press's late dispatch
    // error arrives: it must not overwrite the confirmed notice.
    app.conversation.snapshot = Some(pending_snapshot(
        server,
        identity::ConnectionEpoch::INITIAL,
        vec![pending_summary(
            &session,
            runtime::SessionActivity::Idle,
            Some(runtime::ExecutionResult::Interrupted),
        )],
    ));
    app.note_pending_interrupts();
    assert_eq!(app.notice.text, "Interrupted");
    app.complete(
        &mut service,
        Completion::Interrupt {
            session: session.clone(),
            press: second,
            result: Err("late dispatch failure".to_owned()),
        },
    )
    .await;
    assert_eq!(
        app.notice.text, "Interrupted",
        "a late dispatch error must not overwrite a confirmed outcome"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_failed_child_watch_enable_is_retried_on_the_next_refresh() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let running_child = runtime::JobInfo {
        id: "job_child".to_owned(),
        session_id: None,
        kind: "subagent".to_owned(),
        status: "running".to_owned(),
        title: None,
        command: None,
        description: None,
        shell_id: None,
        child_session_id: Some("ses_child_of_root".to_owned()),
    };
    let mut app = App::new(None, None);
    // Root on a server with no attached handle: enabling the watch
    // cannot succeed, so watched_root must stay unset and the next
    // refresh must retry rather than early-return forever.
    let foreign_root = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_foreign_root").expect("fixture id"),
    );
    app.conversation.session = Some(foreign_root.clone());
    app.conversation.jobs.update(
        &foreign_root,
        &runtime::JobsState::Confirmed(vec![running_child.clone()]),
        &[],
    );
    let mut effects = Effects::new();
    app.sync_child_watch(&service);
    app.drain_effects(&mut service, &mut effects).await;
    assert_eq!(
        app.connection.watched_root, None,
        "a failed enable must not be recorded as watching"
    );
    // The retry against the attached server records the watch.
    app.conversation.session = Some(session.clone());
    app.conversation.jobs.update(
        &session,
        &runtime::JobsState::Confirmed(vec![running_child]),
        &[],
    );
    app.sync_child_watch(&service);
    app.drain_effects(&mut service, &mut effects).await;
    assert_eq!(app.connection.watched_root, Some(session));
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn a_new_last_error_becomes_an_error_notice_once() {
    // Since A2, benign protocol diagnostics (such as an unrecognized
    // server event) travel on `snapshot.diagnostics`, never on
    // `last_error`, so `retire_notice` no longer special-cases them:
    // any value arriving on `last_error` is a real error announcement.
    let server = ServerId::new();
    let mut snapshot = runtime::ServerSnapshot {
        server,
        epoch: identity::ConnectionEpoch::INITIAL,
        status: runtime::ConnectionStatus::Ready,
        version: None,
        server_now_ms: 0,
        sessions: Arc::from(Vec::new()),
        resources: Arc::from(Vec::new()),
        models: Arc::from(Vec::new()),
        agents: Arc::from(Vec::new()),
        commands: Arc::from(Vec::new()),
        mcp_servers: Arc::from(Vec::new()),
        location_catalogs: Arc::from(Vec::new()),
        capabilities: runtime::Capabilities::default(),
        prompt_policy: harness_api::PromptPolicy::default(),
        inbox: Arc::from(Vec::new()),
        compaction: None,
        goal: Default::default(),
        revert_phase: None,
        jobs: Default::default(),
        queue: None,
        turn_work: None,
        live: None,
        live_revision: 0,
        active: None,
        permissions: Arc::from(Vec::new()),
        forms: Arc::from(Vec::new()),
        location_forms: Arc::from(Vec::new()),
        shell_outputs: Arc::from(Vec::new()),
        last_error: Some("the server stopped".to_owned()),
        transcript_revision: 0,
        sessions_revision: 0,
        resources_revision: 0,
        interactions_revision: 0,
        inbox_revision: 0,
        catalog_revision: 0,
        child_activity: Default::default(),
        diagnostics: Arc::from(Vec::new()),
        shell_output_revision: 0,
        connection_revision: 0,
        publication_revision: 0,
    };
    let mut app = App::new(None, None);
    app.conversation.snapshot = Some(Arc::new(snapshot.clone()));
    app.retire_notice();
    assert_eq!(app.notice.text, "the server stopped");
    assert_eq!(app.notice.tone, super::Tone::Error);
    assert_eq!(
        app.connection.last_error_seen(),
        Some("the server stopped"),
        "it is recorded as seen so it is not re-announced"
    );
    // The same error again does not re-announce.
    app.notice.clear();
    app.retire_notice();
    assert!(
        app.notice.is_empty(),
        "a seen error must not become a notice again: {:?}",
        app.notice
    );
    // A new, different error does become a red notice.
    snapshot.last_error = Some("the connection was lost".to_owned());
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app.retire_notice();
    assert_eq!(app.notice.text, "the connection was lost");
    assert_eq!(app.notice.tone, super::Tone::Error);
}

#[tokio::test]
async fn notice_and_idle_grace_do_not_move_the_transcript() {
    let fake = FakeServer::start(FakeConfig::long(6))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).expect("test backend");
    let last_line = |terminal: &ratatui::Terminal<ratatui::backend::TestBackend>| {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .rev()
            .find_map(|row| {
                let text: String = (0..buffer.area.width)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect();
                let text = text.trim_end().to_owned();
                if text.is_empty() {
                    None
                } else {
                    Some((row, text))
                }
            })
            .expect("a painted line")
    };
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw without notice");
    let (row_without, _) = last_line(&terminal);
    app.notice_info("something happened");
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw with notice");
    let (row_with, _) = last_line(&terminal);
    assert_eq!(
        row_with, row_without,
        "setting a notice must not move the last transcript line"
    );
    app.notice.clear();
    // Idle grace: a 2 s idle gap keeps the throbber facts, 4 s drops them.
    app.activity.started = Some(Instant::now() - Duration::from_secs(20));
    app.activity.idle_since = Some(Instant::now() - Duration::from_secs(2));
    assert!(
        app.activity_facts().is_some(),
        "a 2 s idle gap keeps the throbber row"
    );
    assert!(
        app.activity_redraw().is_some(),
        "the row keeps waking during the grace period"
    );
    app.activity.idle_since = Some(Instant::now() - Duration::from_secs(4));
    // C2-07: after the grace period the live row is replaced by the
    // done line in the same slot, so the row persists (now Completed).
    let done = app
        .activity_facts()
        .expect("done line replaces the live row");
    assert_eq!(done.phase, margarita_ui::throbber::Phase::Completed);
    assert!(done
        .completed_label
        .is_some_and(|label| label.starts_with("Done in")));
    service.shutdown().await.expect("shut down fixture client");
}

/// Regression: `busy_ms` is the epoch-ms start of the turn. A server clock
/// reading that says the turn began 60 s ago must give a 60 s elapsed turn
/// in both the throbber and the Done line, not hours since 1970.
#[tokio::test]
async fn turn_start_is_read_as_a_timestamp_against_the_server_clock() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let now = margarita_ui::throbber::now_ms() as i64;
    let mut snapshot = (*app
        .conversation
        .snapshot
        .clone()
        .expect("opened conversation has a snapshot"))
    .clone();
    snapshot.server_now_ms = now;
    let mut sessions: Vec<runtime::SessionSummary> = snapshot.sessions.to_vec();
    for summary in &mut sessions {
        if summary.key == session {
            summary.busy_ms = Some((now - 60_000) as f64);
            summary.activity = SessionActivity::Busy;
        }
    }
    snapshot.sessions = Arc::from(sessions);
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app.activity.server_clock = Some((now, Instant::now()));
    app.activity.started = Some(Instant::now());

    let facts = app.activity_facts().expect("a busy turn has a throbber");
    let elapsed = margarita_ui::throbber::now_ms().saturating_sub(facts.started_at_ms);
    assert!(
        (60_000..61_000).contains(&elapsed),
        "throbber shows a 60 s turn, got {elapsed} ms"
    );

    let done = app
        .make_done_line()
        .expect("a started turn has a done line");
    let finished = done.clone();
    let label = done.completed_label.expect("done line is labelled");
    assert!(label.starts_with("Done in 1m 0s"), "{label}");

    // A turn that was running when the connection went away is not done.
    let mut offline = (*app.conversation.snapshot.clone().expect("snapshot")).clone();
    offline.status = runtime::ConnectionStatus::Offline;
    app.conversation.snapshot = Some(Arc::new(offline));
    app.track_turn();
    assert!(app.activity_facts().is_none());
    // One that had finished keeps its line.
    app.activity.done_line = Some(finished);
    app.track_turn();
    assert!(app.activity.done_line.is_some());
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn typing_does_not_wait_for_storage() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let mut effects = Effects::new();
    for _ in 0..50 {
        app.key(
            &mut service,
            &mut effects,
            session.server(),
            &location,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        )
        .await
        .expect("type a character");
    }
    assert_eq!(
        app.persistence.draft_saves.len(),
        1,
        "50 keystrokes keep one pending save"
    );
    let scope = draft_store::scope(&session);
    let stored = service
        .storage()
        .read_draft(session.server(), scope.key())
        .await
        .expect("read stored draft");
    assert!(
        stored.is_none(),
        "no storage write ran while typing: {stored:?}"
    );
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text()
            .len(),
        50
    );
    // Backdate the due time and flush as the loop top does.
    for due in app.persistence.draft_saves.values_mut() {
        *due = Instant::now() - Duration::from_secs(1);
    }
    super::persist::flush_due(
        &mut app.persistence,
        &mut app.composer,
        &mut effects,
        Flush::Due,
    );
    assert!(app.persistence.draft_saves.is_empty());
    let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("draft save settles")
        .expect("draft save effect")
        .expect("draft save task");
    app.complete(&mut service, done).await;
    let stored = service
        .storage()
        .read_draft(session.server(), scope.key())
        .await
        .expect("read stored draft after flush")
        .expect("draft stored after flush");
    assert_eq!(stored.text, "a".repeat(50));
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_submit_is_never_resurrected_by_a_late_draft_save() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.edit(&mut service, |editor| {
        editor.set_text("a prompt that will be sent".to_owned());
        true
    });
    assert_eq!(app.persistence.draft_saves.len(), 1);
    let mut effects = Effects::new();
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("submit the typed prompt");
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("submit settles")
    {
        app.complete(&mut service, done.expect("submit effect"))
            .await;
    }
    // The stale save now runs; its flush-time revision is newer than
    // the submission record, so flushing it must not resurrect the
    // prompt as an unsent draft. (The accepted clear also scheduled a
    // save of the empty text, which removes the draft.)
    super::persist::flush_due(
        &mut app.persistence,
        &mut app.composer,
        &mut effects,
        Flush::All,
    );
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("late save settles")
    {
        app.complete(&mut service, done.expect("late save effect"))
            .await;
    }
    let scope = draft_store::scope(&session);
    let stored = service
        .storage()
        .read_draft(session.server(), scope.key())
        .await
        .expect("read stored draft");
    assert!(
        stored.is_none(),
        "a submitted prompt is not resurrected: {stored:?}"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn exit_flushes_pending_drafts() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.edit(&mut service, |editor| {
        editor.set_text("typed just before exit".to_owned());
        true
    });
    assert_eq!(app.persistence.draft_saves.len(), 1);
    let mut effects = Effects::new();
    super::persist::flush_due(
        &mut app.persistence,
        &mut app.composer,
        &mut effects,
        Flush::All,
    );
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("exit flush settles")
    {
        app.complete(&mut service, done.expect("exit flush effect"))
            .await;
    }
    let scope = draft_store::scope(&session);
    let stored = service
        .storage()
        .read_draft(session.server(), scope.key())
        .await
        .expect("read stored draft")
        .expect("exit flush stored the draft");
    assert_eq!(stored.text, "typed just before exit");
    service.shutdown().await.expect("shut down fixture client");
}

/// A structurally complete one-pixel PNG, as the sniffer requires.
const PIXEL_PNG: &[u8] =
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x00\x00\x00\x00";

#[tokio::test]
async fn an_unsent_attachment_survives_a_restart_exactly_once() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let cache = tempfile::tempdir().expect("attachment cache");
    let policy = harness_api::PromptPolicy {
        max_attachment_bytes: 1024,
        admitted_kinds: &[harness_api::AttachmentKind::Png],
        ..harness_api::PromptPolicy::default()
    };
    let admitted = draft_store::admit(
        &[harness_api::PromptFileAttachment {
            uri: format!("data:image/png;base64,{}", crate::base64::encode(PIXEL_PNG)),
            name: Some("pixel.png".to_owned()),
            ..harness_api::PromptFileAttachment::default()
        }],
        policy,
    )
    .expect("the fixture PNG is admitted");
    {
        let mut app = App::new(None, Some(service.storage()));
        app.persistence.attachments = Some(draft_store::AttachmentStore::open(cache.path()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.edit(&mut service, |editor| {
            editor.set_text("unsent with a picture".to_owned());
            true
        });
        app.composer
            .drafts
            .get_mut(&session)
            .expect("session draft")
            .attachments = admitted.attachments().to_vec();
        let mut effects = Effects::new();
        super::persist::flush_due(
            &mut app.persistence,
            &mut app.composer,
            &mut effects,
            Flush::All,
        );
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("draft save settles")
        {
            app.complete(&mut service, done.expect("draft save effect"))
                .await;
        }
        // Dropping the app is the restart: nothing else is flushed.
    }
    let mut app = App::new(None, Some(service.storage()));
    app.persistence.attachments = Some(draft_store::AttachmentStore::open(cache.path()));
    app.open(&mut service, session.clone())
        .await
        .expect("reopen after the restart");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("restored draft")
            .attachments,
        admitted.attachments().to_vec(),
        "the unsent attachment comes back with its draft"
    );
    let mut again = App::new(None, Some(service.storage()));
    again.persistence.attachments = Some(draft_store::AttachmentStore::open(cache.path()));
    again
        .open(&mut service, session.clone())
        .await
        .expect("reopen a second time");
    assert!(
        again
            .composer
            .drafts
            .get(&session)
            .expect("draft")
            .attachments
            .is_empty(),
        "the cache hands a set over exactly once"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn an_attachment_without_text_survives_a_restart() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let cache = tempfile::tempdir().expect("attachment cache");
    let directory = tempfile::tempdir().expect("attachment directory");
    let path = directory.path().join("pixel.png");
    std::fs::write(&path, PIXEL_PNG).expect("write the fixture PNG");
    {
        let mut app = App::new(None, Some(service.storage()));
        app.persistence.attachments = Some(draft_store::AttachmentStore::open(cache.path()));
        app.open(&mut service, session.clone())
            .await
            .expect("open fixture conversation");
        app.paste_clipboard_content(
            &mut service,
            ClipboardContent {
                files: vec![path],
                ..ClipboardContent::default()
            },
        );
        assert_eq!(
            app.composer
                .drafts
                .get(&session)
                .expect("draft")
                .attachments
                .len(),
            1
        );
        let mut effects = Effects::new();
        super::persist::flush_due(
            &mut app.persistence,
            &mut app.composer,
            &mut effects,
            Flush::All,
        );
        while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("draft save settles")
        {
            app.complete(&mut service, done.expect("draft save effect"))
                .await;
        }
        // Dropping the app is the restart: nothing else is flushed.
    }
    let mut app = App::new(None, Some(service.storage()));
    app.persistence.attachments = Some(draft_store::AttachmentStore::open(cache.path()));
    app.open(&mut service, session.clone())
        .await
        .expect("reopen after the restart");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("restored draft")
            .attachments
            .len(),
        1,
        "an attachment with no text still comes back with its draft"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn clipboard_text_pastes_as_text_and_a_clipboard_path_as_an_attachment() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");

    // Ordinary text reaches the draft through the terminal paste path.
    app.paste(&mut service, "ordinary text").await;
    // Clipboard text with no file behind it pastes as text too.
    app.paste_clipboard_content(
        &mut service,
        ClipboardContent {
            text: Some(" from the clipboard".to_owned()),
            ..ClipboardContent::default()
        },
    );
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text(),
        "ordinary text from the clipboard"
    );

    // A clipboard line naming a real file attaches the file instead.
    let directory = tempfile::tempdir().expect("attachment directory");
    let path = directory.path().join("pixel.png");
    std::fs::write(&path, PIXEL_PNG).expect("write the fixture PNG");
    app.paste_clipboard_content(
        &mut service,
        ClipboardContent {
            text: Some(format!("{}\n", path.display())),
            ..ClipboardContent::default()
        },
    );
    let draft = app.composer.drafts.get(&session).expect("draft");
    assert_eq!(
        draft.attachments.len(),
        1,
        "the path is admitted as one attachment"
    );
    assert_eq!(draft.attachments[0].name(), "pixel.png");
    assert_eq!(draft.attachments[0].mime(), "image/png");
    assert_eq!(
        draft.editor.text(),
        "ordinary text from the clipboard",
        "the path is not typed as text"
    );
    assert!(
        app.notice.text.contains("Attached 1 file: image/png"),
        "{}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_clipboard_attachment_is_sent_with_enter() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    // A clipboard image arrives as decoded pixels; the paste path turns them
    // into PNG. Here the fixture PNG stands in for those encoded bytes.
    app.paste_clipboard_content(
        &mut service,
        ClipboardContent {
            image: Some(PIXEL_PNG.to_vec()),
            ..ClipboardContent::default()
        },
    );
    // The OpenCode transport refuses empty prompt text, so the message
    // carries a line of text beside the attachment.
    app.paste(&mut service, "look at this").await;
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("Enter sends the attachment");
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("prompt settles")
    {
        app.complete(&mut service, done.expect("prompt effect"))
            .await;
    }
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.admitted_prompts.len(), 1, "the prompt is admitted");
        assert_eq!(state.admitted_prompts[0]["payload"]["text"], "look at this");
        let files = state.admitted_prompts[0]["payload"]["files"]
            .as_array()
            .expect("the prompt carries a files array");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["name"], "clipboard.png");
        assert!(
            files[0]["uri"]
                .as_str()
                .expect("file uri")
                .starts_with("data:image/png;base64,"),
            "{}",
            files[0]
        );
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn clear_starts_a_new_session_and_keeps_the_old_one() {
    let mut config = FakeConfig::long(1);
    config.models = vec![serde_json::json!({
        "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Sonnet",
        "type": "chat", "enabled": true
    })];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .load_catalogs(server, location.clone())
        .await
        .expect("load the fixture catalogs");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if service.snapshot(server).is_some_and(|snapshot| {
                snapshot
                    .catalog_for_location(&location)
                    .and_then(|catalog| catalog.models.loaded())
                    .is_some()
            }) {
                break;
            }
            updates.recv().await.expect("catalog update");
        }
    })
    .await
    .expect("the model catalog loads");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the source conversation");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/clear").await;
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("clear settles")
    {
        app.complete(&mut service, done.expect("clear effect"))
            .await;
    }
    // The landing waits for the refreshed listing, like a fork's.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.session.as_ref() != Some(&session) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the new session lands");
    let opened = app
        .conversation
        .session
        .clone()
        .expect("a session stays open");
    assert_ne!(opened, session, "clear opens a new session");
    assert!(
        opened.session().as_str().starts_with("ses_created_"),
        "the opened session is the one the server created: {opened}"
    );
    // The old transcript is untouched and still listed: reachable, not deleted.
    let snapshot = service.snapshot(server).expect("server snapshot");
    assert!(
        snapshot
            .sessions
            .iter()
            .any(|summary| summary.key == session),
        "the previous session stays in the listing"
    );
    // The model is the one setting the create contract can carry, and the
    // fake records what was requested.
    let state = fake.state();
    let state = state.lock().await;
    let created_id = serde_json::json!(opened.session().as_str());
    let created = state
        .config
        .sessions
        .iter()
        .find(|item| item["id"] == created_id)
        .expect("the created session is recorded");
    assert_eq!(
        created["model"]["id"],
        serde_json::json!("claude-sonnet"),
        "the source session's model is copied"
    );
}

#[tokio::test]
async fn reconnect_replaces_the_connection_under_the_same_identity() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let before = service.snapshot(server).expect("snapshot").epoch;
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/reconnect").await;
    while let Some(done) = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("reconnect settles")
    {
        app.complete(&mut service, done.expect("reconnect effect"))
            .await;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if service.snapshot(server).is_some_and(|snapshot| {
                snapshot.epoch != before && snapshot.status == runtime::ConnectionStatus::Ready
            }) {
                break;
            }
            updates.recv().await.expect("reconnect update");
        }
    })
    .await
    .expect("the connection is replaced and ready again");
    assert_eq!(
        app.conversation.session,
        Some(session),
        "reconnect keeps the open session"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn reload_reaches_the_server_and_reports_the_success() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let before = service.snapshot(server).expect("snapshot").epoch;
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/reload").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.location_reloads, 1, "the reload reached the server");
    }
    assert_eq!(app.notice.text, "Service reloaded");
    assert_eq!(
        service.snapshot(server).expect("snapshot").epoch,
        before,
        "a reload reconciles; it does not replace the connection"
    );
    assert_eq!(
        app.conversation.session,
        Some(session),
        "the open conversation stays"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_refused_restart_shows_the_external_server_reason() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/restart").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    assert_eq!(
        app.notice.text,
        "Service not restarted · this backend is not owned by this client; restart it where it was started"
    );
    assert_eq!(
        app.conversation.session,
        Some(session),
        "a refused restart leaves the conversation open"
    );
    service.shutdown().await.expect("shut down fixture client");
}

/// The session id the fake Amaretto daemon scripts; the profile-service
/// tests use the same id.
#[cfg(unix)]
const AMARETTO_SID: &str = "ses_amaretto";

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_on_an_unsupported_backend_shows_its_reason() {
    let directory = tempfile::tempdir().expect("isolated Amaretto directory");
    let mut meta = session_meta(AMARETTO_SID);
    meta.cwd = directory
        .path()
        .to_str()
        .expect("temporary path is text")
        .to_owned();
    let scenario = Scenario::default().with_session(SessionScenario::new(meta));
    let daemon = FakeDaemon::start(scenario).await.expect("bind fake daemon");
    let store =
        storage_redb::Store::open(&directory.path().join("profiles.redb")).expect("profile store");
    let server = add_amaretto_profile(&store, daemon.socket_path(), directory.path())
        .expect("saved Amaretto profile");
    let connector = amaretto_connector(&store, server)
        .expect("read the Amaretto connector")
        .expect("the saved profile has a connector");
    let session = SessionKey::new(
        server,
        SessionId::try_new(AMARETTO_SID).expect("fixture ID"),
    );
    let mut service = ClientService::try_new(
        directory.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    service
        .register_connector(
            server,
            connector,
            Some(session.clone()),
            client_core::ServerLocality::Local,
        )
        .expect("register the Amaretto profile");
    service
        .ready_snapshot(server)
        .await
        .expect("the Amaretto profile becomes ready");
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.composer.drafts.insert(
        session.clone(),
        Draft {
            editor: Editor::with_text("/reload".to_owned()),
            ..Draft::default()
        },
    );
    let mut effects = Effects::new();
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("submit the local command");
    drain_effects(&mut app, &mut service, &mut effects).await;
    assert!(
        app.notice
            .text
            .contains("does not offer a configuration reload"),
        "{}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn delete_asks_once_naming_the_session_then_deletes_it() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/delete").await;
    assert!(
        app.notice.text.contains("ses_long")
            && app.notice.text.contains("Sandcat long session")
            && app.notice.text.contains("again"),
        "the confirmation names the session and asks again: {:?}",
        app.notice.text
    );
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(
            state
                .config
                .sessions
                .iter()
                .any(|item| item["id"] == serde_json::json!("ses_long")),
            "nothing is deleted before the confirmation"
        );
    }
    submit_text(&mut app, &mut service, &mut effects, "/delete").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    let state = fake.state();
    let state = state.lock().await;
    assert!(
        !state
            .config
            .sessions
            .iter()
            .any(|item| item["id"] == serde_json::json!("ses_long")),
        "the confirmed delete reaches the server"
    );
    assert_eq!(app.notice.text, "Session deleted");
    assert_eq!(app.conversation.session, None);
    assert!(matches!(app.screen.route, Route::Overview));
}

#[tokio::test]
async fn archive_and_unarchive_dispatch_without_a_confirmation() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/archive").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        let archived = state
            .config
            .sessions
            .iter()
            .find(|item| item["id"] == serde_json::json!("ses_long"))
            .and_then(|item| item["time"].get("archived"));
        assert!(archived.is_some(), "the server recorded the archive");
    }
    assert_eq!(app.notice.text, "Session archived");
    submit_text(&mut app, &mut service, &mut effects, "/unarchive").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    let state = fake.state();
    let state = state.lock().await;
    let unarchived = state
        .config
        .sessions
        .iter()
        .find(|item| item["id"] == serde_json::json!("ses_long"))
        .and_then(|item| item["time"].get("archived"));
    assert!(unarchived.is_none(), "unarchive restores the session");
    assert_eq!(app.notice.text, "Session unarchived");
}

#[tokio::test]
async fn a_delete_confirmation_refuses_a_reconnected_target() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let before = service.snapshot(server).expect("snapshot").epoch;
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/delete").await;
    submit_text(&mut app, &mut service, &mut effects, "/reconnect").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if service.snapshot(server).is_some_and(|snapshot| {
                snapshot.epoch != before && snapshot.status == runtime::ConnectionStatus::Ready
            }) {
                break;
            }
            updates.recv().await.expect("reconnect update");
        }
    })
    .await
    .expect("the connection is replaced");
    app.edit(&mut service, |editor| {
        editor.set_text("/delete".to_owned());
        true
    });
    let result = app
        .submit(&mut service, &mut effects, Steering::Queue)
        .await;
    let error = result.expect_err("a confirmation from another connection is refused");
    assert!(
        error.to_string().contains("awaiting confirmation"),
        "the refusal names the stale target: {error}"
    );
    let state = fake.state();
    let state = state.lock().await;
    assert!(
        state
            .config
            .sessions
            .iter()
            .any(|item| item["id"] == serde_json::json!("ses_long")),
        "a stale confirmation deletes nothing"
    );
}
#[tokio::test]
#[ignore = "manual performance measurement on this machine"]
async fn measure_key_latency_with_storage() {
    let fake = FakeServer::start(FakeConfig::long(300))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open long conversation");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .is_some_and(|active| active.items.len() > 100)
            {
                break;
            }
            updates.recv().await.expect("long history update");
        }
    })
    .await
    .expect("long history loads");
    let location = LocationKey::try_new("/srv/long").expect("location");
    let mut effects = Effects::new();
    let mut samples = Vec::with_capacity(100);
    for _ in 0..100 {
        let started = std::time::Instant::now();
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        )
        .await
        .expect("benchmark key");
        samples.push(started.elapsed());
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        )
        .await
        .expect("benchmark reset key");
    }
    samples.sort_unstable();
    let at = |percent: usize| samples[samples.len() * percent / 100];
    let max = samples.last().copied().unwrap_or_default();
    println!(
        "margarita key latency with storage: p50={:?} p95={:?} max={:?}",
        at(50),
        at(95),
        max
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
#[ignore = "manual memory and operation-count measurement on this machine"]
async fn measure_session_switch_memory_and_operations() {
    let mut config = FakeConfig::long(60);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the long conversation");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .is_some_and(|active| active.items.len() >= 60)
            {
                break;
            }
            updates.recv().await.expect("long history update");
        }
    })
    .await
    .expect("long history loads");
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36))
        .expect("benchmark backend");
    let first_paint = std::time::Instant::now();
    terminal
        .draw(|frame| app.render(frame))
        .expect("first paint");
    let first_paint = first_paint.elapsed();
    let second = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("second session"),
    );
    let baseline = resident_bytes();
    let switches = 20;
    let started = std::time::Instant::now();
    for _ in 0..switches {
        app.open(&mut service, second.clone())
            .await
            .expect("open the second conversation");
        app.refresh(&mut service, server).await;
        terminal
            .draw(|frame| app.render(frame))
            .expect("second conversation frame");
        app.open(&mut service, session.clone())
            .await
            .expect("return to the long conversation");
        app.refresh(&mut service, server).await;
        terminal
            .draw(|frame| app.render(frame))
            .expect("long conversation frame");
    }
    let switch_elapsed = started.elapsed();
    let after = resident_bytes();
    let rows = app
        .conversation
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.active.as_ref())
        .map_or(0, |active| active.items.len());
    println!(
        "margarita session-switch fixture: {rows} rows, first paint {first_paint:?}, \
             {switches} round trips in {switch_elapsed:?}"
    );
    println!(
        "margarita session-switch counts: refreshes={} projections={} renders={}",
        app.activity.counters.refreshes,
        app.conversation.projections,
        app.activity.counters.renders
    );
    match (baseline, after) {
        (Some(before), Some(after)) => println!(
            "margarita session-switch resident bytes: before={before} after={after} delta={}",
            after.saturating_sub(before)
        ),
        _ => println!("margarita session-switch resident bytes: unavailable"),
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn modeled_initial_prompt_creates_one_session_and_sends_once() {
    let mut config = FakeConfig::long(1);
    config.models = vec![serde_json::json!({
        "modelID": "deepseek-4.1", "providerID": "opencode", "name": "DeepSeek",
        "type": "chat", "enabled": true, "variants": [{"id": "high"}]
    })];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.overview.project = Some((location.clone(), server));
    app.overview.focused = true;
    app.screen.route = Route::Overview;
    service
        .coordinator_mut()
        .select_server(server)
        .expect("select the launch server");
    app.refresh(&mut service, server).await;
    let model = harness_api::ModelRef {
        provider_id: "opencode".to_owned(),
        id: "deepseek-4.1".to_owned(),
        variant: Some("high".to_owned()),
    };
    app.catalog.new_choice.model = Some(model.clone());
    app.catalog.new_choice.model_source = super::NewModelSource::Cli;
    app.overview.edit(|editor| editor.insert("my prompt here"));
    let mut effects = Effects::new();
    app.drive_new_location(&service, &mut effects);
    let read = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("catalog read settles")
        .expect("catalog effect")
        .expect("catalog task");
    app.complete(&mut service, read).await;
    super::update::overview::overview_key(
        &mut app.overview,
        &mut app.conversation,
        &mut app.screen,
        &mut app.catalog,
        &mut app.dispatches,
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("request creation");
    let created = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("creation settles")
        .expect("creation effect")
        .expect("creation task");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .any(|summary| summary.key.session().as_str() != "ses_long")
            }) {
                break;
            }
            updates.recv().await.expect("created session update");
        }
    })
    .await
    .expect("created session publishes");
    app.complete(&mut service, created).await;
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "created session did not open: {:?}",
        app.notice
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            app.drain_effects(&mut service, &mut effects).await;
            if let Err(error) = app.send_new_prompt(&mut service, &mut effects).await {
                panic!("initial prompt: {error}");
            }
            if !effects.is_empty() {
                break;
            }
            updates.recv().await.expect("active conversation update");
        }
    })
    .await
    .expect("initial prompt dispatches");
    let prompt = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("prompt settles")
        .expect("prompt effect")
        .expect("prompt task");
    app.complete(&mut service, prompt).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.config.sessions.len(), 2, "exactly one new session");
        assert_eq!(
            state.config.sessions[0]["model"],
            serde_json::json!({
                "providerID": "opencode", "id": "deepseek-4.1", "variant": "high"
            })
        );
        assert_eq!(state.admitted_prompts.len(), 1, "exactly one prompt");
        assert_eq!(
            state.admitted_prompts[0]["payload"]["text"],
            "my prompt here"
        );
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn unknown_create_with_a_concurrent_creation_opens_none_and_keeps_the_draft() {
    let mut config = FakeConfig::long(1);
    config.drop_create_response = true;
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.overview.project = Some((location.clone(), server));
    app.overview.focused = true;
    app.screen.route = Route::Overview;
    app.refresh(&mut service, server).await;
    service
        .coordinator_mut()
        .select_server(server)
        .expect("select the launch server");
    app.overview.edit(|editor| editor.insert("my prompt here"));
    let mut effects = Effects::new();
    super::update::overview::overview_key(
        &mut app.overview,
        &mut app.conversation,
        &mut app.screen,
        &mut app.catalog,
        &mut app.dispatches,
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("request creation");
    let created = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("creation settles")
        .expect("creation effect")
        .expect("creation task");
    // Someone else creates a session at the same location while the
    // outcome is in flight: two candidates, neither provably ours.
    {
        let state = fake.state();
        let mut state = state.lock().await;
        let mut other = state.config.sessions[0].clone();
        other["id"] = serde_json::json!("ses_concurrent");
        other["title"] = serde_json::json!("someone else");
        state.config.sessions.insert(0, other);
    }
    fake.state()
            .emit(serde_json::json!({
                "id": "evt_concurrent",
                "created": 4_000_000_000_000.0,
                "type": "session.created",
                "data": {"sessionID": "ses_concurrent", "projectID": "prj_created", "location": {"directory": "/srv/long"}}
            }))
            .await
            .expect("emit concurrent creation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            let listed = service
                .snapshot(server)
                .map(|snapshot| {
                    snapshot
                        .sessions
                        .iter()
                        .filter(|s| s.key.session().as_str() != "ses_long")
                        .count()
                })
                .unwrap_or(0);
            if listed >= 2 {
                break;
            }
            updates.recv().await.expect("listing update");
        }
    })
    .await
    .expect("both new sessions publish");
    app.complete(&mut service, created).await;
    assert!(
        app.conversation.session.is_none(),
        "ambiguous candidates open nothing"
    );
    assert!(app.catalog.pending_unknown_create.is_none());
    assert!(matches!(app.screen.route, Route::Overview));
    assert_eq!(
        app.overview.editor.text(),
        "my prompt here",
        "the draft is kept"
    );
    assert!(
        app.notice.text.contains("none was opened"),
        "the reason is said: {}",
        app.notice.text
    );
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(
            state.admitted_prompts.is_empty(),
            "the prompt reaches no session"
        );
    }
    service.shutdown().await.expect("shut down fixture client");
}
#[tokio::test]
async fn ctrl_page_up_retries_a_failed_history_load_and_clears_the_error() {
    let mut config = FakeConfig::long(1);
    config.messages_failure = Some(500);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.session_history_error().is_some() {
                break;
            }
            updates.recv().await.expect("history failure update");
        }
    })
    .await
    .expect("the failed tail load retains its error");
    {
        let state = fake.state();
        let mut state = state.lock().await;
        state.config.messages_failure = None;
    }
    assert!(
        app.conversation.session_history_error().is_some(),
        "still failing before the retry key"
    );
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+page up");
    assert_eq!(effects.len(), 1, "the retry key dispatches");
    let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("retry settles")
        .expect("retry effect")
        .expect("retry task");
    app.complete(&mut service, done).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.session_history_error().is_none() {
                break;
            }
            updates.recv().await.expect("retry update");
        }
    })
    .await
    .expect("a successful tail retry clears the retained error");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn history_retry_without_a_resolvable_target_says_why() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let bogus = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_bogus").expect("fixture id"),
    );
    let mut app = App::new(None, None);
    app.screen.route = Route::Conversation;
    app.conversation.session = Some(bogus.clone());
    app.conversation.snapshot = service.snapshot(server);
    let snapshot = std::sync::Arc::make_mut(app.conversation.snapshot.as_mut().expect("snapshot"));
    let mut resources = snapshot.resources.to_vec();
    resources.push(runtime::SessionResource {
        running_jobs: None,
        key: bogus.clone(),
        binding: identity::BindingRevision::INITIAL,
        activity: runtime::SessionActivity::Idle,
        transcript: runtime::TranscriptState::Materialized,
        history_error: Some("tail failed".to_owned()),
        inbox: runtime::InboxState::Loaded,
        queued: None,
        pending_permissions: 0,
        pending_forms: 0,
        pending_reads: runtime::PendingReads::default(),
        unresolved_work: true,
        readiness: runtime::SessionReadiness::Ready,
    });
    snapshot.resources = std::sync::Arc::from(resources);
    assert!(app.conversation.session_history_error().is_some());
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL),
    )
    .await
    .expect("ctrl+page up");
    assert!(effects.is_empty(), "nothing dispatched without a target");
    assert!(
        app.notice.text.contains("History retry unavailable"),
        "the dead instruction is replaced by the reason: {}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}
#[tokio::test]
async fn unknown_candidates_exclude_baseline_and_route_sessions() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .coordinator_mut()
        .select_server(server)
        .expect("select the launch server");
    let prepared = service
        .coordinator_mut()
        .prepare_create_session(server, location.clone(), None, None)
        .expect("prepare a creation intent");
    let intent = prepared.navigation_intent().clone();
    let baseline = std::collections::BTreeSet::from([session.clone()]);
    let candidates = App::unknown_candidates(&baseline, &service, &intent, &location);
    assert!(
        candidates.is_empty(),
        "the only listed session is in the baseline: {candidates:?}"
    );
    let empty = std::collections::BTreeSet::new();
    let candidates = App::unknown_candidates(&empty, &service, &intent, &location);
    assert_eq!(
        candidates,
        vec![session.clone()],
        "outside the baseline the listed session is a candidate"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn unknown_create_lands_when_the_reconciled_listing_arrives() {
    let mut config = FakeConfig::long(1);
    config.drop_create_response = true;
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    // Hold session-list replies from here on: the reconcile the
    // runtime fires for the Unknown outcome cannot land until the
    // gate is released, which is the real ordering in production.
    let gate = MessageGate::default();
    {
        let state = fake.state();
        let mut state = state.lock().await;
        state.config.sessions_gate = Some(gate.clone());
    }
    let mut app = App::new(None, None);
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.overview.project = Some((location.clone(), server));
    app.overview.focused = true;
    app.screen.route = Route::Overview;
    app.refresh(&mut service, server).await;
    service
        .coordinator_mut()
        .select_server(server)
        .expect("select the launch server");
    app.overview.edit(|editor| editor.insert("my prompt here"));
    let mut effects = Effects::new();
    super::update::overview::overview_key(
        &mut app.overview,
        &mut app.conversation,
        &mut app.screen,
        &mut app.catalog,
        &mut app.dispatches,
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("request creation");
    let created = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("creation settles")
        .expect("creation effect")
        .expect("creation task");
    // The outcome is handled before the reconciled listing lands:
    // nothing is guessed yet, the outcome parks.
    app.complete(&mut service, created).await;
    assert!(!app.dispatches.creating());
    assert!(
        app.catalog.pending_unknown_create.is_some(),
        "an unreconciled Unknown parks instead of stranding or guessing"
    );
    assert!(
        app.conversation.session.is_none(),
        "nothing opened before the listing"
    );
    // The listing lands; refresh resolves the parked outcome.
    gate.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.session.is_some() {
                break;
            }
            updates.recv().await.expect("reconciled listing update");
        }
    })
    .await
    .expect("the parked outcome lands when the listing arrives");
    assert!(app.catalog.pending_unknown_create.is_none());
    let landed = app
        .conversation
        .session
        .clone()
        .expect("the created session opened");
    assert_ne!(
        landed.session().as_str(),
        "ses_long",
        "it opened the daemon-created session, not the baseline one"
    );
    assert!(matches!(app.screen.route, Route::Conversation));
    // Identity from a listing alone is not proof: the prompt was
    // kept in the draft, never staged into the candidate.
    assert_eq!(
        app.overview.editor.text(),
        "my prompt here",
        "the initial draft is kept, not sent"
    );
    assert!(
        app.notice.text.contains("kept, not sent"),
        "the reason is said out loud: {}",
        app.notice.text
    );
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty(), "no prompt was admitted");
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn delayed_new_catalogs_coalesce_and_keep_keys_responsive() {
    let gate = MessageGate::default();
    let mut config = FakeConfig::long(1);
    config
        .location_model_gates
        .insert("/srv/long".into(), gate.clone());
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.refresh(&mut service, server).await;
    let mut effects = Effects::new();
    app.drive_new_location(&service, &mut effects);
    app.drive_new_location(&service, &mut effects);
    assert_eq!(effects.len(), 1, "one in-flight read per target and epoch");

    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
    )
    .await
    .expect("keys are not blocked by the catalog read");
    assert_eq!(app.overview.editor.text(), "x");

    gate.release.add_permits(1);
    let read = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("catalog read settles")
        .expect("catalog effect")
        .expect("catalog task");
    app.complete(&mut service, read).await;
    assert!(
        app.catalog.new_snapshot.is_some(),
        "the target snapshot is retained"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn reentering_the_new_flow_retries_a_failed_catalog_slot() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.screen.route = Route::Overview;
    app.refresh(&mut service, server).await;
    let mut effects = Effects::new();
    app.drive_new_location(&service, &mut effects);
    assert_eq!(effects.len(), 1, "entering the flow reads once");
    let read = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("catalog read settles")
        .expect("catalog effect")
        .expect("catalog task");
    app.complete(&mut service, read).await;
    // The runtime slot for this location reports Failed: the state a
    // failed models read leaves behind. The next drive inherits it in
    // the snapshot it holds before syncing a fresh one.
    let fail_slot = |app: &mut App| {
        let snapshot =
            std::sync::Arc::make_mut(app.catalog.new_snapshot.as_mut().expect("new snapshot"));
        let mut catalogs: Vec<runtime::LocationCatalog> = snapshot.location_catalogs.to_vec();
        let catalog = catalogs
            .iter_mut()
            .find(|catalog| catalog.location == location)
            .expect("location catalog");
        catalog.models.status = runtime::CatalogStatus::Failed {
            message: "models read failed".to_owned(),
        };
        snapshot.location_catalogs = std::sync::Arc::from(catalogs);
    };
    fail_slot(&mut app);
    // Staying in the flow keeps the dedupe: no retry every tick.
    app.drive_new_location(&service, &mut effects);
    assert!(effects.is_empty(), "no retry while staying in the flow");
    // Leaving and re-entering is the retry point.
    app.screen.fresh = false;
    app.screen.route = Route::Conversation;
    app.drive_new_location(&service, &mut effects);
    assert!(effects.is_empty(), "no read outside the flow");
    fail_slot(&mut app);
    app.screen.route = Route::Overview;
    app.drive_new_location(&service, &mut effects);
    assert_eq!(effects.len(), 1, "re-entering retries the failed slot");
    let retry = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("retry settles")
        .expect("retry effect")
        .expect("retry task");
    app.complete(&mut service, retry).await;
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn busy_send_queues_and_explicit_steer_steers_exactly_once() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_queue_busy", "created": 81.0,
            "type": "session.status",
            "data": {"sessionID": "ses_long", "status": {"type": "busy"}}
        }))
        .await
        .expect("emit busy status");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.session_activity() == Some(&SessionActivity::Busy) {
                break;
            }
            updates.recv().await.expect("busy update");
        }
    })
    .await
    .expect("busy state publishes");

    let mut effects = Effects::new();
    app.edit(&mut service, |editor| {
        editor.set_text("queued while busy".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("queue busy prompt");
    let queued = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("queue settles")
        .expect("queue effect")
        .expect("queue task");
    app.complete(&mut service, queued).await;

    app.edit(&mut service, |editor| {
        editor.set_text("steer into the turn".to_owned());
        true
    });
    assert_eq!(
        app.action(true),
        client_core::ComposerAction::Steer,
        "a busy session with the steer modifier must steer"
    );
    app.submit(&mut service, &mut effects, Steering::Steer)
        .await
        .expect("steer prompt");
    let steered = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("steer settles")
        .expect("steer effect")
        .expect("steer task");
    app.complete(&mut service, steered).await;

    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.admitted_prompts.len(), 2, "each action sends once");
        assert_eq!(state.admitted_prompts[0]["delivery"], "queue");
        assert_eq!(state.admitted_prompts[1]["delivery"], "steer");
        assert_eq!(
            state.admitted_prompts[0]["payload"]["text"],
            "queued while busy"
        );
        assert_eq!(
            state.admitted_prompts[1]["payload"]["text"],
            "steer into the turn"
        );
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn local_history_plan_and_rewind_use_bounded_views_without_prompt_admission() {
    let fake = FakeServer::start(FakeConfig::long(2))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .is_some_and(|active| !active.items.is_empty())
            {
                break;
            }
            updates.recv().await.expect("detail update");
        }
    })
    .await
    .expect("loaded history");
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_rewind_idle", "created": 80.0,
            "type": "session.status",
            "data": {"sessionID": "ses_long", "status": {"type": "idle"}}
        }))
        .await
        .expect("emit idle status");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.session_activity() == Some(&SessionActivity::Idle) {
                break;
            }
            updates.recv().await.expect("idle update");
        }
    })
    .await
    .expect("idle state publishes");

    let mut effects = Effects::new();
    app.edit(&mut service, |editor| {
        editor.set_text("/history".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("open history");
    assert!(matches!(app.screen.route, Route::History(_)));
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    app.key(&mut service, &mut effects, server, &location, escape)
        .await
        .expect("close history");
    assert!(matches!(app.screen.route, Route::Conversation));

    app.edit(&mut service, |editor| {
        editor.set_text("/plan".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("read plan");
    let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("plan read settles")
        .expect("plan effect")
        .expect("plan task");
    app.complete(&mut service, done).await;
    assert!(matches!(app.screen.route, Route::Plan(_)));
    app.key(&mut service, &mut effects, server, &location, escape)
        .await
        .expect("close plan");

    app.edit(&mut service, |editor| {
        editor.set_text("/rewind".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("open rewind");
    assert!(matches!(app.screen.route, Route::Rewind(_)));
    let preview = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("preview settles")
        .expect("preview effect")
        .expect("preview task");
    app.complete(&mut service, preview).await;
    let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
    app.key(&mut service, &mut effects, server, &location, key('s'))
        .await
        .expect("stage rewind");
    let stage = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("stage settles")
        .expect("stage effect")
        .expect("stage task");
    app.complete(&mut service, stage).await;
    let staged = match &app.screen.route {
        Route::Rewind(view) => view.staged().cloned(),
        _ => None,
    };
    let steps = fake.state().lock().await.config.revert_steps.clone();
    assert!(
        staged.is_some(),
        "the stage must be confirmed; steps: {steps:?}, notice: {:?}",
        app.notice
    );
    app.key(&mut service, &mut effects, server, &location, key('c'))
        .await
        .expect("commit rewind");
    let commit = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("commit settles")
        .expect("commit effect")
        .expect("commit task");
    app.complete(&mut service, commit).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.config.revert_steps, ["stage", "commit"]);
        assert!(state.admitted_prompts.is_empty());
    }
    service.shutdown().await.expect("shut down fixture client");
}

/// Opens the long fixture conversation and waits until its history
/// is loaded and the session reports idle.
async fn open_loaded_idle(
    fake: &FakeServer,
    app: &mut App,
    service: &mut ClientService,
    server: ServerId,
) {
    let mut updates = service.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.active.as_ref())
                .is_some_and(|active| !active.items.is_empty())
            {
                break;
            }
            updates.recv().await.expect("detail update");
        }
    })
    .await
    .expect("loaded history");
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_rewind_idle", "created": 80.0,
            "type": "session.status",
            "data": {"sessionID": "ses_long", "status": {"type": "idle"}}
        }))
        .await
        .expect("emit idle status");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(service, server).await;
            if app.session_activity() == Some(&SessionActivity::Idle) {
                break;
            }
            updates.recv().await.expect("idle update");
        }
    })
    .await
    .expect("idle state publishes");
}

/// Drains every pending fixture effect into the app under test.
async fn drain_effects(app: &mut App, service: &mut ClientService, effects: &mut Effects) {
    while !effects.is_empty() {
        match tokio::time::timeout(Duration::from_secs(5), effects.join_next()).await {
            Ok(Some(done)) => app.complete(service, done.expect("effect task")).await,
            Ok(None) => break,
            Err(_) => panic!("effects drained within timeout"),
        }
    }
    assert!(effects.is_empty(), "all effects drained");
}

#[tokio::test]
async fn conversation_only_is_not_offered_on_a_staged_files_harness() {
    let fake = FakeServer::start(FakeConfig::long(2))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;
    let sessions_before = fake.state().lock().await.config.sessions.len();

    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/rewind").await;
    assert!(matches!(app.screen.route, Route::Rewind(_)));
    drain_effects(&mut app, &mut service, &mut effects).await;
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
    app.key(&mut service, &mut effects, server, &location, key('o'))
        .await
        .expect("toggle conversation-only scope");
    drain_effects(&mut app, &mut service, &mut effects).await;
    let (conversation_only, offered) = match &app.screen.route {
        Route::Rewind(view) => (view.conversation_only(), view.conversation_only_offered()),
        _ => (false, true),
    };
    assert!(
        !conversation_only,
        "the o key cannot select a scope this harness cannot honor"
    );
    assert!(
        !offered,
        "conversation-only is not offered on a staged-files harness"
    );
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(
            state.config.revert_steps.is_empty(),
            "the refused stage never reached the backend"
        );
        assert_eq!(
            state.config.sessions.len(),
            sessions_before,
            "nothing was forked"
        );
        assert!(state.admitted_prompts.is_empty());
    }
    assert_eq!(
        app.conversation.session.as_ref(),
        Some(&session),
        "the source session stays visible after the refusal"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn conflict_then_force_retry_is_refused_on_a_staged_files_harness() {
    let fake = FakeServer::start(FakeConfig::long(2))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;

    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/rewind").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
    app.key(&mut service, &mut effects, server, &location, key('s'))
        .await
        .expect("stage rewind");
    drain_effects(&mut app, &mut service, &mut effects).await;
    let _first_boundary = match &app.screen.route {
        Route::Rewind(view) => view.staged().cloned(),
        _ => None,
    }
    .expect("the stage is confirmed before the commit guard check");

    // While the commit is in flight, a second commit key does not
    // dispatch again.
    app.key(&mut service, &mut effects, server, &location, key('c'))
        .await
        .expect("commit rewind");
    app.key(&mut service, &mut effects, server, &location, key('c'))
        .await
        .expect("second commit key while pending");
    assert_eq!(
        effects.len(),
        1,
        "only the in-flight commit is pending; the guard held the second key"
    );
    drain_effects(&mut app, &mut service, &mut effects).await;

    // Stage again for the conflict leg.
    app.key(&mut service, &mut effects, server, &location, key('s'))
        .await
        .expect("stage rewind again");
    drain_effects(&mut app, &mut service, &mut effects).await;
    let boundary = match &app.screen.route {
        Route::Rewind(view) => view.staged().cloned(),
        _ => None,
    }
    .expect("the second stage is confirmed");
    // The commit stops on changed files; the refusal names them
    // typed on the outcome and in the backend message.
    let backend_error = harness_api::BackendError::rewind_conflict(vec![
        "src/a.rs".to_owned(),
        "src/b.rs".to_owned(),
    ]);
    let mut outcome = runtime::RevertOutcome::new(runtime::CommandOutcome::Rejected {
        reason: backend_error.message.clone(),
    });
    outcome.conflicts = backend_error.conflicts.clone();
    app.complete(
        &mut service,
        Completion::Revert {
            session: session.clone(),
            step: super::RevertStep::Commit(boundary),
            result: client_core::OperationOutcome::new(
                client_core::OperationId::new(41),
                client_core::OperationKind::Revert,
                Some(session.clone()),
                Ok(outcome),
            ),
        },
    )
    .await;
    let conflict = match &app.screen.route {
        Route::Rewind(view) => view.conflict().map(<[String]>::to_vec),
        _ => None,
    };
    assert_eq!(
        conflict,
        Some(vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()]),
        "the typed blocking files are kept for the retry"
    );
    app.key(&mut service, &mut effects, server, &location, key('f'))
        .await
        .expect("retry the commit with force");
    drain_effects(&mut app, &mut service, &mut effects).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(
            state.config.revert_steps,
            ["stage", "commit", "stage"],
            "the force retry is refused locally on a staged-files harness"
        );
        assert!(state.admitted_prompts.is_empty());
    }
    let conflict = match &app.screen.route {
        Route::Rewind(view) => view.conflict().map(<[String]>::to_vec),
        _ => None,
    };
    assert_eq!(
        conflict,
        Some(vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()]),
        "the refusal keeps the typed blocking files for a later retry"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn conflict_parser_reads_the_real_backend_message_shape() {
    let error = harness_api::BackendError::rewind_conflict(vec![
        "src/a.rs".to_owned(),
        "src/b.rs".to_owned(),
    ]);
    assert_eq!(
        super::operations::rewind_conflict_files(&error.message),
        Some(error.conflicts.clone()),
        "the display fallback parses the names the backend message carries"
    );
    assert_eq!(
        super::operations::rewind_conflict_files("rewind is unavailable"),
        None
    );
}

#[tokio::test]
async fn undo_and_redo_require_the_file_undo_capability() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;

    let mut effects = Effects::new();
    // Malformed arguments are screened before dispatch: nothing
    // reaches the server for either command.
    submit_text(&mut app, &mut service, &mut effects, "/undo soon").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    assert!(
        app.notice.text.contains("Usage: /undo"),
        "malformed undo is refused with usage: {:?}",
        app.notice.text
    );
    submit_text(&mut app, &mut service, &mut effects, "/redo now").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    assert!(
        app.notice.text.contains("Usage: /redo"),
        "redo with arguments is refused with usage: {:?}",
        app.notice.text
    );
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(
            state.command_runs.is_empty(),
            "malformed undo/redo dispatched nothing: {:?}",
            state.command_runs
        );
    }
    submit_text(&mut app, &mut service, &mut effects, "/undo 2").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    assert!(
        app.notice.text.contains("File undo is not available"),
        "a harness without file undo gets its reason: {:?}",
        app.notice.text
    );
    submit_text(&mut app, &mut service, &mut effects, "/redo").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    assert!(
        app.notice.text.contains("File undo is not available"),
        "redo is gated the same way: {:?}",
        app.notice.text
    );
    let state = fake.state();
    let state = state.lock().await;
    assert!(state.admitted_prompts.is_empty());
    let names: Vec<&str> = state
        .command_runs
        .iter()
        .filter_map(|run| run["name"].as_str())
        .collect();
    assert!(
        names.is_empty(),
        "without the capability nothing runs the unverified named command: {names:?}"
    );
    drop(state);
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn esc_esc_opens_rewind_when_idle_but_not_when_busy() {
    let fake = FakeServer::start(FakeConfig::long(2))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let mut effects = Effects::new();

    // Idle, empty draft: the second Esc opens the rewind picker.
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("first esc arms");
    assert!(matches!(app.screen.route, Route::Conversation));
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("second esc opens rewind");
    assert!(
        matches!(app.screen.route, Route::Rewind(_)),
        "Esc Esc while idle opens the rewind picker"
    );
    drain_effects(&mut app, &mut service, &mut effects).await;
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("close rewind");
    assert!(matches!(app.screen.route, Route::Conversation));

    // Busy: Esc interrupts instead, and Esc Esc opens nothing.
    let mut updates = service.subscribe();
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_rewind_busy", "created": 90.0,
            "type": "session.status",
            "data": {"sessionID": "ses_long", "status": {"type": "busy"}}
        }))
        .await
        .expect("emit busy status");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .session_activity()
                .is_some_and(SessionActivity::is_working)
            {
                break;
            }
            updates.recv().await.expect("busy update");
        }
    })
    .await
    .expect("busy state publishes");
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("first esc interrupts");
    app.key(&mut service, &mut effects, server, &location, esc)
        .await
        .expect("second esc interrupts again");
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "Esc Esc while busy never opens the rewind picker"
    );
    drain_effects(&mut app, &mut service, &mut effects).await;
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn revert_requires_the_history_only_operation() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session)
        .await
        .expect("open fixture conversation");
    app.refresh(&mut service, server).await;
    let mut snapshot = (**app.conversation.snapshot.as_ref().expect("snapshot")).clone();
    snapshot.capabilities = runtime::Capabilities::default();
    app.conversation.snapshot = Some(Arc::new(snapshot));
    let mut effects = Effects::new();
    app.edit(&mut service, |editor| {
        editor.set_text("/revert".to_owned());
        true
    });
    // A harness with neither history-only removal nor staged rewind refuses.
    let error = app
        .submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect_err("history removal is refused");
    assert_eq!(
        error.to_string(),
        "/revert is not available on this server."
    );
    assert!(effects.is_empty(), "refusal dispatches nothing");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn criteria_and_plan_are_saved_on_this_device_only() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let _updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.refresh(&mut service, server).await;
    let mut effects = Effects::new();
    app.edit(&mut service, |editor| {
        editor.set_text("/criteria the build is green; tests pass".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("save criteria");
    let saved = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("criteria save settles")
        .expect("criteria effect")
        .expect("criteria task");
    app.complete(&mut service, saved).await;
    assert!(
        app.notice.text.contains("Criteria saved"),
        "{}",
        app.notice.text
    );
    let record = service
        .storage()
        .read_plan(server, session.session().clone())
        .await
        .expect("read stored plan")
        .expect("criteria document");
    assert!(record.body.contains("the build is green"));
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty());
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn changed_initial_draft_never_sends_automatically() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let ready = service
        .ready_snapshot(session.server())
        .await
        .expect("fake session ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    app.stage_initial_prompt(
        &mut service,
        session.clone(),
        ready.epoch,
        "captured prompt".to_owned(),
        super::operations::Interpretation::Literal,
    )
    .await
    .expect("stage initial prompt");
    app.edit(&mut service, |editor| {
        editor.set_text("newer draft".to_owned());
        true
    });
    let mut effects = Effects::new();
    let error = app
        .send_new_prompt(&mut service, &mut effects)
        .await
        .expect_err("a newer draft cancels the handoff");
    assert!(error.to_string().contains("composer changed"));
    assert!(effects.is_empty());
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "newer draft"
    );
    assert!(fake.state().lock().await.admitted_prompts.is_empty());
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn new_session_reads_follow_the_selected_host_and_restore_its_draft() {
    let first = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("first fake OpenCode");
    let second = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("second fake OpenCode");
    let (_state, mut service, primary) = connect_fake(&first);
    let remote = ServerId::new();
    service
        .register_server(
            remote,
            ServerEndpoint::parse(&second.base_url(), TransportSecurity::AllowPlaintext)
                .expect("second fake endpoint"),
            None,
            None,
            client_core::ServerLocality::Remote,
        )
        .expect("attach second fake server");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(primary.server())
        .await
        .expect("primary ready");
    service.ready_snapshot(remote).await.expect("remote ready");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !service
            .snapshot(remote)
            .is_some_and(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
        {
            updates.recv().await.expect("registry snapshot");
        }
    })
    .await
    .expect("remote ready snapshot forwarded");
    let location = LocationKey::try_new("/srv/long").expect("same directory on both hosts");
    let mut app = App::new(None, None);
    app.catalog.home = Some((location.clone(), primary.server()));
    app.conversation.session = Some(primary.clone());
    app.conversation.snapshot = service.snapshot(primary.server());
    app.catalog
        .sync_new_location(&mut app.overview, &app.screen, &service);
    app.overview.edit(|editor| editor.insert("primary draft"));
    app.overview.project = Some((location, remote));
    let mut effects = Effects::new();
    app.drive_new_location(&service, &mut effects);
    app.drive_new_location(&service, &mut effects);
    assert_eq!(effects.len(), 1, "one read effect for the target epoch");
    assert_eq!(
        app.conversation
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.server),
        Some(primary.server())
    );
    assert_eq!(
        app.catalog
            .new_snapshot
            .as_ref()
            .map(|snapshot| snapshot.server),
        Some(remote)
    );
    assert!(app.overview.editor.text().is_empty());
    app.overview.edit(|editor| editor.insert("remote draft"));
    let remote_target = app.overview.project.take();
    app.catalog
        .sync_new_location(&mut app.overview, &app.screen, &service);
    assert_eq!(app.overview.editor.text(), "primary draft");
    let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("remote read settles")
        .expect("remote effect")
        .expect("remote effect succeeds");
    app.complete(&mut service, done).await;
    assert_eq!(app.overview.editor.text(), "primary draft");
    app.overview.project = remote_target;
    app.catalog
        .sync_new_location(&mut app.overview, &app.screen, &service);
    assert_eq!(app.overview.editor.text(), "remote draft");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn compaction_acknowledgement_reports_pending_and_blocks_duplicates() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let mut effects = Effects::new();
    app.edit(&mut service, |editor| {
        editor.set_text("/compact".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("request compaction");
    let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("compaction request settles")
        .expect("compaction effect")
        .expect("compaction effect succeeds");
    app.complete(&mut service, done).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.compaction == Some(runtime::CompactionPhase::Requested)
            }) {
                break;
            }
            updates.recv().await.expect("next fake snapshot");
        }
    })
    .await
    .expect("requested phase publishes");
    assert!(
        app.notice.text.contains("pending"),
        "request notice: {:?}",
        app.notice
    );
    app.edit(&mut service, |editor| {
        editor.set_text("/compact".to_owned());
        true
    });
    let duplicate = app
        .submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect_err("duplicate compaction is blocked");
    assert!(duplicate.to_string().contains("already"));
    assert!(effects.is_empty());
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("kept command draft")
            .editor
            .text(),
        "/compact"
    );
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.compact_requests, 1);
        assert!(state.admitted_prompts.is_empty());
    }
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_compaction_ended", "created": 8.0,
            "type": "session.compaction.ended",
            "data": {"sessionID": "ses_long", "reason": "manual", "text": "Fixture summary"}
        }))
        .await
        .expect("emit authoritative compaction completion");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.notice.text == "Context compacted" {
                break;
            }
            updates.recv().await.expect("next fake snapshot");
        }
    })
    .await
    .expect("confirmed completion notice");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("newer draft")
            .editor
            .text(),
        "/compact"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn compaction_lost_acknowledgement_preserves_newer_draft_and_never_retries() {
    let mut config = FakeConfig::long(1);
    config.drop_compact_response = true;
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut updates = service.subscribe();
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    fake.state()
        .emit(serde_json::json!({
            "id": "evt_compaction_fixture_busy", "created": 8.0,
            "type": "session.status",
            "data": {"sessionID": "ses_long", "status": {"type": "busy"}}
        }))
        .await
        .expect("emit busy status");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, session.server()).await;
            if app.session_activity() == Some(&SessionActivity::Busy) {
                break;
            }
            updates.recv().await.expect("next fake snapshot");
        }
    })
    .await
    .expect("busy state publishes before compaction");
    app.edit(&mut service, |editor| {
        editor.set_text("/compact".to_owned());
        true
    });
    let mut effects = Effects::new();
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("request compaction");
    app.edit(&mut service, |editor| {
        editor.set_text("newer draft".to_owned());
        true
    });
    let done = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("compaction request settles")
        .expect("compaction effect")
        .expect("compaction task succeeds");
    app.complete(&mut service, done).await;
    assert!(
        app.notice.text.contains("unknown"),
        "compaction notice: {:?}",
        app.notice
    );
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("newer draft")
            .editor
            .text(),
        "newer draft"
    );
    assert!(effects.is_empty());
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.compact_requests, 1);
        assert!(state.admitted_prompts.is_empty());
    }
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn ctrl_j_and_backslash_enter_insert_newlines() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    app.edit(&mut service, |editor| {
        editor.set_text("line one".to_owned());
        true
    });
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
    )
    .await
    .expect("Ctrl+J");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text(),
        "line one\n"
    );
    app.edit(&mut service, |editor| {
        editor.set_text("ends with slash\\".to_owned());
        true
    });
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("backslash Enter");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("draft")
            .editor
            .text(),
        "ends with slash\n",
        "the backslash is replaced by a newline, nothing submitted"
    );
    assert!(effects.is_empty(), "no prompt was submitted");
    assert!(
        fake.state().lock().await.admitted_prompts.is_empty(),
        "nothing reached the server"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn escape_closes_search_then_interrupts_the_busy_root_without_editing_draft() {
    let gate = MessageGate::default();
    let mut config = FakeConfig::long(1);
    config.interrupt_gate = Some(gate.clone());
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let snapshot = service
        .ready_snapshot(server)
        .await
        .expect("ready fake session");
    let mut snapshot = (*snapshot).clone();
    let summary = Arc::make_mut(&mut snapshot.sessions)
        .iter_mut()
        .find(|summary| summary.key == session)
        .expect("fixture session summary");
    summary.activity = SessionActivity::Busy;
    fake.state().lock().await.running = true;

    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app.screen.route = Route::Search(Editor::new());
    app.composer.drafts.insert(
        session.clone(),
        Draft {
            editor: Editor::with_text("keep my draft".to_owned()),
            ..Draft::default()
        },
    );
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let mut effects = Effects::new();
    let entered = gate.entered.notified();
    app.key(&mut service, &mut effects, server, &location, escape)
        .await
        .expect("close search");
    assert!(matches!(app.screen.route, Route::Conversation));
    assert!(effects.is_empty(), "closing search must not interrupt");

    app.key(&mut service, &mut effects, server, &location, escape)
        .await
        .expect("interrupt busy root");
    assert_eq!(effects.len(), 1, "Escape must issue one prepared interrupt");
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("interrupt reaches the fake server");
    gate.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("interrupt finishes")
        .expect("interrupt completion")
        .expect("interrupt task");
    assert_eq!(fake.state().lock().await.interrupted_sessions, ["ses_long"]);
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("original draft")
            .editor
            .text(),
        "keep my draft"
    );
    service
        .shutdown()
        .await
        .expect("shut down the fixture client");
}

#[tokio::test]
async fn native_goal_commands_use_prepared_operations_and_never_admit_a_prompt() {
    let mut config = FakeConfig::long(1);
    config.commands = vec![serde_json::json!({"name": "goal", "description": "Manage goal"})];
    config.goal_commands = true;
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .load_catalogs(server, location)
        .await
        .expect("request precise location catalog");
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                let open = snapshot
                    .active
                    .as_ref()
                    .is_some_and(|active| active.key == session);
                let listed = snapshot
                    .catalog_for(&session)
                    .is_some_and(|catalog| catalog.commands.loaded().is_some());
                if open && listed {
                    break snapshot;
                }
            }
            updates.recv().await.expect("next fake server snapshot");
        }
    })
    .await
    .expect("location catalog publishes");

    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(snapshot);
    app.screen.route = Route::Conversation;
    app.composer.drafts.insert(
        session.clone(),
        Draft {
            editor: Editor::with_text("/go".to_owned()),
            ..Draft::default()
        },
    );
    assert!(app
        .composer
        .completion_items(&app.conversation)
        .iter()
        .any(|item| item.label == "/goal"));
    let mut effects = Effects::new();

    // `/goal` alone reads the badge state and dispatches nothing.
    app.edit(&mut service, |editor| {
        editor.set_text("/goal".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("show the goal");
    assert!(effects.is_empty(), "showing a goal is not an operation");

    for argument in ["ship  it\n日本語", "pause", "resume", "clear"] {
        app.edit(&mut service, |editor| {
            editor.set_text(format!("/goal {argument}"));
            true
        });
        app.submit(&mut service, &mut effects, Steering::Queue)
            .await
            .expect("submit native goal action");
        let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
            .await
            .expect("goal action settles")
            .expect("one goal effect")
            .expect("goal task");
        app.complete(&mut service, completion).await;
    }
    {
        let state = fake.state();
        let state = state.lock().await;
        assert!(state.admitted_prompts.is_empty());
        assert_eq!(state.command_runs.len(), 4, "each action ran once");
        for command in &state.command_runs {
            assert_eq!(command["name"], "goal");
        }
        let texts: Vec<&str> = state
            .command_runs
            .iter()
            .map(|run| run["text"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(
            texts,
            ["\"ship  it\n日本語\"", "pause", "resume", "clear"],
            "each goal action carries its submitted argument verbatim"
        );
        assert!(
            !state.config.goals.contains_key("ses_long"),
            "clear removed the goal"
        );
    }
    service
        .shutdown()
        .await
        .expect("shut down the fixture client");
}

#[tokio::test]
async fn an_unsupported_native_goal_explains_itself_and_sends_nothing() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let snapshot = service
        .ready_snapshot(server)
        .await
        .expect("ready fake session");
    let mut snapshot = (*snapshot).clone();
    snapshot.capabilities = runtime::Capabilities::default();
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app.composer.drafts.insert(
        session,
        Draft {
            editor: Editor::with_text("/goal pause".to_owned()),
            ..Draft::default()
        },
    );
    let mut effects = Effects::new();
    let error = app
        .submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect_err("an unsupported goal is refused");
    assert!(
        error.to_string().contains("does not support"),
        "the reason is explicit: {error}"
    );
    assert!(effects.is_empty(), "nothing was dispatched");
    assert!(fake.state().lock().await.admitted_prompts.is_empty());
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn an_unsupported_agent_picker_explains_itself() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    let server = session.server();
    let snapshot = service
        .ready_snapshot(server)
        .await
        .expect("ready fake session");
    let mut snapshot = (*snapshot).clone();
    snapshot.capabilities = runtime::Capabilities::default();
    let mut app = App::new(None, None);
    app.conversation.session = Some(session);
    app.conversation.snapshot = Some(Arc::new(snapshot));
    let error = app
        .open_catalog(crate::catalog::CatalogKind::Agent)
        .expect_err("an unsupported picker is refused");
    assert!(
        error.to_string().contains("does not offer agent selection"),
        "{error}"
    );
    service.shutdown().await.expect("shut down fixture client");
}

/// An app over the fake server with every capability unsupported.
async fn app_without_capabilities(service: &ClientService, session: SessionKey) -> super::App {
    let snapshot = service
        .ready_snapshot(session.server())
        .await
        .expect("ready fake session");
    let mut snapshot = (*snapshot).clone();
    snapshot.capabilities = runtime::Capabilities::default();
    let mut app = super::App::new(None, None);
    app.conversation.session = Some(session);
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app
}

#[tokio::test]
async fn unsupported_queue_jobs_and_rewind_stay_hidden_with_a_reason() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut app = app_without_capabilities(&service, session.clone()).await;
    let mut effects = Effects::new();

    app.open_queue();
    assert!(
        !matches!(app.screen.route, Route::Queue),
        "no queue panel without the inbox feature"
    );
    assert!(
        app.notice.text.contains("Queue is not available"),
        "the queue refusal is one visible line: {}",
        app.notice.text
    );

    app.open_jobs(&service, &mut effects);
    assert!(
        !matches!(app.screen.route, Route::Jobs),
        "no jobs panel without the jobs feature"
    );
    assert!(
        app.notice.text.contains("Jobs are not available"),
        "the jobs refusal is one visible line: {}",
        app.notice.text
    );

    let staged = app.open_rewind(
        &mut service,
        &mut effects,
        crate::rewind::RewindMode::Staged,
    );
    assert!(
        staged
            .expect_err("staged rewind is refused")
            .to_string()
            .contains("rewind is unavailable"),
        "the rewind refusal names the missing feature"
    );
    assert!(!matches!(app.screen.route, Route::Rewind(_)));

    let removal = app.open_rewind(
        &mut service,
        &mut effects,
        crate::rewind::RewindMode::RemoveTurns,
    );
    assert!(
        removal.is_err(),
        "turn removal is refused with neither feature"
    );
    assert!(!matches!(app.screen.route, Route::Rewind(_)));
    assert!(effects.is_empty(), "a hidden panel dispatches nothing");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn wire_and_picker_follow_the_target_policy_not_the_visible_default() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut app = opened_fake_app(&mut service, session.clone()).await;
    let reported = super::operations::target_prompt_policy(&service, &session);
    assert_eq!(
        reported.mention_dialect,
        harness_api::MentionDialect::OpenCodeUri,
        "the fake OpenCode server reports the URI dialect: {reported:?}"
    );
    assert_eq!(
        reported.rewind_model,
        harness_api::RewindModel::StagedFiles,
        "the fake OpenCode server reports staged-files rewind: {reported:?}"
    );

    // The visible snapshot now reports the fail-closed default
    // policy, while the target session's server still reports
    // its OpenCode policy through the coordinator. Help reads
    // the visible snapshot; dispatch and the rewind picker read
    // the target session. This fixture runs no plain-text
    // harness: it pins that split.
    let mut plain: runtime::ServerSnapshot = (**app
        .conversation
        .snapshot
        .as_ref()
        .expect("visible snapshot"))
    .clone();
    plain.prompt_policy = harness_api::PromptPolicy::default();
    app.conversation.snapshot = Some(Arc::new(plain));
    assert_eq!(
        app.conversation.rewind_model(),
        harness_api::RewindModel::None,
        "the visible snapshot reports no rewind model"
    );
    let (commands, _) = super::overlay::help_unavailable(&app.conversation);
    assert!(
        commands.contains(&"rewind"),
        "staged rewind stays hidden without a staged model: {commands:?}"
    );
    assert!(
        !commands.contains(&"revert"),
        "turn removal follows history-revert support, not the rewind model: {commands:?}"
    );

    // The picker follows the target session's reported staged
    // model, so it opens even though the visible snapshot hid
    // the command in help.
    assert_eq!(
        super::operations::target_rewind_model(&service, &session),
        harness_api::RewindModel::StagedFiles,
        "the target harness reports staged-files rewind"
    );
    let mut effects = Effects::new();
    app.open_rewind(
        &mut service,
        &mut effects,
        crate::rewind::RewindMode::Staged,
    )
    .expect("the target policy opens staged rewind");
    assert!(matches!(app.screen.route, Route::Rewind(_)));
    let preview = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("preview settles")
        .expect("preview effect")
        .expect("preview task");
    app.complete(&mut service, preview).await;
    app.screen.close_overlay();

    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        "look at @src/main.rs please",
    )
    .await;
    let sent = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("prompt settles")
        .expect("prompt effect")
        .expect("prompt task");
    app.complete(&mut service, sent).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.admitted_prompts.len(), 1, "one prompt admitted");
        assert_eq!(
            state.admitted_prompts[0]["payload"]["text"], "look at @src/main.rs please",
            "the typed text reaches the harness"
        );
        let admitted = state.admitted_prompts[0].to_string();
        assert!(
                admitted.contains("file://"),
                "the target session's OpenCode dialect builds the URI even though the visible snapshot reports the default: {admitted}"
            );
    }

    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn target_policy_resolves_the_target_server_not_the_visible_snapshot() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let ready = service
        .ready_snapshot(session.server())
        .await
        .expect("first fake session");
    let mut visible: runtime::ServerSnapshot = ready.as_ref().clone();
    visible.prompt_policy = harness_api::PromptPolicy::default();
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.conversation.snapshot = Some(Arc::new(visible));
    assert_eq!(
        app.conversation.prompt_policy(),
        harness_api::PromptPolicy::default(),
        "the visible snapshot reports the default policy"
    );

    // A second fake server on the same service, carrying a
    // session on a different server than the visible one.
    let other_fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("second fake OpenCode");
    let other_server = ServerId::new();
    let other_session = SessionKey::new(
        other_server,
        SessionId::try_new("ses_long").expect("fixture ID"),
    );
    service
        .register_server(
            other_server,
            ServerEndpoint::parse(&other_fake.base_url(), TransportSecurity::AllowPlaintext)
                .expect("second fake endpoint"),
            None,
            Some(other_session.clone()),
            client_core::ServerLocality::Local,
        )
        .expect("register the second fake server");
    service
        .ready_snapshot(other_server)
        .await
        .expect("second fake session");

    let target = super::operations::target_prompt_policy(&service, &other_session);
    assert_eq!(
        target.mention_dialect,
        harness_api::MentionDialect::OpenCodeUri,
        "the target server's dialect wins over the visible default: {target:?}"
    );
    assert_eq!(
        target.rewind_model,
        harness_api::RewindModel::StagedFiles,
        "the target server's rewind model wins over the visible default: {target:?}"
    );

    // A target whose server was never registered fails closed.
    let unattached = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_long").expect("fixture ID"),
    );
    assert_eq!(
        super::operations::target_prompt_policy(&service, &unattached),
        harness_api::PromptPolicy::default(),
        "an unattached target reports the fail-closed default"
    );
    assert_eq!(
        super::operations::target_rewind_model(&service, &unattached),
        harness_api::RewindModel::None,
        "an unattached target reports no rewind model"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn supported_queue_and_jobs_panels_open() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    wait_until_usable(&mut app, &mut service, &mut updates, &session).await;

    app.open_queue();
    assert!(
        matches!(app.screen.route, Route::Queue),
        "the inbox feature keeps the queue panel: {:?}",
        app.notice
    );
    app.screen.close_overlay();

    app.open_jobs(&service, &mut Effects::new());
    assert!(
        matches!(app.screen.route, Route::Jobs),
        "the jobs feature keeps the jobs panel: {:?}",
        app.notice
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_bare_effort_on_a_model_without_variants_opens_no_picker() {
    let mut config = FakeConfig::long(1);
    config.models = vec![serde_json::json!({
        "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
        "type": "chat", "enabled": true, "variants": []
    })];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    wait_until_usable(&mut app, &mut service, &mut updates, &session).await;
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/effort").await;
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "no variant picker opens for a model with no variants"
    );
    assert!(
        app.notice.text.contains("no variants"),
        "the refusal is one visible line: {}",
        app.notice.text
    );
    assert!(effects.is_empty(), "nothing was dispatched");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn queue_shown_covers_the_local_authority_branch() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    let ready = service
        .ready_snapshot(session.server())
        .await
        .expect("ready fake session");
    let record: storage_redb::QueueRecord = serde_json::from_value(serde_json::json!({
        "revision": 3,
        "paused": null,
        "entries": [
            {"id": 1, "revision": 1, "state": "Queued",
             "text": "held", "files": []},
        ]
    }))
    .expect("queue record");
    let local = crate::queues::QueueProjection::local(&record, None);
    let server = crate::queues::QueueProjection::server(&[]);

    let mut unsupported = (*ready).clone();
    unsupported.capabilities = runtime::Capabilities::default();
    assert!(
        App::queue_shown(&unsupported, &local),
        "a published durable local queue stays visible with no inbox feature"
    );
    assert!(
        !App::queue_shown(&unsupported, &server),
        "the server projection stays hidden without the inbox feature"
    );
    assert!(
        App::queue_shown(&ready, &server),
        "the server projection shows under the inbox feature"
    );
    assert!(
        App::queue_shown(&ready, &local),
        "the local projection shows under the inbox feature too"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn turn_removal_opens_only_under_history_revert() {
    use runtime::Capability;

    use super::operations::remove_turns_refusal;

    assert_eq!(
        remove_turns_refusal(Capability::Ready),
        None,
        "a proven history-revert capability opens turn removal"
    );
    assert_eq!(
        remove_turns_refusal(Capability::Unproven),
        None,
        "an offered but unproven history revert still opens it"
    );
    assert_eq!(
        remove_turns_refusal(Capability::Unsupported),
        Some("/revert is not available on this server.")
    );
    assert_eq!(
        remove_turns_refusal(Capability::Offline),
        Some("/revert is not available on this server.")
    );
}

#[tokio::test]
async fn help_unavailable_names_the_hidden_surface() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    let hidden = app_without_capabilities(&service, session.clone()).await;
    let (commands, keys) = super::overlay::help_unavailable(&hidden.conversation);
    assert_eq!(
        commands,
        [
            "queue", "rewind", "revert", "compact", "fork", "rename", "diff", "agent", "model",
            "effort", "btw", "undo", "redo", "reload", "restart", "import", "skills", "usage"
        ],
        "{commands:?}"
    );
    assert_eq!(
        keys,
        [
            "F9",
            "F11",
            "Shift+Tab",
            "Alt+P",
            "F12",
            "Alt+E",
            "Shift+F12",
            "F4",
            "!<command>"
        ],
        "{keys:?}"
    );
    let rows = crate::help::rows(
        &[],
        &crate::help::Unavailable {
            commands: &commands,
            keys: &keys,
        },
    );
    assert!(
        rows.iter().any(|(label, description)| label == "!<command>"
            && description == "Unavailable on this harness"),
        "the shell row carries its reason instead of advertising: {rows:?}"
    );
    assert!(
        !rows.iter().any(|(label, description)| label == "!<command>"
            && description.contains("through OpenCode")),
        "no advertised shell row survives: {rows:?}"
    );

    let ready = service
        .ready_snapshot(session.server())
        .await
        .expect("ready fake session");
    let mut shown = App::new(None, None);
    shown.conversation.session = Some(session);
    shown.conversation.snapshot = Some(ready);
    let (commands, keys) = super::overlay::help_unavailable(&shown.conversation);
    assert_eq!(
        commands,
        ["undo", "redo", "restart"],
        "fake OpenCode lacks file undo and service restart: {commands:?}"
    );
    assert!(
        !keys.contains(&"F12"),
        "supported keys stay listed: {keys:?}"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn revert_opens_on_a_history_revert_harness_with_staged_rewind() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut app = opened_fake_app(&mut service, session).await;
    let mut effects = Effects::new();
    app.edit(&mut service, |editor| {
        editor.set_text("/revert".to_owned());
        true
    });
    app.submit(&mut service, &mut effects, Steering::Queue)
        .await
        .expect("history revert is accepted");
    assert!(
        matches!(app.screen.route, Route::Rewind(_)),
        "OpenCode advertises HistoryRevert even though it stages file rewinds"
    );
    assert!(effects.is_empty(), "opening the picker dispatches nothing");
    service.shutdown().await.expect("shut down fixture client");
}

/// The harness feature that makes a command refuse for a missing feature, or
/// `None` when the command has no such gate. Mirrors the dispatch handlers.
fn command_feature(name: &str) -> Option<harness_api::Feature> {
    use harness_api::Feature;
    match name {
        "compact" => Some(Feature::Compaction),
        "rewind" => Some(Feature::Rewind),
        "revert" => Some(Feature::HistoryRevert),
        "fork" => Some(Feature::Fork),
        "rename" | "archive" | "unarchive" | "delete" => Some(Feature::SessionEditing),
        "queue" => Some(Feature::Inbox),
        "agent" => Some(Feature::AgentSelection),
        "model" | "effort" => Some(Feature::ModelSelection),
        "diff" => Some(Feature::Diff),
        "btw" => Some(Feature::SideQuestions),
        "undo" | "redo" => Some(Feature::FileUndo),
        "reload" => Some(Feature::ServiceReload),
        "restart" => Some(Feature::ServiceRestart),
        "import" => Some(Feature::SessionImport),
        "skills" => Some(Feature::Skills),
        "status" | "criteria" | "plan" | "history" | "help" | "new" | "sessions" | "interrupt"
        | "steer" | "transcript" | "copy" | "export" | "attach" | "children" | "clear" | "info"
        | "mcp" | "parent" | "permissions" | "reconnect" => None,
        other => panic!("the catalogue test has no gate for /{other}"),
    }
}

fn catalogue_command_available(name: &str, snapshot: &runtime::ServerSnapshot) -> bool {
    let available =
        |feature: harness_api::Feature| snapshot.capabilities.state(feature).reason().is_none();
    if name == "usage" {
        return available(harness_api::Feature::UsageLimits)
            || available(harness_api::Feature::SessionStats);
    }
    let Some(feature) = command_feature(name) else {
        return true;
    };
    if !available(feature) {
        return false;
    }
    match name {
        "rewind" => client_core::RewindRoute::from_model(snapshot.prompt_policy.rewind_model)
            .uses_backend_stage(),
        "agent" => available(harness_api::Feature::Agents),
        "model" => available(harness_api::Feature::Models),
        _ => true,
    }
}

fn assert_catalogue_matches_help(
    harness_label: &str,
    snapshot: &runtime::ServerSnapshot,
    session: SessionKey,
) {
    let mut app = App::new(None, None);
    app.conversation.session = Some(session);
    app.conversation.snapshot = Some(Arc::new(snapshot.clone()));
    let (commands, keys) = super::overlay::help_unavailable(&app.conversation);
    let rows = crate::help::rows(
        &[],
        &crate::help::Unavailable {
            commands: &commands,
            keys: &keys,
        },
    );
    let listed: std::collections::BTreeMap<&str, &str> = rows
        .iter()
        .map(|(label, description)| (label.as_str(), description.as_str()))
        .collect();
    let names = client_core::LocalCommand::ALL
        .into_iter()
        .map(client_core::LocalCommand::name)
        .chain(
            crate::local_extension::CATALOG
                .iter()
                .map(|(name, _)| *name),
        );
    for name in names {
        let label = format!("/{name}");
        let description = listed
            .get(label.as_str())
            .unwrap_or_else(|| panic!("{label} is missing from the help rows"));
        let shown_available = *description != "Unavailable on this harness";
        assert_eq!(
            shown_available,
            catalogue_command_available(name, snapshot),
            "{label} availability on {harness_label}: {commands:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_catalogue_command_matches_its_handler_for_all_three_harnesses() {
    // OpenCode.
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_oc_state, oc_service, oc_session) = connect_fake(&fake);
    let oc_snapshot = oc_service
        .ready_snapshot(oc_session.server())
        .await
        .expect("OpenCode ready");
    assert_catalogue_matches_help("OpenCode", &oc_snapshot, oc_session.clone());
    oc_service
        .shutdown()
        .await
        .expect("shut down OpenCode client");

    // Amaretto.
    let directory = tempfile::tempdir().expect("isolated Amaretto directory");
    let mut meta = session_meta("ses_catalogue_amaretto");
    meta.cwd = directory
        .path()
        .to_str()
        .expect("temporary path is text")
        .to_owned();
    let daemon = FakeDaemon::start(Scenario::default().with_session(SessionScenario::new(meta)))
        .await
        .expect("bind fake daemon");
    let store =
        storage_redb::Store::open(&directory.path().join("profiles.redb")).expect("profile store");
    let am_server = profiles::add_amaretto_profile(&store, daemon.socket_path(), directory.path())
        .expect("saved Amaretto profile");
    let connector = profiles::amaretto_connector(&store, am_server)
        .expect("read Amaretto connector")
        .expect("Amaretto connector");
    let am_session = SessionKey::new(
        am_server,
        SessionId::try_new("ses_catalogue_amaretto").expect("fixture ID"),
    );
    let mut am_service = ClientService::try_new(
        directory.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    am_service
        .register_connector(
            am_server,
            connector,
            Some(am_session.clone()),
            client_core::ServerLocality::Local,
        )
        .expect("register Amaretto profile");
    let am_snapshot = am_service
        .ready_snapshot(am_server)
        .await
        .expect("Amaretto ready");
    assert_catalogue_matches_help("Amaretto", &am_snapshot, am_session);
    am_service
        .shutdown()
        .await
        .expect("shut down Amaretto client");
    drop(daemon);

    // Codex.
    let executable = std::env::current_exe().expect("test executable path");
    let target = executable
        .parent()
        .and_then(std::path::Path::parent)
        .expect("cargo target directory");
    let program = target.join(format!("fake-codex{}", std::env::consts::EXE_SUFFIX));
    assert!(
        program.is_file(),
        "fake-codex was not built at {}",
        program.display()
    );
    let cx_dir = tempfile::tempdir().expect("isolated Codex directory");
    let mut cx_service = ClientService::try_new(
        cx_dir.path().join("margarita.redb"),
        storage_redb::StorageConfig::default(),
        tokio::runtime::Handle::current(),
    )
    .expect("create Margarita service");
    let cx_server = ServerId::new();
    cx_service
        .register_connector(
            cx_server,
            Arc::new(backend_codex::CodexConnector(
                backend_codex::CodexSettings::new(program),
            )),
            None,
            client_core::ServerLocality::Local,
        )
        .expect("register Codex connector");
    let cx_snapshot = cx_service
        .ready_snapshot(cx_server)
        .await
        .expect("Codex ready");
    assert_catalogue_matches_help(
        "Codex",
        &cx_snapshot,
        SessionKey::new(
            cx_server,
            SessionId::try_new("ses_catalogue_codex").expect("fixture ID"),
        ),
    );
    cx_service.shutdown().await.expect("shut down Codex client");
}

/// Opens the fixture conversation on the fake server, whose
/// advertised capabilities the supported-state halves assert on.
async fn opened_fake_app(service: &mut ClientService, session: SessionKey) -> App {
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(service, session.clone())
        .await
        .expect("open fixture conversation");
    wait_until_usable(&mut app, service, &mut updates, &session).await;
    app
}

#[tokio::test]
async fn unsupported_diff_background_and_compaction_stay_hidden() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut hidden = app_without_capabilities(&service, session.clone()).await;
    let mut effects = Effects::new();

    let diff = hidden.request_changes(&service, &mut effects, None);
    assert!(
        diff.expect_err("unsupported diff is refused")
            .to_string()
            .contains("unavailable on this harness"),
        "the diff refusal names the missing feature"
    );
    assert!(!hidden.changes.open, "no changes panel opens");
    assert!(effects.is_empty(), "a hidden diff dispatches nothing");

    hidden
        .background_tools(&service, &mut effects)
        .expect("background refusal is a notice, not an error");
    assert!(
        hidden
            .notice
            .text
            .contains("Background tools are not available"),
        "the background refusal is one visible line: {}",
        hidden.notice.text
    );
    assert!(
        effects.is_empty(),
        "a hidden background request sends nothing"
    );

    let compaction = hidden.request_compaction(&mut service, &mut effects, &session, 0);
    assert!(
        compaction
            .expect_err("unsupported compaction is refused")
            .to_string()
            .contains("compaction is unavailable"),
        "the compaction refusal names the missing feature"
    );
    assert!(effects.is_empty(), "a hidden compaction dispatches nothing");

    let mut shown = opened_fake_app(&mut service, session.clone()).await;
    shown
        .request_changes(&service, &mut effects, None)
        .expect("the diff feature keeps the changes panel");
    assert!(shown.changes.open, "the changes panel opens when supported");
    assert!(!effects.is_empty(), "a supported diff dispatches its read");

    shown
        .background_tools(&service, &mut effects)
        .expect("supported background tools dispatch");
    shown
        .request_compaction(&mut service, &mut effects, &session, 0)
        .expect("the compaction feature keeps /compact working");
    assert!(
        shown.notice.text.contains("Requesting compaction"),
        "supported compaction announces itself: {}",
        shown.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn unsupported_fork_and_rename_stay_hidden() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut hidden = app_without_capabilities(&service, session.clone()).await;
    hidden.composer.drafts.insert(
        session.clone(),
        Draft {
            editor: Editor::with_text("/fork".to_owned()),
            ..Draft::default()
        },
    );
    let mut effects = Effects::new();
    let fork = hidden
        .submit(&mut service, &mut effects, Steering::Queue)
        .await;
    assert!(
        fork.expect_err("unsupported fork is refused")
            .to_string()
            .contains("fork is unavailable"),
        "the fork refusal names the missing feature"
    );
    assert!(effects.is_empty(), "a hidden fork dispatches nothing");

    hidden
        .composer
        .drafts
        .get_mut(&session)
        .expect("draft")
        .editor
        .set_text("/rename New title".to_owned());
    let rename = hidden
        .submit(&mut service, &mut effects, Steering::Queue)
        .await;
    assert!(
        rename
            .expect_err("unsupported rename is refused")
            .to_string()
            .contains("session editing is unavailable"),
        "the rename refusal names the missing feature"
    );
    assert!(effects.is_empty(), "a hidden rename dispatches nothing");

    let mut shown = opened_fake_app(&mut service, session.clone()).await;
    submit_text(&mut shown, &mut service, &mut effects, "/fork").await;
    assert!(
        !effects.is_empty(),
        "the fork feature keeps /fork dispatching"
    );
    submit_text(&mut shown, &mut service, &mut effects, "/rename New title").await;
    assert!(
        !effects.is_empty(),
        "session editing keeps /rename dispatching"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn unsupported_agent_and_model_cycling_stay_hidden() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut hidden = app_without_capabilities(&service, session.clone()).await;
    let mut effects = Effects::new();

    let agent = hidden.cycle_agent(&mut service, &mut effects, 1);
    assert!(
        agent
            .expect_err("unsupported agent cycling is refused")
            .to_string()
            .contains("does not offer agent selection"),
        "the agent cycle refusal names the missing feature"
    );
    assert!(
        effects.is_empty(),
        "a hidden agent cycle dispatches nothing"
    );

    hidden
        .cycle_effort(&mut service, 1)
        .expect("effort refusal is a notice, not an error");
    assert!(
        hidden
            .notice
            .text
            .contains("Model selection is not available"),
        "the effort cycle refusal is one visible line: {}",
        hidden.notice.text
    );
    hidden.open_effort().expect("effort refusal is a notice");
    assert!(
        hidden
            .notice
            .text
            .contains("Model selection is not available"),
        "the effort picker refusal is one visible line: {}",
        hidden.notice.text
    );
    assert!(
        !matches!(hidden.screen.route, Route::Catalog(_)),
        "no picker opens without model selection"
    );
    assert!(
        !hidden.composer.pending_models.contains_key(&session),
        "no model change is deferred"
    );

    let mut shown = opened_fake_app(&mut service, session.clone()).await;
    // Supported half: the gate must not refuse. On this fake the
    // agents catalog downstream of the gate has no next agent to
    // offer, so cycling fails with exactly that error and
    // dispatches nothing. Picker availability with a loaded
    // catalog is covered by the catalog popup tests.
    let agent_error = shown
        .cycle_agent(&mut service, &mut effects, 1)
        .expect_err("supported cycling reaches the downstream catalog");
    assert!(
            agent_error.to_string().contains("the next agent is unavailable"),
            "supported cycling passes the gate and fails only on the unavailable next agent: {agent_error}"
        );
    assert!(
        effects.is_empty(),
        "no agent switch is dispatched without a next agent"
    );
    shown.open_effort().expect("open the effort picker");
    assert!(
        !shown
            .notice
            .text
            .contains("Model selection is not available"),
        "the model feature keeps the effort surface: {}",
        shown.notice.text
    );
    shown
        .cycle_effort(&mut service, 1)
        .expect("supported effort cycling runs");
    assert!(
        !shown
            .notice
            .text
            .contains("Model selection is not available"),
        "supported cycling does not refuse: {}",
        shown.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn unsupported_requests_and_file_search_stay_hidden() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut hidden = app_without_capabilities(&service, session.clone()).await;
    hidden.open_requests();
    assert!(
        hidden.notice.text.contains("Requests are not available"),
        "the requests refusal is one visible line: {}",
        hidden.notice.text
    );
    assert!(
        !matches!(hidden.screen.route, Route::Requests),
        "no request inbox opens without interactions"
    );

    hidden.composer.drafts.insert(
        session.clone(),
        Draft {
            editor: Editor::with_text("see @sr".to_owned()),
            ..Draft::default()
        },
    );
    hidden.composer.mention_files = (
        "sr".to_owned(),
        String::new(),
        vec![harness_api::FsEntry {
            path: "src/main.rs".to_owned(),
            kind: "file".to_owned(),
        }],
    );
    let items = hidden.composer.completion_items(&hidden.conversation);
    assert!(
        !items.iter().any(|item| item.label.contains("src/main.rs")),
        "a hidden file search shows no file rows: {items:?}"
    );
    assert!(
        !items
            .iter()
            .any(|item| item.label.contains("Searching files")),
        "a hidden file search shows no searching row: {items:?}"
    );
    let mut effects = Effects::new();
    hidden.request_mention_files(&service, &mut effects);
    assert!(
        effects.is_empty(),
        "a hidden file search dispatches no lookup"
    );

    let mut shown = opened_fake_app(&mut service, session.clone()).await;
    shown.open_requests();
    assert_eq!(
        shown.notice.text, "No request is waiting for input.",
        "the interactions feature keeps the empty-inbox notice"
    );
    shown.edit(&mut service, |editor| {
        editor.set_text("see @sr".to_owned());
        true
    });
    shown.composer.mention_files = (
        "sr".to_owned(),
        String::new(),
        vec![harness_api::FsEntry {
            path: "src/main.rs".to_owned(),
            kind: "file".to_owned(),
        }],
    );
    let items = shown.composer.completion_items(&shown.conversation);
    assert!(
        items.iter().any(|item| item.label.contains("src/main.rs")),
        "the file search feature keeps file rows: {items:?}"
    );
    shown.request_mention_files(&service, &mut effects);
    assert!(
        !effects.is_empty(),
        "a supported file search dispatches its lookup"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn unsupported_usage_limits_explain_without_dispatching() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    let mut hidden = app_without_capabilities(&service, session.clone()).await;
    let mut effects = Effects::new();
    hidden
        .open_usage(&service, &mut effects)
        .expect("the usage panel still opens for local token figures");
    assert!(matches!(hidden.screen.route, Route::Usage));
    match hidden.usage_limits_now() {
        Some(Err(reason)) => assert!(
            reason.contains("does not support"),
            "the limits line names the missing feature: {reason}"
        ),
        other => panic!("expected the unavailable limits line, got {other:?}"),
    }
    assert!(
        effects.is_empty(),
        "a hidden limits read dispatches nothing"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn unsupported_new_session_catalogs_stay_hidden() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut hidden = app_without_capabilities(&service, session.clone()).await;
    let ready = service
        .ready_snapshot(server)
        .await
        .expect("ready fake session");
    let mut snapshot = (*ready).clone();
    snapshot.capabilities = runtime::Capabilities::default();
    hidden.catalog.new_snapshot = Some(Arc::new(snapshot));
    hidden.catalog.home = Some((location.clone(), server));

    let model = hidden.catalog.open_new_catalog(
        &mut hidden.screen,
        &hidden.overview,
        crate::catalog::CatalogKind::Model,
    );
    assert!(
        model
            .expect_err("an unsupported new-session model picker is refused")
            .to_string()
            .contains("does not offer model selection"),
        "the new-session refusal names the missing feature"
    );
    let agent = hidden.catalog.open_new_catalog(
        &mut hidden.screen,
        &hidden.overview,
        crate::catalog::CatalogKind::Agent,
    );
    assert!(
        agent
            .expect_err("an unsupported new-session agent picker is refused")
            .to_string()
            .contains("does not offer agent selection"),
        "the new-session refusal names the missing feature"
    );
    let cycle = hidden.catalog.cycle_new_agent(&hidden.overview, 1);
    assert!(
        cycle
            .expect_err("unsupported new-session agent cycling is refused")
            .to_string()
            .contains("does not offer agent selection"),
        "the new-session cycle refusal names the missing feature"
    );
    assert!(
        !matches!(hidden.screen.route, Route::Catalog(_)),
        "no new-session picker opens without its feature"
    );

    let mut shown = opened_fake_app(&mut service, session.clone()).await;
    shown.catalog.new_snapshot = shown.conversation.snapshot.clone();
    shown.catalog.home = Some((location, server));
    shown
        .catalog
        .open_new_catalog(
            &mut shown.screen,
            &shown.overview,
            crate::catalog::CatalogKind::Model,
        )
        .expect("the model feature keeps the new-session picker");
    assert!(
        matches!(shown.screen.route, Route::Catalog(_)),
        "the new-session model picker opens when supported"
    );
    service.shutdown().await.expect("shut down fixture client");
}

/// Opens the fixture conversation, then replaces the visible
/// snapshot capabilities with unsupported-all. The service keeps
/// the fake's own snapshot, which is exactly the split the queue
/// action gate must refuse on.
async fn open_app_without_visible_capabilities(
    service: &mut ClientService,
    session: SessionKey,
) -> App {
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(service, session.clone())
        .await
        .expect("open fixture conversation");
    wait_until_usable(&mut app, service, &mut updates, &session).await;
    let visible = app.conversation.snapshot.clone().expect("visible snapshot");
    let mut snapshot = (*visible).clone();
    snapshot.capabilities = runtime::Capabilities::default();
    app.conversation.snapshot = Some(Arc::new(snapshot));
    app
}

#[tokio::test]
async fn hidden_queue_refuses_keys_steer_and_recall() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let mut app = open_app_without_visible_capabilities(&mut service, session).await;
    let mut effects = Effects::new();

    app.screen.route = Route::Queue;
    app.queue_key(
        &mut service,
        &mut effects,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .expect("a hidden queue key is handled by refusal");
    assert!(
        matches!(app.screen.route, Route::Conversation),
        "the hidden queue panel closes on its first key"
    );
    assert!(
        app.notice.text.contains("Queue is not available"),
        "the queue-key refusal is one visible line: {}",
        app.notice.text
    );
    assert!(effects.is_empty(), "the hidden queue dispatches nothing");

    assert!(
        !app.steer_next_queued(&mut service, &mut effects)
            .expect("steer refusal is not an error"),
        "steer falls back when the queue is hidden"
    );
    assert!(
        !app.recall_newest_queued(&mut service, &mut effects)
            .expect("recall refusal is not an error"),
        "recall falls back to history when the queue is hidden"
    );
    assert!(effects.is_empty(), "steer and recall dispatch nothing");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn cycle_effort_refuses_a_model_without_variants() {
    let mut config = FakeConfig::long(1);
    config.models = vec![serde_json::json!({
        "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
        "type": "chat", "enabled": true, "variants": []
    })];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    wait_until_usable(&mut app, &mut service, &mut updates, &session).await;
    app.cycle_effort(&mut service, 1)
        .expect("effort cycling refusal is a notice, not an error");
    assert!(
        app.notice.text.contains("This model has no variants."),
        "the cycle refusal names the missing variants: {}",
        app.notice.text
    );
    assert!(
        !app.composer.pending_models.contains_key(&session),
        "no model change is deferred"
    );
    assert!(matches!(app.screen.route, Route::Conversation));
    service.shutdown().await.expect("shut down fixture client");
}

#[test]
fn the_throbber_holds_a_named_activity_through_short_gaps() {
    use margarita_ui::throbber::Activity;

    let mut app = super::App::new(None, None);
    assert_eq!(app.activity.steady_activity(None), None);
    // Naming a real activity is immediate.
    assert_eq!(
        app.activity.steady_activity(Some(Activity::Shell)),
        Some(Activity::Shell)
    );
    // The gap between two shell calls keeps the shell status.
    assert_eq!(app.activity.steady_activity(None), Some(Activity::Shell));
    assert_eq!(
        app.activity.steady_activity(Some(Activity::Read)),
        Some(Activity::Shell)
    );
    // After the hold it follows the agent again.
    if let Some(held) = app.activity.held.as_mut() {
        held.since -= super::activity::ACTIVITY_HOLD;
    }
    assert_eq!(
        app.activity.steady_activity(Some(Activity::Read)),
        Some(Activity::Read)
    );
}

#[tokio::test]
async fn model_default_pins_and_clears_the_confirmed_model() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let mut effects = Effects::new();
    let key = crate::model_defaults::key(
        crate::model_defaults::DefaultScope::Project,
        server,
        "/srv/long",
    );

    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        "/model default set project",
    )
    .await;
    assert!(
        app.notice.text.contains("Pinned"),
        "set notice: {:?}",
        app.notice
    );
    let stored = service
        .storage()
        .read_preference(key.clone())
        .await
        .expect("read stored pin");
    let pinned = crate::model_defaults::decode(stored.as_deref()).expect("stored pin");
    assert_eq!(
        pinned.model.expect("pinned model").id,
        "claude-sonnet",
        "the open session's confirmed model is pinned"
    );

    submit_text(&mut app, &mut service, &mut effects, "/model default show").await;
    assert!(
        app.notice.text.contains("project anthropic/claude-sonnet"),
        "show notice: {:?}",
        app.notice
    );

    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        "/model default clear project",
    )
    .await;
    assert!(
        app.notice.text.contains("Cleared"),
        "clear notice: {:?}",
        app.notice
    );
    let stored = service
        .storage()
        .read_preference(key)
        .await
        .expect("read cleared pin");
    assert!(
        crate::model_defaults::decode(stored.as_deref()).is_none(),
        "a clear is stored as a tombstone, not a missing write"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_bare_effort_opens_the_existing_picker_on_the_current_model() {
    let mut config = FakeConfig::long(1);
    config.models = vec![serde_json::json!({
        "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
        "type": "chat", "enabled": true, "variants": [{"id": "high"}, {"id": "low"}]
    })];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    wait_until_usable(&mut app, &mut service, &mut updates, &session).await;
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/effort").await;
    assert!(
        matches!(&app.screen.route, Route::Catalog(picker) if matches!(
            picker.scope(),
            crate::catalog::PickerScope::Session(key) if key == &session
        )),
        "a bare effort reuses the bounded model picker"
    );
    assert!(effects.is_empty());
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn confirmed_models_are_remembered_per_server() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, service, session) = connect_fake(&fake);
    let server = session.server();
    let app = App::new(None, Some(service.storage()));
    let first = harness_api::ModelRef {
        id: "claude-sonnet".to_owned(),
        provider_id: "anthropic".to_owned(),
        variant: Some("high".to_owned()),
    };
    let second = harness_api::ModelRef {
        id: "deepseek-4.1".to_owned(),
        provider_id: "opencode".to_owned(),
        variant: None,
    };
    app.remember_model(server, first.clone()).await;
    app.remember_model(server, second.clone()).await;
    let stored = service
        .storage()
        .read_preference(client_core::model_choice::RECENT_MODELS_KEY.to_owned())
        .await
        .expect("read recent models")
        .expect("recent models were written");
    let recents =
        client_core::model_choice::RecentModels::decode(&stored).expect("stored recent models");
    let available: Vec<_> = recents.for_server(server).cloned().collect();
    assert_eq!(available.first(), Some(&second), "newest choice is first");
    assert!(
        available.contains(&first),
        "the earlier choice is retained: {available:?}"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_project_pin_outranks_inheritance_and_the_server_default() {
    let mut config = FakeConfig::long(1);
    config.models = vec![
        serde_json::json!({
            "providerID": "anthropic", "modelID": "claude-sonnet",
            "name": "Claude Sonnet", "enabled": true,
            "variants": [{"id": "high"}, {"id": "low"}]
        }),
        serde_json::json!({
            "providerID": "opencode-go", "modelID": "deepseek-v4.1-flash",
            "name": "DeepSeek V4.1 Flash", "enabled": true, "variants": []
        }),
    ];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .load_catalogs(server, location.clone())
        .await
        .expect("load fixture catalogs");
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = service.snapshot(server).expect("server snapshot");
            if snapshot
                .catalog_for_location(&location)
                .and_then(|catalog| catalog.models.loaded())
                .is_some_and(|models| !models.is_empty())
            {
                break snapshot;
            }
            updates.recv().await.expect("next fake snapshot");
        }
    })
    .await
    .expect("the fixture model catalog is loaded");
    let mut app = App::new(None, Some(service.storage()));
    app.catalog.new_snapshot = Some(snapshot.clone());
    app.catalog.new_choice_target = Some((location.clone(), server));
    let inherited = harness_api::ModelRef {
        id: "claude-sonnet".to_owned(),
        provider_id: "anthropic".to_owned(),
        variant: Some("low".to_owned()),
    };
    app.catalog.new_choice.model = Some(inherited.clone());
    app.catalog.new_choice.model_source = super::NewModelSource::Inherited;
    app.catalog.new_choice.seeded = true;
    let pinned = harness_api::ModelRef {
        id: "claude-sonnet".to_owned(),
        provider_id: "anthropic".to_owned(),
        variant: Some("high".to_owned()),
    };
    let server_default = harness_api::ModelRef {
        id: "deepseek-v4.1-flash".to_owned(),
        provider_id: "opencode-go".to_owned(),
        variant: None,
    };
    let scope = super::NewLocationRead {
        server,
        location: location.clone(),
        epoch: snapshot.epoch,
    };
    let preference = |model: harness_api::ModelRef| client_core::SessionPreference {
        model: Some(model),
        agent: None,
    };
    app.complete(
        &mut service,
        super::Completion::NewLocationRead {
            scope: scope.clone(),
            result: Ok(super::NewLocationDefaults {
                server_default: Some(server_default.clone()),
                project_pin: Some(preference(pinned.clone())),
                application_pin: None,
            }),
        },
    )
    .await;
    assert_eq!(
        app.catalog.new_choice.model,
        Some(pinned),
        "the project pin outranks an inherited model"
    );
    assert_eq!(
        app.catalog.new_choice.model_source,
        super::NewModelSource::Pin
    );

    app.complete(
        &mut service,
        super::Completion::NewLocationRead {
            scope,
            result: Ok(super::NewLocationDefaults {
                server_default: Some(server_default.clone()),
                project_pin: None,
                application_pin: None,
            }),
        },
    )
    .await;
    assert_eq!(
        app.catalog.new_choice.model,
        Some(server_default),
        "a read with no pin falls back to the server default"
    );
    assert_eq!(
        app.catalog.new_choice.model_source,
        super::NewModelSource::ServerDefault
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn diff_turn_uses_the_newest_user_message_boundary() {
    let mut config = FakeConfig::long(4);
    let mut turn = config.sessions[0].clone();
    turn["id"] = serde_json::json!("ses_long");
    config.diffs.insert(
        "ses_long:msg_user_3".to_owned(),
        vec![serde_json::json!({
            "file": "turn-only.rs", "additions": 1, "deletions": 0,
            "patch": "--- a/turn-only.rs\n+++ b/turn-only.rs\n"
        })],
    );
    config.diffs.insert(
        "ses_long".to_owned(),
        vec![serde_json::json!({
            "file": "whole-session.rs", "additions": 1, "deletions": 0,
            "patch": "--- a/whole-session.rs\n+++ b/whole-session.rs\n"
        })],
    );
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.newest_user_message().is_some() {
                break;
            }
            updates.recv().await.expect("next fake snapshot");
        }
    })
    .await
    .expect("the newest user message loads");
    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/diff turn").await;
    let completion = tokio::time::timeout(Duration::from_secs(5), effects.join_next())
        .await
        .expect("diff request settles")
        .expect("diff effect")
        .expect("diff task");
    app.complete(&mut service, completion).await;
    assert!(app.changes.open);
    assert_eq!(
        app.changes
            .panel
            .files()
            .first()
            .map(|file| file.file.as_str()),
        Some("turn-only.rs"),
        "the request names the newest user message, not the whole session"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn diff_working_and_all_dispatch_as_server_commands() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;

    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/diff working").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    submit_text(&mut app, &mut service, &mut effects, "/diff all").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    submit_text(&mut app, &mut service, &mut effects, "/diff session").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    let state = fake.state();
    let state = state.lock().await;
    assert!(state.admitted_prompts.is_empty());
    let runs: Vec<(&str, &str)> = state
        .command_runs
        .iter()
        .filter_map(|run| {
            Some((
                run["name"].as_str()?,
                run["text"].as_str().unwrap_or_default(),
            ))
        })
        .collect();
    assert_eq!(
        runs,
        [("diff", "working"), ("diff", "all")],
        "working and all dispatch once each; the unknown scope runs nothing"
    );
    drop(state);
    assert!(
        app.notice.text.contains("/diff [turn|working|all]"),
        "the unknown scope shows the usage line: {}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn compact_with_arguments_dispatches_once_and_malformed_ones_do_not() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;

    let mut effects = Effects::new();
    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        "/compact --from 3 focus on the parser",
    )
    .await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    assert!(
        !app.dispatches.compaction_in_flight(&session),
        "a settled /compact with arguments clears the session's compaction guard"
    );
    submit_text(&mut app, &mut service, &mut effects, "/compact --to").await;
    drain_effects(&mut app, &mut service, &mut effects).await;
    let state = fake.state();
    let state = state.lock().await;
    assert!(state.admitted_prompts.is_empty());
    let runs: Vec<(&str, &str)> = state
        .command_runs
        .iter()
        .filter_map(|run| {
            Some((
                run["name"].as_str()?,
                run["text"].as_str().unwrap_or_default(),
            ))
        })
        .collect();
    assert_eq!(
        runs,
        [("compact", "--from 3 focus on the parser")],
        "the valid arguments dispatch once; the malformed bound runs nothing"
    );
    drop(state);
    assert!(
        app.notice.text.contains("/compact [--from <seq>]"),
        "the malformed bound shows the usage line: {}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn children_switches_to_the_only_child_and_parent_returns() {
    let mut config = FakeConfig::long(1);
    let mut child = config.sessions[0].clone();
    child["id"] = serde_json::json!("ses_kid");
    child["parentID"] = serde_json::json!("ses_long");
    child["title"] = serde_json::json!("Kid session");
    config.sessions.push(child);
    config.messages.insert("ses_kid".to_owned(), Vec::new());
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open the parent");
    let kid = SessionKey::new(
        server,
        SessionId::try_new("ses_kid").expect("child session"),
    );

    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/children").await;
    assert_eq!(
        app.conversation.session,
        Some(kid.clone()),
        "/children opens the only child"
    );
    assert!(
        app.conversation.parent.is_some(),
        "the parent is kept for the return"
    );
    submit_text(&mut app, &mut service, &mut effects, "/parent").await;
    assert_eq!(
        app.conversation.session,
        Some(session.clone()),
        "/parent returns"
    );
    submit_text(&mut app, &mut service, &mut effects, "/parent").await;
    assert!(
        app.notice.text.contains("no parent"),
        "a second /parent says so plainly: {}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn attach_by_unique_prefix_ambiguous_prefix_and_info() {
    let fake = FakeServer::start(FakeConfig::acceptance(1_700_000_000_000))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let parent = SessionKey::new(
        server,
        SessionId::try_new("ses_accept").expect("parent session"),
    );
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, parent.clone())
        .await
        .expect("open the parent");

    let mut effects = Effects::new();
    submit_text(&mut app, &mut service, &mut effects, "/info").await;
    for fact in [
        "ses_accept",
        "Fix the CI cache",
        "anthropic/claude-sonnet",
        "build",
        "/home/terezi/workdir/acceptance",
    ] {
        assert!(
            app.notice.text.contains(fact),
            "/info names {fact}: {}",
            app.notice.text
        );
    }
    submit_text(&mut app, &mut service, &mut effects, "/children").await;
    assert_eq!(
        app.conversation.session,
        Some(parent.clone()),
        "two children are named, not guessed between"
    );
    assert!(
        app.notice.text.contains("ses_child_running") && app.notice.text.contains("ses_child_idle"),
        "the children notice names both: {}",
        app.notice.text
    );
    submit_text(&mut app, &mut service, &mut effects, "/attach ses_child_").await;
    assert_eq!(
        app.conversation.session,
        Some(parent.clone()),
        "an ambiguous prefix moves nothing"
    );
    assert!(
        app.notice.text.contains("ambiguous")
            && app.notice.text.contains("ses_child_running")
            && app.notice.text.contains("ses_child_idle"),
        "the ambiguity error lists the matches: {}",
        app.notice.text
    );
    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        "/attach ses_child_idle",
    )
    .await;
    let idle = SessionKey::new(
        server,
        SessionId::try_new("ses_child_idle").expect("idle child"),
    );
    assert_eq!(
        app.conversation.session,
        Some(idle),
        "a unique prefix resumes that session"
    );
    submit_text(&mut app, &mut service, &mut effects, "/attach ses_nope").await;
    assert!(
        app.notice.text.contains("No session matches"),
        "an unknown prefix says so: {}",
        app.notice.text
    );
    service.shutdown().await.expect("shut down fixture client");
}
#[test]
fn wheel_rows_scroll_toward_older_and_newer_content() {
    assert_eq!(wheel_rows(MouseEventKind::ScrollUp), Some(3));
    assert_eq!(wheel_rows(MouseEventKind::ScrollDown), Some(-3));
    assert_eq!(wheel_rows(MouseEventKind::Down(MouseButton::Left)), None);
}

#[test]
fn focus_events_and_draft_deadlines_stay_out_of_the_visual_wakeup() {
    assert!(event_needs_draw(&crossterm::event::Event::FocusGained));
    assert!(!event_needs_draw(&crossterm::event::Event::FocusLost));
    let mut app = App::new(None, None);
    app.screen.route = Route::Conversation;
    app.activity.started = Some(Instant::now());
    assert!(app.activity_redraw().is_some());
    assert!(app.next_wakeup().is_some());
    app.connection.focused = false;
    assert!(
        app.activity_redraw().is_none(),
        "an unfocused window spends no frames on the spinner"
    );
    let due = Instant::now() + Duration::from_secs(60);
    let session = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_focus").expect("session id"),
    );
    app.persistence.draft_saves.insert(session, due);
    assert_eq!(app.persistence.next_draft_deadline(), Some(due));
    assert!(
        app.next_wakeup().is_none(),
        "a draft deadline alone never forces a repaint"
    );
}

#[tokio::test]
async fn refresh_flags_only_painted_changes_and_drops_the_selection() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app.conversation.snapshot.is_some() {
                break;
            }
            updates.recv().await.expect("fixture snapshot");
        }
    })
    .await
    .expect("fixture snapshot loads");
    let begin = ratatui::layout::Position::new(0, 0);
    app.connection.refresh_dirty = false;
    app.conversation.selection = Some(crate::selection::Selection::begin(begin));
    app.refresh(&mut service, server).await;
    assert!(
        !app.connection.refresh_dirty,
        "an unchanged snapshot must not flag a repaint"
    );
    assert!(
        app.conversation.selection.is_some(),
        "an unchanged refresh keeps the selection"
    );
    let mut changed: runtime::ServerSnapshot =
        (**app.conversation.snapshot.as_ref().expect("loaded snapshot")).clone();
    changed.transcript_revision = changed.transcript_revision.saturating_add(1);
    app.conversation.snapshot = Some(Arc::new(changed));
    app.refresh(&mut service, server).await;
    assert!(
        app.connection.refresh_dirty,
        "a painted-relevant change flags the repaint"
    );
    assert!(
        app.conversation.selection.is_none(),
        "a painted change drops the stale selection"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn wheel_scroll_and_completed_copy_clear_the_selection() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    let mut effects = Effects::new();
    app.conversation.transcript_area = ratatui::layout::Rect::new(0, 0, 80, 20);
    let begin = ratatui::layout::Position::new(0, 0);
    app.conversation.selection = Some(crate::selection::Selection::begin(begin));
    let wheel = crossterm::event::MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    };
    app.mouse(&mut service, &mut effects, wheel).await;
    assert!(
        app.conversation.selection.is_none(),
        "scrolling drops the selection"
    );
    // A completed copy (even an unavailable clipboard) clears too.
    let mut buffer = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 80, 25));
    buffer.set_string(0, 0, "hello world", ratatui::style::Style::default());
    app.conversation.last_frame = Some(buffer);
    let mut selection = crate::selection::Selection::begin(begin);
    selection.drag(ratatui::layout::Position::new(5, 0));
    assert!(selection.dragged());
    app.conversation.selection = Some(selection);
    let release = crossterm::event::MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 5,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    app.mouse(&mut service, &mut effects, release).await;
    assert!(
        app.conversation.selection.is_none(),
        "a completed copy drops the selection"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn management_overlays_open_and_escape_back_to_the_conversation() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(Some(&session), None);
    app.open(&mut service, session.clone())
        .await
        .expect("open the fixture conversation");
    let location = identity::LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();

    app.open_mcp(&mut service, &mut effects).expect("open MCP");
    assert!(matches!(app.screen.route, Route::Mcp));
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).expect("test backend");
    terminal.draw(|frame| app.render(frame)).expect("draw MCP");
    let buffer = terminal.backend().buffer();
    let painted: String = (0..24)
        .map(|row| row_text(buffer, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(painted.contains("MCP servers"), "{painted}");
    assert!(painted.contains("a to add"), "{painted}");
    assert!(painted.contains("esc to close"), "{painted}");
    assert_eq!(
        app.screen.overlay_base,
        Some(crate::app::screen::OverlayBase::Conversation)
    );
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await
    .expect("close MCP");
    assert!(matches!(app.screen.route, Route::Conversation));

    app.open_skills(&mut service, &mut effects)
        .expect("open skills");
    assert!(matches!(app.screen.route, Route::Skills));
    terminal
        .draw(|frame| app.render(frame))
        .expect("draw skills");
    let buffer = terminal.backend().buffer();
    let painted: String = (0..24)
        .map(|row| row_text(buffer, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(painted.contains("Skills"), "{painted}");
    assert!(painted.contains("esc to close"), "{painted}");
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await
    .expect("close skills");
    assert!(matches!(app.screen.route, Route::Conversation));

    effects.abort_all();
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn import_opens_the_shared_editor_and_imports_a_document() {
    use crate::app::screen::EditorPurpose;

    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;
    let document = tempfile::tempdir().expect("document directory");
    let path = document.path().join("session.json");
    std::fs::write(
        &path,
        serde_json::json!({
            "info": {
                "id": "ses_imported",
                "projectID": "prj_shared",
                "directory": "/work",
                "title": "Imported"
            },
            "messages": []
        })
        .to_string(),
    )
    .expect("write document");
    let mut effects = Effects::new();
    let location = identity::LocationKey::try_new("/srv/long").expect("fixture directory");
    submit_text(
        &mut app,
        &mut service,
        &mut effects,
        &format!("/import {}", path.display()),
    )
    .await;
    let Route::Export(editor) = &app.screen.route else {
        panic!("the shared editor is open");
    };
    assert_eq!(editor.purpose, EditorPurpose::Import);
    assert_eq!(editor.editor.text(), path.display().to_string());
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("enter imports");
    drain_effects(&mut app, &mut service, &mut effects).await;
    let state = fake.state();
    let state = state.lock().await;
    assert_eq!(
        state.session_imports.len(),
        1,
        "the runtime read the document and dispatched one import"
    );
    drop(state);
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn the_open_form_is_refreshed_once_per_identity() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;
    let form = harness_api::FormInfo {
        id: identity::FormId::try_new("form_1").expect("form id"),
        session_id: session.session().clone(),
        title: "Choices".to_owned(),
        fields: Vec::new(),
    };
    let target = identity::OperationTarget::new(
        session.clone(),
        identity::BindingRevision::INITIAL,
        identity::ConnectionEpoch::INITIAL,
    );
    let view = runtime::FormView {
        form,
        target,
        stale: false,
    };
    app.screen.base_for_overlay();
    app.screen.route = Route::Question(Box::new(crate::question::QuestionView::new(view)));
    let mut effects = Effects::new();
    app.refresh_open_form(&service, &mut effects);
    assert_eq!(effects.len(), 1, "one read for the opened form");
    app.refresh_open_form(&service, &mut effects);
    assert_eq!(effects.len(), 1, "the same identity is not read twice");
    // Leaving the overlay forgets it, so reopening reads it again.
    app.screen.route = Route::Conversation;
    app.refresh_open_form(&service, &mut effects);
    app.screen.route = Route::Question(Box::new(crate::question::QuestionView::new(
        runtime::FormView {
            form: harness_api::FormInfo {
                id: identity::FormId::try_new("form_1").expect("form id"),
                session_id: session.session().clone(),
                title: "Choices".to_owned(),
                fields: Vec::new(),
            },
            target: identity::OperationTarget::new(
                session.clone(),
                identity::BindingRevision::INITIAL,
                identity::ConnectionEpoch::INITIAL,
            ),
            stale: false,
        },
    )));
    app.refresh_open_form(&service, &mut effects);
    assert_eq!(effects.len(), 2, "a reopened form is read again");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_supported_file_list_sources_mention_rows_from_the_listing() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    open_loaded_idle(&fake, &mut app, &mut service, server).await;
    app.edit(&mut service, |editor| {
        editor.set_text("see @src/m".to_owned());
        editor.set_cursor("see @src/m".len());
        true
    });
    let mut effects = Effects::new();
    app.request_mention_files(&service, &mut effects);
    let completion = effects
        .join_next()
        .await
        .expect("task")
        .expect("completion");
    let Completion::MentionFiles { query, result, .. } = completion else {
        panic!("expected a mention completion");
    };
    assert_eq!(query, "src/m");
    assert!(result.is_ok(), "the listing read: {result:?}");
    app.complete(
        &mut service,
        Completion::MentionFiles {
            session,
            query,
            result,
        },
    )
    .await;
    let paths: Vec<&str> = app
        .composer
        .mention_files
        .2
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(paths, ["src/main.rs"], "only the typed leaf survives");
    fake.shutdown();
}

#[tokio::test]
async fn a_permission_reply_is_guarded_under_the_permissions_own_session() {
    let mut config = acceptance_without_tree_prompts();
    add_permission(&mut config, "ses_accept", "perm_parent");
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let parent = SessionKey::new(server, SessionId::try_new("ses_accept").expect("parent"));
    let child = SessionKey::new(
        server,
        SessionId::try_new("ses_child_running").expect("child"),
    );
    let mut app = App::new(None, None);
    seed_request_for(&mut app, &mut service, server, &parent).await;
    app.open_child_session(&mut service, &child)
        .await
        .expect("open the child");
    let mut updates = service.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if matches!(app.screen.route, Route::Permission(_)) {
                break;
            }
            updates.recv().await.expect("permission update");
        }
    })
    .await
    .expect("the parent permission presents over the child");
    let Route::Permission(permission) = &app.screen.route else {
        panic!("a permission is presented");
    };
    let view = permission.view.clone();
    assert_eq!(view.target.session(), &parent);
    let mut effects = Effects::new();
    let refuse = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
    super::update::permissions::permission_key(
        &mut app.screen,
        &mut app.permissions,
        &app.conversation,
        &mut app.dispatches,
        &mut service,
        &mut effects,
        refuse,
    )
    .expect("the first reply dispatches");
    assert!(
        app.permissions.interaction_pending.contains(&parent),
        "the guard is tracked under the permission's own session"
    );
    assert!(
        !app.permissions.interaction_pending.contains(&child),
        "the displayed session is not marked pending for another session's permission"
    );
    assert_eq!(effects.len(), 1, "one reply was dispatched");
    // The same still-listed permission must stay guarded after switching to
    // the session that owns it.
    app.conversation.session = Some(parent.clone());
    app.screen.route = Route::Permission(Box::new(super::PermissionScreen::new(view)));
    super::update::permissions::permission_key(
        &mut app.screen,
        &mut app.permissions,
        &app.conversation,
        &mut app.dispatches,
        &mut service,
        &mut effects,
        refuse,
    )
    .expect("the second press is a no-op while pending");
    assert_eq!(
        effects.len(),
        1,
        "a still-listed permission is not answered twice after switching"
    );
    service.shutdown().await.expect("shut down fixture client");
}

fn test_form_view(session: &SessionKey, id: &str) -> runtime::FormView {
    runtime::FormView {
        form: harness_api::FormInfo {
            id: identity::FormId::try_new(id).expect("form id"),
            session_id: session.session().clone(),
            title: "Choices".to_owned(),
            fields: vec![harness_api::FormField {
                key: "answer".to_owned(),
                kind: "string".to_owned(),
                title: Some("Answer".to_owned()),
                description: None,
                required: true,
                hidden: false,
                options: Vec::new(),
                multiline: false,
                when: Vec::new(),
                default: None,
                custom: false,
                url: None,
            }],
        },
        target: identity::OperationTarget::new(
            session.clone(),
            identity::BindingRevision::INITIAL,
            identity::ConnectionEpoch::INITIAL,
        ),
        stale: false,
    }
}

#[tokio::test]
async fn a_late_form_answer_does_not_close_another_open_question() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.conversation.session = Some(session.clone());
    app.screen.overlay_base = Some(super::OverlayBase::Conversation);
    let mut form_b = crate::question::QuestionView::new(test_form_view(&session, "form_b"));
    form_b.insert_text("typed in B");
    app.screen.route = Route::Question(Box::new(form_b));
    app.complete(
        &mut service,
        Completion::Interaction {
            session: session.clone(),
            form: Some(interactions::FormKey::new(
                session.clone(),
                identity::FormId::try_new("form_a").expect("form id"),
            )),
            result: client_core::OperationOutcome::new(
                client_core::OperationId::new(4),
                client_core::OperationKind::FormReply,
                Some(session.clone()),
                Ok(runtime::InteractionReplyOutcome::Settled),
            ),
        },
    )
    .await;
    let Route::Question(question) = &app.screen.route else {
        panic!("form B must stay open when form A's late answer settles");
    };
    assert_eq!(
        question.form().id.as_str(),
        "form_b",
        "the open question is still B"
    );
    assert_eq!(
        question.text_input("answer"),
        "typed in B",
        "text typed into B survives A's completion"
    );
    assert!(
        app.screen.overlay_base.is_some(),
        "the overlay base for B stays set"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_background_failure_is_shown_when_its_session_is_opened_again() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, a) = connect_fake(&fake);
    let server = a.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let b = SessionKey::new(
        server,
        SessionId::try_new("ses_second").expect("session id"),
    );
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, b.clone()).await.expect("open B");
    app.notice.clear();
    let interaction = |reason: &str| Completion::Interaction {
        session: a.clone(),
        form: None,
        result: client_core::OperationOutcome::new(
            client_core::OperationId::new(1),
            client_core::OperationKind::PermissionReply,
            Some(a.clone()),
            Ok(runtime::InteractionReplyOutcome::Unavailable {
                reason: reason.to_owned(),
            }),
        ),
    };
    app.complete(&mut service, interaction("first failure"))
        .await;
    assert_ne!(
        app.notice.text, "first failure",
        "a failure in A is not shown while B is displayed"
    );
    app.complete(&mut service, interaction("second failure"))
        .await;
    assert_ne!(
        app.notice.text, "second failure",
        "a failure in A is still not shown while B is displayed"
    );
    app.open(&mut service, a.clone()).await.expect("open A");
    assert_eq!(
        app.notice.text, "second failure",
        "the newest failure in A is shown on return to A"
    );
    assert_eq!(app.notice.tone, crate::app::notice::Tone::Error);
    // Opening A again does not resurrect a notice that was already shown.
    app.open(&mut service, b.clone()).await.expect("open B");
    app.notice.clear();
    app.open(&mut service, a.clone())
        .await
        .expect("open A again");
    assert_ne!(
        app.notice.text, "second failure",
        "a failure is dropped once it has been shown"
    );
    // A later successful action in A drops its kept failure.
    app.open(&mut service, b.clone())
        .await
        .expect("open B again");
    app.complete(&mut service, interaction("third failure"))
        .await;
    app.complete(
        &mut service,
        Completion::Interaction {
            session: a.clone(),
            form: None,
            result: client_core::OperationOutcome::new(
                client_core::OperationId::new(2),
                client_core::OperationKind::PermissionReply,
                Some(a.clone()),
                Ok(runtime::InteractionReplyOutcome::Settled),
            ),
        },
    )
    .await;
    app.open(&mut service, a.clone())
        .await
        .expect("open A after success");
    assert_ne!(
        app.notice.text, "third failure",
        "a later success in A drops its kept failure"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn typed_characters_and_ctrl_c_stay_responsive_during_a_child_listing() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let gate = MessageGate::default();
    {
        let state = fake.state();
        let mut state = state.lock().await;
        state.config.sessions_gate = Some(gate.clone());
    }
    let mut app = App::new(None, Some(service.storage()));
    app.screen.route = Route::Conversation;
    app.screen.fresh = false;
    app.conversation.session = Some(session.clone());
    app.composer
        .drafts
        .insert(session.clone(), Draft::default());
    let child_job = runtime::JobInfo {
        id: "job_child".to_owned(),
        session_id: None,
        kind: "subagent".to_owned(),
        status: "running".to_owned(),
        title: None,
        command: None,
        description: None,
        shell_id: None,
        child_session_id: Some("ses_child_of_root".to_owned()),
    };
    app.conversation.jobs.update(
        &session,
        &runtime::JobsState::Confirmed(vec![child_job]),
        &[],
    );
    app.connection.watched_root = Some(session.clone());
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut effects = Effects::new();
    tokio::time::timeout(
        Duration::from_millis(500),
        app.refresh(&mut service, server),
    )
    .await
    .expect("refresh returns while the child listing is held");
    app.drain_pending_effects(&mut effects);
    tokio::time::sleep(Duration::from_millis(20)).await;
    tokio::time::timeout(
        Duration::from_millis(500),
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        ),
    )
    .await
    .expect("typing does not wait on the child listing")
    .expect("typing key");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "x",
        "the typed character appears during the listing"
    );
    let outcome = tokio::time::timeout(
        Duration::from_millis(500),
        app.ctrl_c(&mut service, &mut effects),
    )
    .await
    .expect("ctrl-c does not wait on the child listing")
    .expect("ctrl-c");
    assert!(matches!(outcome, super::CtrlC::Handled));
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "",
        "ctrl-c clears the draft during the listing"
    );
    gate.release.add_permits(1);
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn typed_characters_and_ctrl_c_stay_responsive_during_a_session_open() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .coordinator_mut()
        .select_server(server)
        .expect("select the launch server");
    let mut app = App::new(None, Some(service.storage()));
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    app.overview.project = Some((location.clone(), server));
    app.screen.route = Route::Overview;
    app.screen.fresh = false;
    app.overview.focused = false;
    app.refresh(&mut service, server).await;
    app.overview.view.select_session(&session);
    // A reconnect that never hears back keeps the supervisor actor busy,
    // so the session open cannot finish while it waits for the reply.
    {
        let state = fake.state();
        let mut state = state.lock().await;
        state.config.request_delay = Some(Duration::from_millis(1500));
    }
    let mut effects = Effects::new();
    let connector = service.connector(server).expect("registered connector");
    let handle = service
        .coordinator()
        .servers()
        .handle(server)
        .cloned()
        .expect("attached server handle");
    effects.reconnect(handle, connector, session.clone());
    let reconnect = tokio::time::timeout(Duration::from_millis(500), effects.join_next())
        .await
        .expect("reconnect effect settles")
        .expect("reconnect effect")
        .expect("reconnect task");
    app.complete(&mut service, reconnect).await;
    tokio::time::timeout(Duration::from_millis(1000), async {
        loop {
            if service
                .snapshot(server)
                .is_some_and(|snapshot| snapshot.status == runtime::ConnectionStatus::Connecting)
            {
                break;
            }
            drop(updates.recv().await);
        }
    })
    .await
    .expect("the reconnect starts and waits on the server");
    tokio::time::timeout(
        Duration::from_millis(500),
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        ),
    )
    .await
    .expect("opening the session does not wait on the server")
    .expect("overview enter");
    assert_eq!(
        app.conversation.session,
        Some(session.clone()),
        "the chosen session is shown"
    );
    assert_eq!(
        app.persistence.opening,
        Some(session.clone()),
        "the existing loading indicator is shown while the open is in flight"
    );
    tokio::time::timeout(
        Duration::from_millis(500),
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        ),
    )
    .await
    .expect("typing does not wait on the open")
    .expect("typing key");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "y",
        "the typed character appears during the open"
    );
    let outcome = tokio::time::timeout(
        Duration::from_millis(500),
        app.ctrl_c(&mut service, &mut effects),
    )
    .await
    .expect("ctrl-c does not wait on the open")
    .expect("ctrl-c");
    assert!(matches!(outcome, super::CtrlC::Handled));
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "",
        "ctrl-c clears the draft during the open"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn typed_characters_and_ctrl_c_stay_responsive_during_a_model_switch() {
    let mut config = FakeConfig::long(1);
    config.models = vec![
        serde_json::json!({
            "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
            "type": "chat", "enabled": true, "variants": []
        }),
        serde_json::json!({
            "modelID": "deepseek-v4.1-flash", "providerID": "opencode-go",
            "name": "DeepSeek V4.1 Flash", "type": "chat", "enabled": true, "variants": []
        }),
    ];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .load_catalogs(server, location.clone())
        .await
        .expect("load fixture catalogs");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.catalog_for(&session))
                .is_some_and(|catalog| catalog.models.loaded().is_some())
            {
                break;
            }
            updates.recv().await.expect("catalog snapshot");
        }
    })
    .await
    .expect("models publish");
    app.composer.pending_models.insert(
        session.clone(),
        harness_api::ModelRef {
            provider_id: "opencode-go".to_owned(),
            id: "deepseek-v4.1-flash".to_owned(),
            variant: None,
        },
    );
    {
        let state = fake.state();
        let mut state = state.lock().await;
        state.config.request_delay = Some(Duration::from_millis(1500));
    }
    app.edit(&mut service, |editor| {
        editor.set_text("hello".to_owned());
        true
    });
    let mut effects = Effects::new();
    tokio::time::timeout(
        Duration::from_millis(500),
        app.submit(&mut service, &mut effects, Steering::Queue),
    )
    .await
    .expect("enter does not wait on the model switch")
    .expect("submit");
    tokio::time::timeout(
        Duration::from_millis(500),
        app.key(
            &mut service,
            &mut effects,
            server,
            &location,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        ),
    )
    .await
    .expect("typing does not wait on the model switch")
    .expect("typing key");
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "hellox",
        "the typed character appears during the model switch"
    );
    let outcome = tokio::time::timeout(
        Duration::from_millis(500),
        app.ctrl_c(&mut service, &mut effects),
    )
    .await
    .expect("ctrl-c does not wait on the model switch")
    .expect("ctrl-c");
    assert!(matches!(outcome, super::CtrlC::Handled));
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "",
        "ctrl-c clears the draft during the model switch"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_panicked_prompt_task_leaves_no_submitted_entry() {
    let mut app = App::new(None, None);
    let session = SessionKey::new(
        ServerId::new(),
        SessionId::try_new("ses_panicked_prompt").expect("fixture id"),
    );
    let operation = client_core::OperationId::new(41);
    app.dispatches.submit(operation, session.clone(), 7);
    let draft = Draft {
        pending: true,
        ..Draft::default()
    };
    app.composer.drafts.insert(session.clone(), draft);
    let mut effects: Effects = Effects::new();
    let task = effects.spawn(async move {
        panic!("prompt task died");
        #[expect(unreachable_code, reason = "panic! diverges, so the value after it is unreachable; it keeps the async block typed as a Completion for spawn")]
        Completion::DraftSaved {
            session: SessionKey::new(
                ServerId::new(),
                SessionId::try_new("ses_panicked_prompt").expect("fixture id"),
            ),
            result: Ok(()),
        }
    });
    app.track_prompt_settling(task.id(), &session, Compaction::Inactive, Some(operation));
    let Some(Err(error)) = effects.join_next_with_id().await else {
        panic!("the panicking task fails its join");
    };
    app.task_failed(&error);
    assert!(
        app.dispatches.awaiting(&session).is_empty(),
        "a panicked prompt task must release its submitted entry"
    );
    assert!(
        !app.composer.drafts.get(&session).expect("draft").pending,
        "the pending flag is released too"
    );
    // The same release happens for a cancelled prompt task.
    let second = client_core::OperationId::new(42);
    app.dispatches.submit(second, session.clone(), 8);
    app.composer
        .drafts
        .get_mut(&session)
        .expect("draft")
        .pending = true;
    let mut effects: Effects = Effects::new();
    let task = effects.spawn(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Completion::DraftSaved {
            session: SessionKey::new(
                ServerId::new(),
                SessionId::try_new("ses_panicked_prompt").expect("fixture id"),
            ),
            result: Ok(()),
        }
    });
    app.track_prompt_settling(task.id(), &session, Compaction::Inactive, Some(second));
    effects.abort_all();
    let Some(Err(error)) = effects.join_next_with_id().await else {
        panic!("the cancelled task fails its join");
    };
    app.task_failed(&error);
    assert!(
        app.dispatches.awaiting(&session).is_empty(),
        "a cancelled prompt task must release its submitted entry"
    );
}

#[tokio::test]
async fn enter_then_typing_then_model_switch_sends_one_captured_prompt() {
    let mut config = FakeConfig::long(1);
    config.models = vec![
        serde_json::json!({
            "modelID": "claude-sonnet", "providerID": "anthropic", "name": "Claude Sonnet",
            "type": "chat", "enabled": true, "variants": []
        }),
        serde_json::json!({
            "modelID": "deepseek-v4.1-flash", "providerID": "opencode-go",
            "name": "DeepSeek V4.1 Flash", "type": "chat", "enabled": true, "variants": []
        }),
    ];
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    let location = LocationKey::try_new("/srv/long").expect("fixture directory");
    let mut updates = service.subscribe();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    service
        .load_catalogs(server, location.clone())
        .await
        .expect("load fixture catalogs");
    let mut app = App::new(None, Some(service.storage()));
    app.open(&mut service, session.clone())
        .await
        .expect("open fixture conversation");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.refresh(&mut service, server).await;
            if app
                .conversation
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.catalog_for(&session))
                .is_some_and(|catalog| catalog.models.loaded().is_some())
            {
                break;
            }
            updates.recv().await.expect("catalog snapshot");
        }
    })
    .await
    .expect("models publish");
    app.composer.pending_models.insert(
        session.clone(),
        harness_api::ModelRef {
            provider_id: "opencode-go".to_owned(),
            id: "deepseek-v4.1-flash".to_owned(),
            variant: None,
        },
    );
    app.edit(&mut service, |editor| {
        editor.set_text("hello".to_owned());
        true
    });
    let mut effects = Effects::new();
    app.key(
        &mut service,
        &mut effects,
        server,
        &location,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .expect("enter");
    // Typing while the model switch waits must not change the prompt and
    // must not be lost when the prompt settles.
    app.edit(&mut service, |editor| {
        editor.insert(" world");
        true
    });
    app.drain_effects(&mut service, &mut effects).await;
    {
        let state = fake.state();
        let state = state.lock().await;
        assert_eq!(state.admitted_prompts.len(), 1, "exactly one prompt");
        assert_eq!(
            state.admitted_prompts[0]["payload"]["text"], "hello",
            "the prompt is the text captured at Enter"
        );
        let switched = state
            .config
            .sessions
            .iter()
            .find(|item| item["id"] == "ses_long")
            .and_then(|item| item["model"]["id"].as_str());
        assert_eq!(
            switched,
            Some("deepseek-v4.1-flash"),
            "the model switch reached the server before the prompt"
        );
    }
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "hello world",
        "the new typing stays in the composer"
    );
    assert!(
        !app.composer.pending_models.contains_key(&session),
        "the applied model choice is no longer pending"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn a_failed_model_switch_keeps_the_text_and_shows_the_failure_notice() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, Some(service.storage()));
    app.conversation.session = Some(session.clone());
    let mut draft = Draft {
        pending: true,
        ..Draft::default()
    };
    draft.editor.set_text("kept text".to_owned());
    app.composer.drafts.insert(session.clone(), draft);
    let mut effects = Effects::new();
    let model = harness_api::ModelRef {
        provider_id: "opencode-go".to_owned(),
        id: "deepseek-v4.1-flash".to_owned(),
        variant: None,
    };
    let prompt = crate::app::shell::app::PendingPrompt {
        input: "kept text".to_owned(),
        action: client_core::ComposerAction::Send,
        draft: harness_api::PromptDraft {
            text: "kept text".to_owned(),
            ..harness_api::PromptDraft::default()
        },
        revision: 1,
    };
    app.complete_local(
        &mut service,
        &mut effects,
        crate::app::shell::effects::handle::LocalCompletion::ModelSwitched {
            session: session.clone(),
            model,
            result: Err("refused".to_owned()),
            prompt,
        },
    )
    .await;
    assert_eq!(
        app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .editor
            .text(),
        "kept text",
        "the typed text stays in the composer"
    );
    assert!(
        !app.composer
            .drafts
            .get(&session)
            .expect("session draft")
            .pending,
        "the draft is released for another attempt"
    );
    assert!(
        app.notice.text.contains("Model change failed · refused"),
        "notice: {:?}",
        app.notice
    );
    assert!(
        fake.state().lock().await.admitted_prompts.is_empty(),
        "no prompt is sent when the switch fails"
    );
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn two_quick_opens_end_on_the_second() {
    let mut config = FakeConfig::long(1);
    let mut second = config.sessions[0].clone();
    second["id"] = serde_json::json!("ses_second");
    second["title"] = serde_json::json!("Second session");
    config.sessions.push(second);
    let fake = FakeServer::start(config).await.expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let other = SessionKey::new(server, SessionId::try_new("ses_second").expect("id"));
    let mut app = App::new(None, Some(service.storage()));
    let mut effects = Effects::new();
    app.begin_open(&mut service, &mut effects, session.clone())
        .expect("begin open A");
    app.begin_open(&mut service, &mut effects, other.clone())
        .expect("begin open B");
    app.drain_effects(&mut service, &mut effects).await;
    assert_eq!(
        app.conversation.session.as_ref(),
        Some(&other),
        "the later choice wins"
    );
    assert_eq!(app.persistence.opening, None, "no open remains in flight");
    assert_eq!(
        app.conversation.detail.as_ref().map(|(key, _)| key),
        Some(&other),
        "only the later session's detail subscription is kept"
    );
    // A late answer for the session that was replaced is dropped.
    app.complete_opened(
        &mut service,
        Completion::Opened {
            session: session.clone(),
            detail: None,
            detail_error: Some("late failure".to_owned()),
            stored: Ok(super::StoredComposer {
                draft: None,
                submissions: Vec::new(),
            }),
            captured: super::ComposerCapture::new(session.clone(), 0, &String::new()),
            awaiting: Vec::new(),
        },
    )
    .await;
    assert_eq!(app.conversation.session.as_ref(), Some(&other));
    assert!(
        app.notice.text.is_empty(),
        "a stale open answer changes nothing: {:?}",
        app.notice
    );
    service.shutdown().await.expect("shut down fixture client");
}

/// Leaving a session while its child watch is being turned on must not leave
/// the server watching it.
#[tokio::test]
async fn a_child_watch_that_starts_too_late_is_turned_off_again() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    service
        .ready_snapshot(session.server())
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    let mut effects = Effects::new();
    app.complete_local(
        &mut service,
        &mut effects,
        crate::app::shell::effects::handle::LocalCompletion::ChildWatch {
            root: session.clone(),
            watching: runtime::supervisor::ChildWatching::Watch,
            result: Ok(()),
        },
    )
    .await;
    assert_eq!(app.connection.watched_root, Some(session));
    app.sync_child_watch(&service);
    app.drain_effects(&mut service, &mut effects).await;
    assert_eq!(app.connection.watched_root, None, "nothing stays watched");
    service.shutdown().await.expect("shut down fixture client");
}

#[tokio::test]
async fn child_watch_and_listing_keep_one_request_and_drop_late_answers() {
    let fake = FakeServer::start(FakeConfig::long(1))
        .await
        .expect("fake OpenCode");
    let (_state, mut service, session) = connect_fake(&fake);
    let server = session.server();
    service
        .ready_snapshot(server)
        .await
        .expect("fake server ready");
    let mut app = App::new(None, None);
    app.screen.route = Route::Conversation;
    app.conversation.session = Some(session.clone());
    let child_job = runtime::JobInfo {
        id: "job_child".to_owned(),
        session_id: None,
        kind: "subagent".to_owned(),
        status: "running".to_owned(),
        title: None,
        command: None,
        description: None,
        shell_id: None,
        child_session_id: Some("ses_child_of_root".to_owned()),
    };
    app.conversation.jobs.update(
        &session,
        &runtime::JobsState::Confirmed(vec![child_job]),
        &[],
    );
    let mut effects = Effects::new();
    app.sync_child_watch(&service);
    app.sync_child_watch(&service);
    app.drain_pending_effects(&mut effects);
    assert_eq!(
        effects.local_len(),
        1,
        "only one watch request runs for the session"
    );
    app.drain_effects(&mut service, &mut effects).await;
    assert_eq!(app.connection.watched_root, Some(session.clone()));
    // A late listing failure for a root no longer watched is dropped.
    app.connection.watched_root = None;
    app.complete_local(
        &mut service,
        &mut effects,
        crate::app::shell::effects::handle::LocalCompletion::ChildListing {
            root: session.clone(),
            result: Err("late".to_owned()),
        },
    )
    .await;
    assert_eq!(
        app.connection.child_listing_failures, 0,
        "a late answer for a session no longer shown is dropped"
    );
    service.shutdown().await.expect("shut down fixture client");
}
