use std::collections::HashMap;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;

use fake_opencode::server::FakeConfig;

use fake_opencode::FakeServer;
use serde_json::json;

#[test]
fn help_and_version_do_not_open_state_or_require_a_terminal() {
    let root = tempfile::tempdir().expect("isolated startup state");
    let state = root.path().join("margarita");
    for flag in ["--help", "--version"] {
        let output = Command::new(env!("CARGO_BIN_EXE_marg"))
            .arg(flag)
            .env("XDG_STATE_HOME", root.path())
            .env("MARGARITA_STATE_DIR", &state)
            .output()
            .expect("run CLI without a terminal");
        assert!(
            output.status.success(),
            "{flag} failed: {:?}",
            output.stderr
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        if flag == "--help" {
            assert!(
                stdout.starts_with("Usage: marg"),
                "unexpected help: {stdout}"
            );
        } else {
            // Pin the whole line, not a prefix: a truncated or padded
            // version string must fail here.
            assert_eq!(stdout, format!("marg {}\n", env!("CARGO_PKG_VERSION")));
        }
        assert!(!state.exists(), "{flag} created application state");
    }
}

#[tokio::test]
async fn print_refusal_for_unknown_resume_session_writes_no_stdout() {
    let fake = FakeServer::start(FakeConfig {
        sessions: vec![json!({
            "id": "ses_other", "projectID": "prj_print", "agent": "build",
            "model": {"id": "model", "providerID": "provider"},
            "cost": 0, "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "time": {"created": 1.0, "updated": 3.0, "idle": 3.0},
            "title": "Other session", "location": {"directory": "/srv/print"}, "outcome": "succeeded"
        })],
        models: vec![json!({
            "providerID": "anthropic", "modelID": "claude-sonnet", "name": "Claude Sonnet",
            "enabled": true, "limit": {"context": 200000}, "variants": [{"id": "high"}]
        })],
        ..FakeConfig::default()
    })
    .await
    .expect("fake service");

    let directory = tempfile::tempdir().expect("temporary state");
    let mut child = Command::new(env!("CARGO_BIN_EXE_marg"))
        .args([
            "--print",
            "test prompt",
            "--json",
            "--allow-plaintext",
            &fake.base_url(),
            "/srv/print",
            "ses_missing",
        ])
        .env("XDG_STATE_HOME", directory.path())
        .env("MARGARITA_STATE_DIR", directory.path())
        .env_remove("MARGARITA_PASSWORD")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start Margarita without a terminal");
    let exited = tokio::time::timeout(Duration::from_secs(15), async {
        while child.try_wait().expect("poll Margarita").is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if exited.is_err() {
        // The child may have exited already; a failed kill is not a test failure.
        drop(child.kill());
    }
    let output = child.wait_with_output().expect("collect output");
    assert!(
        !output.status.success(),
        "an unknown resume session must be refused, stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.stdout.is_empty(),
        "a refusal must not write a response (JSON or otherwise) to stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unavailable"),
        "stderr should name the refusal: {stderr}"
    );
    let state = fake.state();
    let state = state.lock().await;
    assert!(
        state.admitted_prompts.is_empty(),
        "a refused print must not admit a prompt"
    );
}

#[tokio::test]
async fn print_writes_only_the_admitted_turn_to_stdout() {
    verify_print(false).await;
}

#[tokio::test]
async fn print_discovers_the_registered_local_service_and_uses_its_password() {
    verify_print(true).await;
}

async fn verify_print(discover: bool) {
    const PASSWORD: &str = "local-fixture-password";
    let session = "ses_print";
    let directory = tempfile::tempdir().expect("temporary state");
    let message = |id, text| {
        json!({
            "id": id, "type": "assistant", "time": {"created": 2.0},
            "agent": "build", "model": {"id": "model", "providerID": "provider"},
            "content": [{"type": "text", "text": text}]
        })
    };
    let fake = FakeServer::start(FakeConfig {
        sessions: vec![json!({
            "id": session, "projectID": "prj_print", "agent": "build",
            "model": {"id": "model", "providerID": "provider"},
            "cost": 0, "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "time": {"created": 1.0, "updated": 3.0, "idle": 3.0},
            "title": "Print test", "location": {"directory": "/srv/print"}, "outcome": "succeeded"
        })],
        messages: HashMap::from([(session.to_owned(), vec![
            json!({"id": "msg_inbox_1", "type": "user", "time": {"created": 1.0}, "text": "test prompt"}),
            message("msg_first", "first"),
            message("msg_second", "second"),
            json!({"id": "msg_idle", "type": "idle", "time": {"created": 3.0}, "outcome": "succeeded"}),
        ])]),
        models: vec![json!({
            "providerID": "anthropic", "modelID": "claude-sonnet", "name": "Claude Sonnet",
            "enabled": true, "limit": {"context": 200000}, "variants": [{"id": "high"}]
        })],
        password: discover.then(|| PASSWORD.to_owned()),
        ..FakeConfig::default()
    }).await.expect("fake service");

    let executable = if discover {
        env!("CARGO_BIN_EXE_margarita")
    } else {
        env!("CARGO_BIN_EXE_marg")
    };
    let mut command = Command::new(executable);
    command.args(["--print", "test prompt", "--json"]);
    if discover {
        let config = directory.path().join("opencode");
        std::fs::create_dir(&config).expect("fixture OpenCode state directory");
        let record = config.join("service-local.json");
        let registration = json!({
            "id": "svc_print",
            "url": fake.base_url(),
            "pid": std::process::id(),
            "password": PASSWORD
        });
        std::fs::write(&record, registration.to_string()).expect("write fake registration");
        make_private(&config, &record);
        command.args(["--cwd", "/srv/print", "--resume", session]);
    } else {
        command.args(["-m", "anthropic/claude-sonnet#high"]);
        command.args(["--allow-plaintext", &fake.base_url(), "/srv/print", session]);
    }
    let mut child = command
        .env("XDG_STATE_HOME", directory.path())
        .env("MARGARITA_STATE_DIR", directory.path())
        .env_remove("MARGARITA_PASSWORD")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start Margarita without a terminal");
    let exited = tokio::time::timeout(Duration::from_secs(15), async {
        while child.try_wait().expect("poll Margarita").is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if exited.is_err() {
        // The child may have exited already; a failed kill is not a test failure.
        drop(child.kill());
    }
    let output = child.wait_with_output().expect("collect output");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("only response JSON");
    assert_eq!(
        json,
        json!({"sessionID": session, "text": "first\n\nsecond"})
    );
    let state = fake.state();
    let state = state.lock().await;
    assert_eq!(state.admitted_prompts.len(), 1);
    assert_eq!(state.admitted_prompts[0]["payload"]["text"], "test prompt");
    if !discover {
        assert_eq!(
            state.config.sessions[0]["model"],
            json!({"providerID": "anthropic", "id": "claude-sonnet", "variant": "high"})
        );
    }
}

#[cfg(windows)]
fn make_private(directory: &std::path::Path, record: &std::path::Path) {
    let user = std::env::var("USERNAME").expect("Windows user");
    for path in [directory, record] {
        let output = Command::new("icacls")
            .arg(path)
            .args(["/inheritance:r", "/grant:r"])
            .arg(format!("{user}:F"))
            .output()
            .expect("set private ACL on the fake registration");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
fn make_private(_: &std::path::Path, record: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(record, std::fs::Permissions::from_mode(0o600))
        .expect("set private permissions on the fake registration");
}

#[cfg(not(any(windows, unix)))]
fn make_private(_: &std::path::Path, _: &std::path::Path) {}

/// A session whose messages have no assistant answer or idle yet, so a
/// printed prompt is admitted and then waits for the turn to finish.
fn pending_print_config() -> FakeConfig {
    FakeConfig {
        sessions: vec![json!({
            "id": "ses_print", "projectID": "prj_print", "agent": "build",
            "model": {"id": "model", "providerID": "provider"},
            "cost": 0, "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "time": {"created": 1.0, "updated": 3.0, "idle": 3.0},
            "title": "Print test", "location": {"directory": "/srv/print"}, "outcome": "succeeded"
        })],
        messages: HashMap::from([(
            "ses_print".to_owned(),
            vec![json!({
                "id": "msg_inbox_1", "type": "user", "time": {"created": 1.0},
                "text": "test prompt"
            })],
        )]),
        ..FakeConfig::default()
    }
}

async fn wait_for_admitted_prompt(fake: &FakeServer) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if !fake.state().lock().await.admitted_prompts.is_empty() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the printed prompt was not admitted"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_print_exit(
    mut child: std::process::Child,
    limit: Duration,
    what: &str,
) -> std::process::Output {
    let exited = tokio::time::timeout(limit, async {
        while child.try_wait().expect("poll Margarita").is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if exited.is_err() {
        drop(child.kill());
        drop(child.wait());
        panic!("{what}");
    }
    child.wait_with_output().expect("collect output")
}

/// Longest a failed connection may take to be reported. The grace itself is
/// about 4 seconds, and the waits these tests rule out are 30 seconds and
/// more, so this leaves room for a busy machine.
const PROMPT_REPORT_LIMIT: Duration = Duration::from_secs(20);

#[tokio::test]
async fn print_refused_address_reports_the_real_reason_promptly() {
    // Bound but never listening: connections are refused, and no other
    // test can be given the port while this socket is open.
    let refusing = tokio::net::TcpSocket::new_v4().expect("a TCP socket");
    refusing
        .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("bind a loopback port");
    let port = refusing.local_addr().expect("bound address").port();
    let directory = tempfile::tempdir().expect("temporary state");
    let started = std::time::Instant::now();
    let child = Command::new(env!("CARGO_BIN_EXE_marg"))
        .args([
            "--print",
            "test prompt",
            "--json",
            "--allow-plaintext",
            &format!("http://127.0.0.1:{port}"),
            "/srv/print",
        ])
        .env("XDG_STATE_HOME", directory.path())
        .env("MARGARITA_STATE_DIR", directory.path())
        .env_remove("MARGARITA_PASSWORD")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start Margarita without a terminal");
    let output = wait_for_print_exit(
        child,
        PROMPT_REPORT_LIMIT,
        "a refused --print address must report inside its grace, not wait 30 seconds",
    )
    .await;
    let elapsed = started.elapsed();
    assert!(
        !output.status.success(),
        "a refused address must fail the print run"
    );
    assert!(
        output.stdout.is_empty(),
        "a refusal must not write a response: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot connect"),
        "stderr uses the existing cannot-connect text: {stderr}"
    );
    assert!(
        stderr.contains("connection failed"),
        "stderr keeps the backend diagnostic: {stderr}"
    );
    assert!(
        elapsed < PROMPT_REPORT_LIMIT,
        "reported promptly: {elapsed:?}"
    );
}

#[tokio::test]
async fn print_reports_a_server_death_during_an_answer_promptly() {
    let fake = FakeServer::start(pending_print_config())
        .await
        .expect("fake service");
    let directory = tempfile::tempdir().expect("temporary state");
    let child = Command::new(env!("CARGO_BIN_EXE_marg"))
        .args([
            "--print",
            "test prompt",
            "--json",
            "--allow-plaintext",
            &fake.base_url(),
            "/srv/print",
            "ses_print",
        ])
        .env("XDG_STATE_HOME", directory.path())
        .env("MARGARITA_STATE_DIR", directory.path())
        .env_remove("MARGARITA_PASSWORD")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start Margarita without a terminal");
    wait_for_admitted_prompt(&fake).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let died_at = std::time::Instant::now();
    // The fake's shutdown aborts its accept loop but leaves an already-open
    // event stream alive, so close the stream first as a dead server would.
    let state = fake.state();
    state.disconnect_event_streams().await;
    fake.shutdown();
    let output = wait_for_print_exit(
        child,
        PROMPT_REPORT_LIMIT,
        "a server dying mid-answer must report inside its grace, not wait 600 seconds",
    )
    .await;
    let elapsed = died_at.elapsed();
    assert!(
        !output.status.success(),
        "a dead server must fail the print run"
    );
    assert!(
        output.stdout.is_empty(),
        "a failure must not write a response: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot connect"),
        "stderr uses the existing cannot-connect text: {stderr}"
    );
    assert!(
        stderr.contains("connection failed") || stderr.contains("event stream"),
        "stderr keeps the backend diagnostic: {stderr}"
    );
    assert!(
        elapsed < PROMPT_REPORT_LIMIT,
        "reported promptly after the server died: {elapsed:?}"
    );
}

#[tokio::test]
async fn print_survives_a_short_drop_that_reconnects_during_an_answer() {
    let fake = FakeServer::start(pending_print_config())
        .await
        .expect("fake service");
    let directory = tempfile::tempdir().expect("temporary state");
    let mut child = Command::new(env!("CARGO_BIN_EXE_marg"))
        .args([
            "--print",
            "test prompt",
            "--json",
            "--allow-plaintext",
            &fake.base_url(),
            "/srv/print",
            "ses_print",
        ])
        .env("XDG_STATE_HOME", directory.path())
        .env("MARGARITA_STATE_DIR", directory.path())
        .env_remove("MARGARITA_PASSWORD")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start Margarita without a terminal");
    wait_for_admitted_prompt(&fake).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    {
        let state_handle = fake.state();
        let mut state = state_handle.lock().await;
        state.config.messages.insert(
            "ses_print".to_owned(),
            vec![
                json!({
                    "id": "msg_inbox_1", "type": "user", "time": {"created": 1.0},
                    "text": "test prompt"
                }),
                json!({
                    "id": "msg_answer", "type": "assistant", "time": {"created": 2.0},
                    "agent": "build", "model": {"id": "model", "providerID": "provider"},
                    "content": [{"type": "text", "text": "after reconnect"}]
                }),
                json!({"id": "msg_idle", "type": "idle", "time": {"created": 3.0}, "outcome": "succeeded"}),
            ],
        );
    }
    fake.state().disconnect_event_streams().await;
    let exited = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if child.try_wait().expect("poll Margarita").is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if exited.is_err() {
        drop(child.kill());
        drop(child.wait());
        panic!("a short drop that reconnects must not fail the print run");
    }
    let output = child.wait_with_output().expect("collect output");
    assert!(
        output.status.success(),
        "the run finishes after the reconnect: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("only response JSON");
    assert_eq!(
        json,
        json!({"sessionID": "ses_print", "text": "after reconnect"})
    );
    fake.shutdown();
}
