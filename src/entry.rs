//! The terminal client entry point: argument parsing, server startup, and the terminal loop, moved verbatim from `lib.rs`.

use super::app;
use super::cli;
use super::config;
use super::print;
use super::startup;
use crate::print::Output;
use crate::service::ClientService;
use crate::startup::Locality;
use crate::startup::Primary;
use anyhow::Context;
use anyhow::Result;
use crossterm::event::DisableBracketedPaste;
use crossterm::event::DisableMouseCapture;
use crossterm::event::EnableBracketedPaste;
use crossterm::event::EnableMouseCapture;
use identity::LocationKey;
use identity::ServerId;
use identity::SessionKey;
use profiles::Credential;
use profiles::SecretString;
use profiles::ServerEndpoint;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use storage_redb::StorageConfig;
use tokio::runtime::Handle;
use uuid::Uuid;

pub(super) const USAGE: &str = "\
Usage: marg [options] [<prompt>]
       marg [options] <server-url> <server-directory> [session-id]
       marg --pair <link-or-url>
       marg --unpair <saved-profile>

  -m, --model <provider/model[#variant]>  Select the model at the target
  -r, --resume <session-id>              Open an exact session
  -c, --continue                        Open the latest session in the directory
  -p, --print                           Print the response to a prompt and exit
      --json                            Print JSON (requires --print)
      --overview                        Open the session overview
      --server <url> --cwd <directory>   Attach to an explicit OpenCode server and path
      --also <url>                      Add a server to the overview
      --profile <name|id>               Open a saved profile (repeatable)
      --harness <opencode|codex|amaretto>
                                      Select the saved profile family. With amaretto
                                      and no --profile, attach to the running daemon
                                      at its default socket if no saved profile exists
      --pair <link-or-url>              Pair an OpenCode server, then exit
      --unpair <name|id>                Forget a saved profile, then exit
      --allow-plaintext                 Permit non-TLS remote connections
  -h, --help                            Show this help
  -v, --version                         Show the version

marg -m opencode/deepseek-4.1#high \"my prompt here\"
marg --profile Work \"continue where we stopped\"
marg --harness codex --cwd C:\\src\\project
marg --harness amaretto --profile X
marg --harness amaretto

Without --server, --profile or --harness, attach to the registered local
OpenCode service and use the current directory.
Saved profiles are shared with Sandcat; set MARGARITA_PROFILE_DB to use another
profile database. The backend family comes from the saved profile, never from a
model or provider name.
With --harness amaretto and no --profile, marg uses the running Amaretto daemon
when no saved Amaretto profile exists. It never starts the daemon: when none is
running, it names the default socket it checked and explains how to start the
daemon or create/pair a saved profile.
Set MARGARITA_PASSWORD and optionally MARGARITA_USERNAME for Basic authentication.
Set MARGARITA_STATE_DIR to override the local state directory.";

pub(super) const PRINT_UNSUPPORTED_MESSAGE: &str = "--print and --json are not supported for Codex and Amaretto profiles; omit --print to open the interactive terminal";

/// How the primary connection was selected.
pub(super) enum Selection {
    /// Saved profiles from the shared profile database, primary first.
    Saved {
        primary: startup::SavedProfile,
        extras: Vec<startup::SavedProfile>,
    },
    /// Explicit OpenCode endpoints from `--server` and `--also`.
    Explicit {
        primary: Primary,
        extras: Vec<(ServerId, ServerEndpoint)>,
    },
}

impl Selection {
    pub(super) fn server(&self) -> ServerId {
        match self {
            Self::Saved { primary, .. } => primary.server,
            Self::Explicit { primary, .. } => endpoint_id(&primary.endpoint),
        }
    }

    /// Whether print mode may run for this selection.
    ///
    /// Only OpenCode supports it for now. Codex and Amaretto profiles are
    /// interactive-only, whatever else they can do in the terminal.
    pub(super) fn supports_print(&self) -> bool {
        match self {
            Self::Saved { primary, extras } => {
                primary.harness == storage_redb::HarnessKind::OpenCode
                    && extras
                        .iter()
                        .all(|extra| extra.harness == storage_redb::HarnessKind::OpenCode)
            }
            Self::Explicit { .. } => true,
        }
    }
}

/// Runs the Margarita terminal client with the arguments from the process.
///
/// # Errors
///
/// Returns an error when argument parsing, server startup, or the terminal loop fails.
///
/// # Panics
///
/// Panics only if the Tokio runtime cannot be built.
#[tokio::main]
pub async fn run() -> Result<()> {
    let launch = match cli::parse(env::args().skip(1))? {
        cli::Command::Help => {
            println!("{USAGE}");
            return Ok(());
        }
        cli::Command::Version => {
            println!("marg {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        cli::Command::Pair { input, security } => {
            let profiles = startup::SavedProfiles::open()?;
            let outcome = profiles.pair(&input, security).await?;
            println!(
                "Paired {} (OpenCode {}).",
                outcome.resolved.endpoint().base(),
                outcome.version
            );
            return Ok(());
        }
        cli::Command::Unpair { name } => {
            let profiles = startup::SavedProfiles::open()?;
            let server = profiles.unpair(&name)?;
            println!("Removed the saved profile {name} ({server}).");
            return Ok(());
        }
        cli::Command::Run(launch) => launch,
    };

    let mut startup_notice = None;
    // The config file heals itself; what it reports goes to the startup notice.
    let loaded =
        config::config_file().map_or_else(config::Loaded::defaults, |path| config::load(&path));
    margarita_ui::theme::set_accent(loaded.accent);
    let config_notice = (!loaded.notices.is_empty()).then(|| loaded.notices.join(" "));
    let selection = if launch.uses_saved_profiles() {
        // Resolving probes Amaretto sockets with blocking I/O; run it on
        // a blocking thread so a dead socket cannot park a Tokio worker
        // for the probe timeout on every saved profile.
        let names = launch.profiles.clone();
        let harness = launch.harness;
        let (notice, selection) = tokio::task::spawn_blocking(move || -> Result<_> {
            let profiles = startup::SavedProfiles::open()?;
            let mut resolved = profiles.resolve(&names, harness)?;
            let notice = resolved.iter().find_map(|profile| profile.notice.clone());
            let primary = resolved.remove(0);
            if !primary.ephemeral {
                profiles.select(primary.server)?;
            }
            Ok((
                notice,
                Selection::Saved {
                    primary,
                    extras: resolved,
                },
            ))
        })
        .await
        .context("the profile resolution task panicked")??;
        startup_notice = notice;
        selection
    } else {
        let primary = Primary::resolve(launch.server.as_deref(), launch.security)?;
        let mut extras = Vec::with_capacity(launch.additional.len());
        let mut seen = BTreeSet::from([endpoint_id(&primary.endpoint)]);
        for url in &launch.additional {
            let endpoint = ServerEndpoint::parse(url, launch.security)?;
            let id = endpoint_id(&endpoint);
            anyhow::ensure!(
                seen.insert(id),
                "an OpenCode endpoint was supplied more than once"
            );
            extras.push((id, endpoint));
        }
        Selection::Explicit { primary, extras }
    };
    anyhow::ensure!(
        launch.mode == cli::Mode::Interactive || selection.supports_print(),
        "{PRINT_UNSUPPORTED_MESSAGE}"
    );

    // Only the primary profile decides whether the target directory is a
    // server spelling or a local path; an extra saved remote profile must
    // not force remote semantics onto a local primary.
    let remote = match &selection {
        Selection::Saved { primary, .. } => primary_is_remote(primary.locality),
        Selection::Explicit { .. } => launch.server.is_some(),
    };
    let location = startup::location(
        if remote {
            Locality::Remote
        } else {
            Locality::Local
        },
        launch.directory.as_deref(),
    )?;
    let server_id = selection.server();
    let session = match &launch.target {
        cli::Target::Resume { id, .. } => Some(SessionKey::new(server_id, id.clone())),
        _ => None,
    };
    let directory = state_directory()?;
    fs::create_dir_all(&directory).context("create Margarita state directory")?;
    let mut service = ClientService::try_new(
        directory.join(format!("{server_id}.redb")),
        StorageConfig::default(),
        Handle::current(),
    )?;
    match selection {
        Selection::Saved { primary, extras } => {
            service.register_connector(
                primary.server,
                primary.connector,
                session.clone(),
                primary.locality,
            )?;
            for extra in extras {
                service.register_connector(extra.server, extra.connector, None, extra.locality)?;
            }
        }
        Selection::Explicit { primary, extras } => {
            service.register_server(
                server_id,
                primary.endpoint,
                primary.credential,
                session.clone(),
                primary.locality,
            )?;
            for (id, endpoint) in extras {
                // Extras get the same env-derived Basic credential as the
                // primary explicit endpoint, instead of always failing an
                // auth-protected server as unauthorized.
                service.register_server(
                    id,
                    endpoint,
                    env_credential(),
                    None,
                    client_core::ServerLocality::Remote,
                )?;
            }
        }
    }

    let storage = service.storage();
    let launch_mode = launch.mode;
    let result = async {
        let mut session = session;
        let (prompt, overview) = match launch.target {
            cli::Target::New { prompt } | cli::Target::Resume { prompt, .. } => (prompt, false),
            cli::Target::Continue { prompt } => {
                session = Some(service.continue_session(server_id, &location).await?);
                (prompt, false)
            }
            cli::Target::Overview => (None, true),
        };
        let model = launch.model.map(|choice| harness_api::ModelRef {
            provider_id: choice.provider,
            id: choice.model,
            variant: choice.variant,
        });
        let model_location = if let Some(session) = &session {
            let snapshot = service.ready_snapshot(server_id).await?;
            let summary = snapshot
                .sessions
                .iter()
                .find(|item| &item.key == session)
                .with_context(|| {
                    format!("session {session} is unavailable on the selected server")
                })?;
            LocationKey::try_new(summary.location.clone())?
        } else {
            if prompt.is_some() && launch_mode == cli::Mode::Interactive {
                service.ready_snapshot(server_id).await?;
            }
            location.clone()
        };
        if let Some(model) = &model {
            service
                .validate_launch_model(server_id, &model_location, model)
                .await?;
        }
        let launch = startup::Conversation {
            session,
            model,
            prompt,
            overview,
            notice: startup_notice.or(config_notice),
        };
        match launch_mode {
            cli::Mode::Interactive => {
                run_terminal(&mut service, server_id, location, launch, storage).await
            }
            cli::Mode::Text | cli::Mode::Json => {
                print::run(
                    &mut service,
                    server_id,
                    location,
                    launch,
                    if launch_mode == cli::Mode::Json {
                        Output::Json
                    } else {
                        Output::Text
                    },
                )
                .await
            }
        }
    }
    .await;
    let shutdown = service.shutdown().await;
    let (result, shutdown_error) = combine_run_and_shutdown(result, shutdown);
    if let Some(error) = shutdown_error {
        crate::log::append(&format!("shutdown failed after the run failed: {error}"));
    }
    result
}

/// Combines the run outcome with the shutdown outcome without discarding
/// either: a shutdown failure is always returned alongside (as the
/// secondary error) so the caller can report it even when the run
/// already failed, instead of Result::and dropping it.
pub(super) fn combine_run_and_shutdown<T>(
    result: Result<()>,
    shutdown: Result<T>,
) -> (Result<()>, Option<anyhow::Error>) {
    match (result, shutdown) {
        (Err(run_error), Err(shutdown_error)) => (Err(run_error), Some(shutdown_error)),
        (run_result, shutdown_result) => (run_result.and(shutdown_result.map(|_| ())), None),
    }
}

pub(super) fn primary_is_remote(locality: client_core::ServerLocality) -> bool {
    locality == client_core::ServerLocality::Remote
}

/// The Basic credential named by the environment, for explicit endpoints.
pub(super) fn env_credential() -> Option<Credential> {
    credential_from_password(
        env::var("MARGARITA_PASSWORD").ok(),
        env::var("MARGARITA_USERNAME").ok(),
    )
}

pub(super) fn credential_from_password(
    password: Option<String>,
    username: Option<String>,
) -> Option<Credential> {
    password.map(|password| Credential::Basic {
        username: username.unwrap_or_else(|| "opencode".to_owned()),
        password: SecretString::new(password),
    })
}

pub(super) fn endpoint_id(endpoint: &ServerEndpoint) -> ServerId {
    ServerId::from_uuid(Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        endpoint.base().as_str().as_bytes(),
    ))
}

pub(crate) fn state_directory() -> Result<PathBuf> {
    if let Some(directory) = env::var_os("MARGARITA_STATE_DIR") {
        return startup::require_absolute_path(PathBuf::from(directory), "MARGARITA_STATE_DIR");
    }
    if cfg!(windows) {
        let base =
            env::var_os("LOCALAPPDATA").context("set LOCALAPPDATA or MARGARITA_STATE_DIR")?;
        return startup::require_absolute_path(PathBuf::from(base), "LOCALAPPDATA")
            .map(|path| path.join("margarita"));
    }
    if let Some(base) = env::var_os("XDG_STATE_HOME") {
        return startup::require_absolute_path(PathBuf::from(base), "XDG_STATE_HOME")
            .map(|path| path.join("margarita"));
    }
    let home = env::var_os("HOME").context("set XDG_STATE_HOME, HOME, or MARGARITA_STATE_DIR")?;
    startup::require_absolute_path(PathBuf::from(home), "HOME")
        .map(|path| path.join(".local/state").join("margarita"))
}

pub(super) async fn run_terminal(
    service: &mut ClientService,
    server: ServerId,
    location: LocationKey,
    launch: startup::Conversation,
    storage: storage_redb::StorageHandle,
) -> Result<()> {
    let mut terminal = ratatui::try_init().context("initialize terminal")?;
    // The guard must exist before any fallible terminal setup below, so an
    // early `?` still leaves raw mode and the alternate screen.
    let mut guard = TerminalGuard {
        writer: io::stdout(),
        enhanced: false,
        restore: Some(Box::new(|| {
            // Restoration runs during teardown, where there is no caller to report a failure to.
            drop(ratatui::try_restore());
        })),
    };
    // Log panics, then still run ratatui's restore hook so the shell
    // stays usable after a crash.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map_or_else(|| "unknown location".to_owned(), |at| at.to_string());
        crate::log::append(&format!("panic at {location}: {info}"));
        previous_hook(info);
    }));
    crossterm::execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
    // Ask supporting terminals to disambiguate Shift+Enter from Enter.
    // Windows reports modifiers via the console API and supports_query
    // returns false there, so nothing changes on Windows.
    let enhanced = matches!(
        crossterm::terminal::supports_keyboard_enhancement(),
        Ok(true)
    );
    if enhanced {
        push_keyboard_enhancement(&mut guard)?;
    }
    #[cfg(unix)]
    let signals = Some(
        crate::signals::TerminalSignals::install(enhanced).context("install signal handlers")?,
    );
    #[cfg(not(unix))]
    let signals = None;
    let attachments = state_directory()?.join("attachments");
    let result = app::run(
        &mut terminal,
        service,
        server,
        location,
        launch,
        storage,
        attachments,
        signals,
    )
    .await;
    drop(guard);
    result
}

/// Records the push on the guard before writing it, so a write that lands
/// but fails to flush still pops the flags on drop instead of leaking
/// them into the shell. The caller still propagates the write error;
/// the guard's drop is what repairs the terminal.
pub(super) fn push_keyboard_enhancement<W: io::Write>(
    guard: &mut TerminalGuard<W>,
) -> io::Result<()> {
    guard.enhanced = true;
    crossterm::execute!(
        guard.writer,
        crossterm::event::PushKeyboardEnhancementFlags(
            crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
        )
    )
}

pub(super) struct TerminalGuard<W: io::Write> {
    pub(super) writer: W,
    pub(super) enhanced: bool,
    pub(super) restore: Option<Box<dyn FnOnce()>>,
}

/// Whether the terminal accepted the keyboard enhancement flags at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyboardEnhancement {
    Enhanced,
    Unenhanced,
}

/// The teardown sequences Margarita owns, written to `writer` on drop:
/// pop the keyboard enhancement flags it pushed, then disable mouse
/// capture and bracketed paste. The alternate-screen / raw-mode half
/// is ratatui's (`try_restore`), run by the guard's restore closure.
pub(super) fn write_restore_sequences(writer: &mut impl io::Write, enhanced: KeyboardEnhancement) {
    let enhanced = enhanced == KeyboardEnhancement::Enhanced;
    if enhanced {
        // Best-effort: a failed terminal write during restore has no caller to report it to.
        drop(crossterm::execute!(
            writer,
            crossterm::event::PopKeyboardEnhancementFlags
        ));
    }
    // Best-effort: a failed terminal write during restore has no caller to report it to.
    drop(crossterm::execute!(
        writer,
        DisableMouseCapture,
        DisableBracketedPaste
    ));
}

/// Restores the terminal the way a normal exit does: pop the keyboard
/// enhancement flags, disable mouse capture and bracketed paste, then run
/// `restore` for the alternate screen and raw mode. Signal handling calls
/// this same function so both exits leave the terminal in one state.
pub(crate) fn restore_terminal<W: io::Write>(
    writer: &mut W,
    enhanced: bool,
    restore: impl FnOnce(),
) {
    write_restore_sequences(
        writer,
        if enhanced {
            KeyboardEnhancement::Enhanced
        } else {
            KeyboardEnhancement::Unenhanced
        },
    );
    restore();
}

impl<W: io::Write> Drop for TerminalGuard<W> {
    fn drop(&mut self) {
        let restore = self.restore.take();
        restore_terminal(&mut self.writer, self.enhanced, || {
            if let Some(restore) = restore {
                restore();
            }
        });
    }
}
