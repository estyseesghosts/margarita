//! Filesystem path resolution (task I-03).
//!
//! XDG rules apply on both Linux and macOS; `~/Library` is never
//! used. Every directory is created on first use with mode `0700`
//! (see `ensure_dir_0700`).
//!
//! The public functions read the process environment. The `*_from`
//! variants take the environment (and home directory) as parameters
//! so tests can resolve paths against a fake environment without
//! mutating global state; see `docs/DECISIONS.md`.

use std::env;
use std::fmt;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

/// Directory segment used under every XDG base directory.
const APP_DIR: &str = "amaretto";

/// Maximum accepted socket path length in bytes. Unix socket paths
/// are limited to about 104 bytes on macOS and 108 on Linux, so a
/// path this long or longer is rejected rather than truncated.
const SOCKET_PATH_MAX_BYTES: usize = 100;

/// Errors from path resolution.
#[derive(Debug)]
pub enum PathError {
    /// The socket path is too long to bind.
    SocketPathTooLong {
        /// The offending path.
        path: PathBuf,
        /// Its length in bytes.
        len: usize,
    },
    /// An I/O error while creating a directory.
    Io(std::io::Error),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SocketPathTooLong { path, len } => write!(
                f,
                "socket path is {len} bytes (limit {SOCKET_PATH_MAX_BYTES}): {}",
                path.display()
            ),
            Self::Io(source) => write!(f, "path I/O error: {source}"),
        }
    }
}

impl std::error::Error for PathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SocketPathTooLong { .. } => None,
            Self::Io(source) => Some(source),
        }
    }
}

impl From<std::io::Error> for PathError {
    fn from(source: std::io::Error) -> Self {
        Self::Io(source)
    }
}

/// Returns the user's home directory (`$HOME`), if set and non-empty.
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Reads one environment variable as a non-empty string.
fn env_var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// Returns the absolute XDG variable `name`, ignoring relative or
/// empty values (per the XDG basedirectory specification).
fn xdg_var(
    get: &dyn Fn(&str) -> Option<String>,
    name: &str,
    home: Option<&Path>,
    fallback: &str,
) -> PathBuf {
    if let Some(value) = get(name) {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return path.join(APP_DIR);
        }
    }
    match home {
        Some(home) => home.join(fallback).join(APP_DIR),
        None => PathBuf::from(fallback).join(APP_DIR),
    }
}

/// Resolves the config directory: `$XDG_CONFIG_HOME/amaretto`, else
/// `~/.config/amaretto`.
#[must_use]
pub fn config_dir() -> PathBuf {
    config_dir_from(&env_var, home_dir().as_deref())
}

fn config_dir_from(get: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> PathBuf {
    xdg_var(get, "XDG_CONFIG_HOME", home, ".config")
}

/// Resolves the config file path (`<config dir>/config.json`).
#[must_use]
pub fn config_file() -> PathBuf {
    config_dir().join("config.json")
}

/// Resolves the global `AGENTS.md` path (`<config dir>/AGENTS.md`).
#[must_use]
pub fn global_agents_file() -> PathBuf {
    config_dir().join("AGENTS.md")
}

/// Resolves the default user plugin directory (`<config dir>/plugins/`).
#[must_use]
pub fn user_plugin_dir() -> PathBuf {
    config_dir().join("plugins")
}

/// Resolves the data directory: `$XDG_DATA_HOME/amaretto`, else
/// `~/.local/share/amaretto`.
#[must_use]
pub fn data_dir() -> PathBuf {
    data_dir_from(&env_var, home_dir().as_deref())
}

fn data_dir_from(get: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> PathBuf {
    xdg_var(get, "XDG_DATA_HOME", home, ".local/share")
}

/// Resolves the event-log database path (`<data dir>/amaretto.db`).
#[must_use]
pub fn db_path() -> PathBuf {
    data_dir().join("amaretto.db")
}

/// Resolves the state directory: `$XDG_STATE_HOME/amaretto`, else
/// `~/.local/state/amaretto`.
#[must_use]
pub fn state_dir() -> PathBuf {
    state_dir_from(&env_var, home_dir().as_deref())
}

fn state_dir_from(get: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> PathBuf {
    xdg_var(get, "XDG_STATE_HOME", home, ".local/state")
}

/// Resolves the fasl cache directory (`<state dir>/fasl-cache`).
#[must_use]
pub fn fasl_cache_dir() -> PathBuf {
    state_dir().join("fasl-cache")
}

/// Resolves the log directory (`<state dir>/logs`).
#[must_use]
pub fn log_dir() -> PathBuf {
    state_dir().join("logs")
}

/// Resolves the daemon log path (`<state dir>/logs/amaretto-daemon.log`).
#[must_use]
pub fn daemon_log_path() -> PathBuf {
    log_dir().join("amaretto-daemon.log")
}

/// Resolves one core's log path (`<state dir>/logs/core-<session_id>.log`).
#[must_use]
pub fn core_log_path(session_id: &str) -> PathBuf {
    log_dir().join(format!("core-{session_id}.log"))
}

/// Resolves the client log path (`<state dir>/logs/client.log`, task
/// I-12; used only when `AMARETTO_LOG` is set).
#[must_use]
pub fn client_log_path() -> PathBuf {
    log_dir().join("client.log")
}

/// Resolves the single-instance lock file (`<state dir>/amaretto-daemon.lock`).
#[must_use]
pub fn lock_path() -> PathBuf {
    state_dir().join("amaretto-daemon.lock")
}

/// Resolves the daemon socket path:
/// `$XDG_RUNTIME_DIR/amaretto/amaretto-daemon.sock` when
/// `XDG_RUNTIME_DIR` is set, absolute and a directory, else
/// `<state dir>/run/amaretto-daemon.sock`.
///
/// # Errors
///
/// Returns [`PathError::SocketPathTooLong`] when the result is 100
/// bytes or longer; the path is never truncated.
pub fn socket_path() -> Result<PathBuf, PathError> {
    socket_path_from(&env_var, home_dir().as_deref(), Path::is_dir)
}

fn socket_path_from(
    get: &dyn Fn(&str) -> Option<String>,
    home: Option<&Path>,
    is_dir: fn(&Path) -> bool,
) -> Result<PathBuf, PathError> {
    let path = match get("XDG_RUNTIME_DIR") {
        // Absolute only, like every other XDG variable: a relative
        // runtime dir resolves against each process's cwd, so the
        // daemon and a client in different cwds would bind and
        // connect different sockets (and autostart a second daemon).
        Some(runtime) if Path::new(&runtime).is_absolute() && is_dir(Path::new(&runtime)) => {
            PathBuf::from(runtime)
                .join(APP_DIR)
                .join("amaretto-daemon.sock")
        }
        _ => state_dir_from(get, home)
            .join("run")
            .join("amaretto-daemon.sock"),
    };
    let len = path.as_os_str().len();
    if len >= SOCKET_PATH_MAX_BYTES {
        return Err(PathError::SocketPathTooLong { path, len });
    }
    Ok(path)
}

/// Creates `path` (and any missing parents) with mode `0700`.
/// Only directories created here get `0700`: an existing
/// directory is left alone, mode and all, so a pre-created
/// `0755` state dir stays `0755` (the unit test pins this).
/// # Errors
///
/// Returns [`PathError::Io`] when `path` is empty, or when a directory
/// cannot be created or its mode cannot be set.
pub fn ensure_dir_0700(path: &Path) -> Result<(), PathError> {
    if path.as_os_str().is_empty() {
        return Err(PathError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty directory path",
        )));
    }
    // Collect the missing tail, then create from the nearest
    // existing ancestor downwards so every new directory gets 0700
    // regardless of the process umask.
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut current: Option<&Path> = Some(path);
    while let Some(dir) = current {
        if dir.exists() {
            break;
        }
        missing.push(dir.to_path_buf());
        current = dir.parent();
    }
    for dir in missing.iter().rev() {
        match fs::create_dir(dir) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
                }
            }
            // A concurrent creator (another amaretto process
            // autostarting at the same moment, or a racing
            // daemon) won this component between the exists()
            // check above and create_dir. That is success, not
            // failure: the winner creates it 0700. A non-directory
            // at the path is a real error and propagates.
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => {}
            Err(err) => return Err(PathError::Io(err)),
        }
    }
    Ok(())
}

/// Expands a leading `~/` (or a bare `~`) using [`home_dir`].
/// Other paths are returned unchanged.
#[must_use]
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

/// Resolves the core command to spawn (task I-03, "Core command"):
///
/// 1. `$AMARETTO_CORE_COMMAND`, split on whitespace;
/// 2. the `core_command` config value (array of strings);
/// 3. `amaretto-core` next to the running daemon executable.
///
/// `config_command` is the config value; `exe_path` is the daemon
/// executable path. An empty config value falls through to the
/// exe-dir default; the result is never empty.
#[must_use]
pub fn resolve_core_command_with(
    config_command: Option<&[String]>,
    exe_path: &Path,
) -> Vec<String> {
    resolve_core_command_from(&env_var, config_command, exe_path)
}

fn resolve_core_command_from(
    get: &dyn Fn(&str) -> Option<String>,
    config_command: Option<&[String]>,
    exe_path: &Path,
) -> Vec<String> {
    if let Some(value) = get("AMARETTO_CORE_COMMAND") {
        let parts: Vec<String> = value.split_whitespace().map(ToOwned::to_owned).collect();
        if !parts.is_empty() {
            return parts;
        }
    }
    if let Some(command) = config_command
        && !command.is_empty()
    {
        return command.to_vec();
    }
    let dir = exe_path.parent().unwrap_or_else(|| Path::new(""));
    vec![dir.join("amaretto-core").to_string_lossy().into_owned()]
}

/// Resolves the core command using the current executable's directory.
#[must_use]
pub fn resolve_core_command(config_command: Option<&[String]>) -> Vec<String> {
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("amaretto-daemon"));
    resolve_core_command_with(config_command, &exe)
}

/// Lexically normalises a path: drops `.` and empty segments, pops on
/// `..` (never above the root for absolute paths). No filesystem
/// access. Used by the Lisp-side path rules' Rust counterparts and
/// by tests of the same algorithm.
#[must_use]
pub fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => out.push(Path::new("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                // Pop a normal segment. On an absolute path or
                // when the last segment is itself a leading
                // "..", there is nothing to pop: absolute paths
                // stay at the root, relative paths keep the
                // ".." (dropping it turned ../x into x).
                match out.components().next_back() {
                    Some(Component::Normal(_)) => {
                        out.pop();
                    }
                    Some(Component::ParentDir) | None if !out.is_absolute() => {
                        out.push("..");
                    }
                    _ => {}
                }
            }
            Component::Normal(part) => out.push(part),
            Component::Prefix(_) => {}
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn xdg_vars_win_over_home_fallbacks() {
        let get = env_of(&[
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_STATE_HOME", "/xdg/state"),
        ]);
        let home = Path::new("/home/u");
        assert_eq!(
            config_dir_from(&get, Some(home)),
            PathBuf::from("/xdg/config/amaretto")
        );
        assert_eq!(
            data_dir_from(&get, Some(home)),
            PathBuf::from("/xdg/data/amaretto")
        );
        assert_eq!(
            state_dir_from(&get, Some(home)),
            PathBuf::from("/xdg/state/amaretto")
        );
    }

    #[test]
    fn home_fallbacks_match_the_table() {
        let get = env_of(&[]);
        let home = Path::new("/home/u");
        assert_eq!(
            config_dir_from(&get, Some(home)),
            PathBuf::from("/home/u/.config/amaretto")
        );
        assert_eq!(
            data_dir_from(&get, Some(home)),
            PathBuf::from("/home/u/.local/share/amaretto")
        );
        assert_eq!(
            state_dir_from(&get, Some(home)),
            PathBuf::from("/home/u/.local/state/amaretto")
        );
    }

    #[test]
    fn relative_xdg_values_are_ignored() {
        let get = env_of(&[("XDG_CONFIG_HOME", "relative/config")]);
        assert_eq!(
            config_dir_from(&get, Some(Path::new("/home/u"))),
            PathBuf::from("/home/u/.config/amaretto")
        );
    }

    #[test]
    fn derived_paths_match_the_table() {
        let get = env_of(&[("XDG_STATE_HOME", "/xdg/state")]);
        let state = state_dir_from(&get, Some(Path::new("/home/u")));
        assert_eq!(
            state.join("logs").join("amaretto-daemon.log"),
            PathBuf::from("/xdg/state/amaretto/logs/amaretto-daemon.log")
        );
        assert_eq!(
            state
                .join("amaretto-daemon.lock")
                .file_name()
                .unwrap_or_default(),
            "amaretto-daemon.lock"
        );
    }

    #[test]
    fn socket_prefers_existing_runtime_dir() {
        let get = env_of(&[("XDG_RUNTIME_DIR", "/run/user/1000")]);
        let always_dir = |_: &Path| true;
        let path = socket_path_from(&get, Some(Path::new("/home/u")), always_dir)
            .expect("short socket path");
        assert_eq!(
            path,
            PathBuf::from("/run/user/1000/amaretto/amaretto-daemon.sock")
        );
    }

    #[test]
    fn relative_runtime_dir_is_ignored() {
        // Regression (b5 P2): a relative XDG_RUNTIME_DIR was
        // accepted when it existed, yielding a cwd-relative
        // socket path other XDG vars would reject.
        let home = Path::new("/home/u");
        let get = env_of(&[("XDG_RUNTIME_DIR", "relative/runtime")]);
        let always_dir = |_: &Path| true;
        let path = socket_path_from(&get, Some(home), always_dir).expect("short socket path");
        assert_eq!(
            path,
            PathBuf::from("/home/u/.local/state/amaretto/run/amaretto-daemon.sock")
        );
    }

    #[test]
    fn socket_falls_back_to_state_run_dir() {
        let home = Path::new("/home/u");
        let get = env_of(&[("XDG_RUNTIME_DIR", "/definitely/not/a/dir")]);
        let never_dir = |_: &Path| false;
        let path = socket_path_from(&get, Some(home), never_dir).expect("short socket path");
        assert_eq!(
            path,
            PathBuf::from("/home/u/.local/state/amaretto/run/amaretto-daemon.sock")
        );
        let unset = env_of(&[]);
        let path = socket_path_from(&unset, Some(home), never_dir).expect("short socket path");
        assert_eq!(
            path,
            PathBuf::from("/home/u/.local/state/amaretto/run/amaretto-daemon.sock")
        );
    }

    #[test]
    fn socket_path_too_long_is_an_error_not_truncation() {
        let long = format!("/{}", "x".repeat(120));
        let pairs = [("XDG_RUNTIME_DIR", long.as_str())];
        let get = env_of(&pairs);
        let always_dir = |_: &Path| true;
        let err = socket_path_from(&get, Some(Path::new("/home/u")), always_dir)
            .expect_err("overlong socket path must be refused");
        match err {
            PathError::SocketPathTooLong { len, .. } => {
                assert!(len >= 100, "len was {len}");
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn ensure_dir_0700_creates_parents_with_mode_0700() {
        let base = std::env::temp_dir().join(format!("amaretto-paths-test-{}", std::process::id()));
        let target = base.join("a/b/c");
        drop(fs::remove_dir_all(&base));
        ensure_dir_0700(&target).expect("create nested dirs");
        for dir in [&base, &base.join("a"), &base.join("a/b"), &target] {
            let mode = fs::metadata(dir).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "mode of {} was {mode:o}", dir.display());
        }
        // Idempotent on an existing directory.
        ensure_dir_0700(&target).expect("existing dir is fine");
        drop(fs::remove_dir_all(&base));
    }

    #[cfg(unix)]
    #[test]
    fn ensure_dir_0700_leaves_existing_dirs_alone() {
        // Pins the documented behaviour: directories created here
        // get 0700; a pre-existing directory keeps its mode.
        let base =
            std::env::temp_dir().join(format!("amaretto-paths-existing-{}", std::process::id()));
        let target = base.join("precreated");
        drop(fs::remove_dir_all(&base));
        fs::create_dir_all(&target).expect("precreate");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod 0755");
        ensure_dir_0700(&target).expect("existing dir is fine");
        let mode = fs::metadata(&target)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755, "existing dir mode must be left alone");
        drop(fs::remove_dir_all(&base));
    }

    #[test]
    fn ensure_dir_0700_tolerates_concurrent_creators() {
        // Regression (IN, autostart race): five `amaretto daemon
        // start` clients racing on a fresh state dir all call
        // this for the same nested path; the exists() check and
        // create_dir must not turn the losers into failures
        // (callers ignored the error and then failed to open
        // the daemon log with ENOENT).
        for round in 0..25 {
            let base = std::env::temp_dir().join(format!(
                "amaretto-paths-race-{}-{round}",
                std::process::id()
            ));
            drop(fs::remove_dir_all(&base));
            let target = base.join("state/amaretto/logs");
            let results: Vec<Result<(), PathError>> = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for _ in 0..8 {
                    let target = target.clone();
                    handles.push(scope.spawn(move || ensure_dir_0700(&target)));
                }
                handles
                    .into_iter()
                    .map(|handle| handle.join().expect("thread"))
                    .collect()
            });
            for result in &results {
                assert!(result.is_ok(), "round {round}: {result:?}");
            }
            assert!(target.is_dir(), "round {round}: target exists");
            drop(fs::remove_dir_all(&base));
        }
    }

    #[test]
    fn core_command_precedence_env_over_config_over_exe_dir() {
        let exe = Path::new("/opt/amaretto/bin/amaretto-daemon");
        let config = vec!["/from/config/core".to_owned()];

        let env_cmd = env_of(&[("AMARETTO_CORE_COMMAND", "sbcl --load x.lisp")]);
        assert_eq!(
            resolve_core_command_from(&env_cmd, Some(&config), exe),
            vec!["sbcl".to_owned(), "--load".to_owned(), "x.lisp".to_owned()]
        );

        let no_env = env_of(&[]);
        assert_eq!(
            resolve_core_command_from(&no_env, Some(&config), exe),
            vec!["/from/config/core".to_owned()]
        );
        assert_eq!(
            resolve_core_command_from(&no_env, None, exe),
            vec!["/opt/amaretto/bin/amaretto-core".to_owned()]
        );
    }

    #[test]
    fn normalize_lexically_handles_dots() {
        assert_eq!(
            normalize_lexically(Path::new("/a/./b/../c/")),
            PathBuf::from("/a/c")
        );
        assert_eq!(normalize_lexically(Path::new("/../x")), PathBuf::from("/x"));
        // Relative paths keep leading ".." segments: popping an
        // empty buffer used to turn ../x into x (b5 P3).
        assert_eq!(
            normalize_lexically(Path::new("../x")),
            PathBuf::from("../x")
        );
        assert_eq!(
            normalize_lexically(Path::new("a/../../x")),
            PathBuf::from("../x")
        );
        assert_eq!(
            normalize_lexically(Path::new("../../x")),
            PathBuf::from("../../x")
        );
        assert_eq!(
            normalize_lexically(Path::new("a/../..")),
            PathBuf::from("..")
        );
        assert_eq!(normalize_lexically(Path::new("a/..")), PathBuf::from("."));
    }
}
