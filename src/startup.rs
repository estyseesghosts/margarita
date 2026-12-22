//! Select the primary OpenCode endpoint without managing the service process.

use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use harness_api::Connector;
use harness_api::ModelRef;
use identity::LocationKey;
use identity::ServerId;
use identity::SessionKey;
use platform_api::SecretStore;
use storage_redb::HarnessKind;
use storage_redb::Store;

use anyhow::Context;

use anyhow::Result;
use client_core::ServerLocality;
use platform_api::ServiceChannel;
use platform_api::ServiceRegistrationFile;
use profiles::Credential;
use profiles::SecretString;
use profiles::ServerEndpoint;
use profiles::TransportSecurity;

/// The `MARGARITA_PASSWORD` value, if set. An absent variable is
/// simply no password; a non-Unicode value is a configuration
/// error named here, not a silent credential-less client.
fn margarita_password() -> Result<Option<SecretString>> {
    password_from_env_result(env::var("MARGARITA_PASSWORD"))
}

fn password_from_env_result(
    value: std::result::Result<String, env::VarError>,
) -> Result<Option<SecretString>> {
    match value {
        Ok(password) => Ok(Some(SecretString::new(password))),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => {
            anyhow::bail!("MARGARITA_PASSWORD is set but is not valid Unicode; set it to a text password or unset it")
        }
    }
}

pub(crate) struct Conversation {
    pub(crate) session: Option<SessionKey>,
    pub(crate) model: Option<ModelRef>,
    pub(crate) prompt: Option<String>,
    pub(crate) overview: bool,
    /// Shown once in the status row when startup chose a different daemon.
    pub(crate) notice: Option<String>,
}

/// Whether the directory is on a remote server or on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Locality {
    Remote,
    Local,
}

pub(crate) fn location(remote: Locality, directory: Option<&str>) -> Result<LocationKey> {
    let remote = remote == Locality::Remote;
    if remote {
        return Ok(LocationKey::try_new(
            directory.context("pass a server directory with --cwd")?,
        )?);
    }
    let current = || env::current_dir().context("read the current directory");
    let path = match directory.map(PathBuf::from) {
        Some(path) if path.is_absolute() => normalize_path(&path),
        Some(path) => normalize_path(&current()?.join(path)),
        None => current()?,
    };
    let path = path
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("the current directory isn't valid UTF-8; pass --cwd"))?;
    Ok(LocationKey::try_new(path)?)
}

/// Lexically collapses `.` and `..` components and drops any
/// trailing separator, so a `--cwd` spelled `sub/../` or `.`
/// lands on the plain directory the server catalog keys on. The
/// path need not exist: components are resolved without touching
/// the filesystem, and a `..` at the root stays at the root.
fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // At the root a `..` goes nowhere; in an empty
                // relative path it is kept, as `..` components are.
                if normalized.as_os_str() == "/" {
                    // stay at the root
                } else if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }
    normalized
}

pub(crate) struct Primary {
    pub endpoint: ServerEndpoint,
    pub credential: Option<Credential>,
    pub locality: ServerLocality,
}

impl Primary {
    pub(crate) fn resolve(url: Option<&str>, security: TransportSecurity) -> Result<Self> {
        if let Some(url) = url {
            let endpoint = ServerEndpoint::parse(url, security)?;
            let credential = margarita_password()?.map(|password| Credential::Basic {
                username: env::var("MARGARITA_USERNAME").unwrap_or_else(|_| "opencode".to_owned()),
                password,
            });
            return Ok(Self {
                endpoint,
                credential,
                locality: ServerLocality::Remote,
            });
        }
        let state_home = platform_api::state_home()?;
        anyhow::ensure!(
            state_home.is_absolute(),
            "the XDG state directory {} is relative; the XDG basedirectory specification requires absolute paths, so set an absolute XDG_STATE_HOME or HOME",
            state_home.display()
        );
        Self::discover(&state_home, security)
    }

    fn discover(state_home: &Path, security: TransportSecurity) -> Result<Self> {
        Self::from_candidates(
            [ServiceChannel::Default, ServiceChannel::Local]
                .into_iter()
                .map(|channel| {
                    let file = ServiceRegistrationFile::new(state_home, channel);
                    file.read().with_context(|| {
                        format!(
                            "read the local OpenCode registration at {}",
                            file.path().display()
                        )
                    })
                }),
            security,
        )
    }

    fn from_candidates(
        candidates: impl Iterator<Item = Result<Option<platform_api::ServiceRegistration>>>,
        security: TransportSecurity,
    ) -> Result<Self> {
        // A malformed Default registration must not block the Local
        // fallback: record each failure, keep trying the remaining
        // channels, and report the recorded failures only when no
        // channel produced a usable endpoint.
        let mut errors: Vec<anyhow::Error> = Vec::new();
        for service in candidates {
            let service = match service {
                Ok(Some(service)) => service,
                Ok(None) => continue,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
            let endpoint = match discovered_endpoint(service.url().as_str(), security) {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
            let credential = service
                .password()
                .cloned()
                .map(|password| Credential::Basic {
                    username: "opencode".to_owned(),
                    password,
                });
            return Ok(Self {
                endpoint,
                credential,
                locality: ServerLocality::Local,
            });
        }
        match errors.len() {
            0 => anyhow::bail!("No local OpenCode service is registered. Check `opencode service status` or pass --server <url>."),
            1 => Err(errors.pop().expect("one recorded error")),
            _ => {
                let messages = errors
                    .iter()
                    .map(|error| format!("{error:#}"))
                    .collect::<Vec<_>>();
                anyhow::bail!("no usable local OpenCode registration: {}", messages.join("; also "))
            }
        }
    }
}

/// Parses a discovered registration's endpoint under the caller's
/// transport security. Discovery is local, so a loopback plaintext
/// endpoint (the normal `opencode service` shape) is accepted; a
/// non-loopback plaintext endpoint is refused unless the caller
/// passed `--allow-plaintext`, exactly as an explicit URL is.
fn discovered_endpoint(url: &str, security: TransportSecurity) -> Result<ServerEndpoint> {
    let endpoint = ServerEndpoint::parse(url, TransportSecurity::AllowPlaintext)?;
    if endpoint.is_plaintext()
        && security == TransportSecurity::TlsOnly
        && !is_loopback_endpoint(&endpoint)
    {
        anyhow::bail!(
            "discovered registration names a plaintext HTTP endpoint at {} without --allow-plaintext; refusing to send its credential in cleartext",
            endpoint.base().host_str().unwrap_or("unknown host")
        );
    }
    Ok(endpoint)
}

fn is_loopback_endpoint(endpoint: &ServerEndpoint) -> bool {
    let Some(host) = endpoint.base().host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") || host.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a registration record for `port` into `root` and reads it
    /// back through the validated file path, as production does. The raw
    /// parser is crate-private (OC-13#2), so tests must not reach it.
    fn registration(
        root: &std::path::Path,
        channel: ServiceChannel,
        port: u16,
    ) -> platform_api::ServiceRegistration {
        let file = ServiceRegistrationFile::new(root, channel);
        std::fs::create_dir_all(file.path().parent().expect("registration directory"))
            .expect("create the registration directory");
        std::fs::write(
            file.path(),
            format!(
                r#"{{"id":"svc_{port}","version":"2.4.3","url":"http://127.0.0.1:{port}","pid":1}}"#
            ),
        )
        .expect("write the registration");
        // The reader refuses a group/world-readable record, as the real
        // service never writes one; a fresh file lands at the umask mode.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600))
                .expect("restrict the registration to its owner");
        }
        file.read()
            .expect("valid registration")
            .expect("the registration was written")
    }

    #[test]
    fn default_channel_precedes_local_and_local_is_the_fallback() {
        let root = tempfile::tempdir().expect("temporary service state");
        let default = registration(root.path(), ServiceChannel::Default, 4100);
        let local = registration(root.path(), ServiceChannel::Local, 4200);
        let primary = Primary::from_candidates(
            [Ok(Some(default.clone())), Ok(Some(local.clone()))].into_iter(),
            TransportSecurity::TlsOnly,
        )
        .expect("the default channel is used");
        assert!(
            format!("{:?}", primary.endpoint).contains("4100"),
            "the released channel wins: {:?}",
            primary.endpoint
        );
        assert_eq!(primary.locality, ServerLocality::Local);
        let fallback = Primary::from_candidates(
            [Ok(None), Ok(Some(local))].into_iter(),
            TransportSecurity::TlsOnly,
        )
        .expect("the local channel is the fallback");
        assert!(
            format!("{:?}", fallback.endpoint).contains("4200"),
            "the local channel is used when the default is absent: {:?}",
            fallback.endpoint
        );
        assert_eq!(fallback.locality, ServerLocality::Local);
        let refused =
            Primary::from_candidates([Ok(None), Ok(None)].into_iter(), TransportSecurity::TlsOnly);
        assert!(refused.is_err(), "no registration is a clear failure");
    }

    #[test]
    fn absence_has_an_actionable_diagnostic() {
        let root = tempfile::tempdir().expect("temporary service state");
        let Err(error) = Primary::discover(root.path(), TransportSecurity::TlsOnly) else {
            panic!("no registration was provided");
        };
        assert!(error.to_string().contains("opencode service status"));
    }

    #[test]
    fn refuses_a_malformed_registration_without_hiding_the_cause() {
        let root = tempfile::tempdir().expect("temporary service state");
        let file = ServiceRegistrationFile::new(root.path(), ServiceChannel::Default);
        std::fs::create_dir_all(file.path()).expect("make registration path a directory");
        let Err(error) = Primary::discover(root.path(), TransportSecurity::TlsOnly) else {
            panic!("expected an invalid registration error");
        };
        assert!(error.to_string().contains("service.json"));
        assert!(error
            .downcast_ref::<platform_api::RegistrationError>()
            .is_some());
    }
    #[test]
    fn a_malformed_default_registration_falls_back_to_local() {
        let root = tempfile::tempdir().expect("temporary service state");
        let local = registration(root.path(), ServiceChannel::Local, 4200);
        let corrupt_default: Result<Option<platform_api::ServiceRegistration>> =
            Err(anyhow::anyhow!("corrupt default registration"));
        let fallback = Primary::from_candidates(
            [corrupt_default, Ok(Some(local))].into_iter(),
            TransportSecurity::TlsOnly,
        )
        .expect("a valid Local registration is used when Default is malformed");
        assert!(format!("{:?}", fallback.endpoint).contains("4200"));

        let Err(both) = Primary::from_candidates(
            [
                Err(anyhow::anyhow!("corrupt default registration")),
                Err(anyhow::anyhow!("corrupt local registration")),
            ]
            .into_iter(),
            TransportSecurity::TlsOnly,
        ) else {
            panic!("two malformed registrations must be refused");
        };
        let message = both.to_string();
        assert!(message.contains("corrupt default"), "{message}");
        assert!(message.contains("corrupt local"), "{message}");
    }

    #[test]
    fn discovered_remote_plaintext_is_refused_without_allow_plaintext() {
        // The registration parser already rejects non-loopback hosts, so
        // this exercises the endpoint gate directly: it is the second
        // line of defence if that validation ever loosens.
        let Err(error) =
            discovered_endpoint("http://203.0.113.10:4096", TransportSecurity::TlsOnly)
        else {
            panic!("a discovered remote plaintext endpoint must be refused");
        };
        assert!(error.to_string().contains("--allow-plaintext"), "{error}");
        discovered_endpoint(
            "http://203.0.113.10:4096",
            TransportSecurity::AllowPlaintext,
        )
        .expect("explicitly allowed plaintext is accepted");
        // Loopback plaintext stays accepted under TlsOnly: that is the
        // normal shape of a local `opencode service` registration.
        assert!(discovered_endpoint("http://127.0.0.1:4096", TransportSecurity::TlsOnly).is_ok());
        assert!(
            discovered_endpoint("https://203.0.113.10:4096", TransportSecurity::TlsOnly).is_ok()
        );
    }
}

/// One saved profile resolved into a connector and its display context.
///
/// The harness comes from the stored profile, never from a model or provider
/// name. A resolved profile is ready to become one independent service row.
pub(crate) struct SavedProfile {
    pub(crate) server: ServerId,
    pub(crate) harness: HarnessKind,
    pub(crate) connector: Arc<dyn Connector>,
    pub(crate) locality: ServerLocality,
    /// True when discovered from the running Amaretto daemon rather than
    /// read from the profile database. Nothing is persisted for it. A
    /// saved profile that fell back to the live daemon keeps its saved
    /// identity and is not ephemeral, so it stays selectable.
    pub(crate) ephemeral: bool,
    /// Set when a dead saved Amaretto socket was replaced by the live
    /// daemon. The text is the one-line status shown at startup.
    pub(crate) notice: Option<String>,
}

/// How long one Amaretto hello probe may take, connect included,
/// before the socket counts as not answering. The window is
/// deliberately generous: the probe performs the real hello
/// exchange, so a too-short window would turn a busy daemon into a
/// false "dead" and silently switch to the default daemon. Two
/// seconds keeps that false negative rare; the fallback notice
/// names both sockets when it does happen.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// The wire protocol version this build speaks in its hello,
/// mirroring the shared proto crate's PROTOCOL_VERSION. The probe
/// only identifies a daemon; the connector still performs its own
/// handshake on the real connection and refuses a mismatch there.
#[cfg(unix)]
const AMARETTO_PROTOCOL_VERSION: u64 = 1;

/// True when the socket at `path` answers an Amaretto hello within
/// `timeout`: a length-prefixed JSON hello goes out and a hello
/// reply (protocol version matching, daemon naming itself an
/// Amaretto daemon) must come back. Any accepting listener that
/// does not speak the protocol counts as not answering, so a stale
/// or foreign socket can neither pose as the daemon nor keep a
/// dead saved profile from falling back. The connect itself is
/// nonblocking with the same deadline, so no probe thread is left
/// behind wedged in a connect; the read and write that follow are
/// bounded by the time remaining.
#[cfg(unix)]
fn daemon_answers(path: &Path, timeout: Duration) -> bool {
    use std::io::Read;
    use std::io::Write;

    let started = std::time::Instant::now();
    let Ok(address) = socket2::SockAddr::unix(path) else {
        return false;
    };
    let Ok(socket) = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
    else {
        return false;
    };
    if socket.connect_timeout(&address, timeout).is_err() {
        return false;
    }
    let mut stream = std::os::unix::net::UnixStream::from(socket);
    let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
        return false;
    };
    if remaining.is_zero()
        || stream.set_read_timeout(Some(remaining)).is_err()
        || stream.set_write_timeout(Some(remaining)).is_err()
        || stream.write_all(&hello_frame()).is_err()
    {
        return false;
    }
    let mut header = [0u8; 4];
    if stream.read_exact(&mut header).is_err() {
        return false;
    }
    let length = usize::try_from(u32::from_be_bytes(header)).unwrap_or(usize::MAX);
    if length == 0 || length > 8 * 1024 * 1024 {
        return false;
    }
    // The payload read gets only what is left of the one probe
    // deadline, never a fresh window: a slow header cannot buy the
    // payload read another full timeout.
    let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
        return false;
    };
    if remaining.is_zero() || stream.set_read_timeout(Some(remaining)).is_err() {
        return false;
    }
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload).is_ok() && is_amaretto_hello_reply(&payload)
}

/// The framed hello request the probe sends: protocol version and
/// client name, request id 1, like every other client's first frame.
#[cfg(unix)]
fn hello_frame() -> Vec<u8> {
    let payload = serde_json::json!({
        "t": "hello",
        "id": 1,
        "body": { "protocol": AMARETTO_PROTOCOL_VERSION, "client": "margarita" },
    })
    .to_string();
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    framed.extend_from_slice(payload.as_bytes());
    framed
}

/// True when `payload` is a successful hello reply from an
/// Amaretto daemon speaking this build's protocol version.
#[cfg(unix)]
fn is_amaretto_hello_reply(payload: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return false;
    };
    if value.get("t").and_then(serde_json::Value::as_str) != Some("reply")
        || value.get("id").and_then(serde_json::Value::as_u64) != Some(1)
    {
        return false;
    }
    let Some(body) = value.get("body") else {
        return false;
    };
    if body.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return false;
    }
    let Some(result) = body.get("result") else {
        return false;
    };
    result.get("protocol").and_then(serde_json::Value::as_u64) == Some(AMARETTO_PROTOCOL_VERSION)
        && result
            .get("daemon")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|daemon| daemon.starts_with("amaretto-daemon/"))
}

/// Amaretto sockets are Unix-only (the connector refuses them
/// elsewhere), so on non-Unix no socket path can answer a hello.
/// Refusing here keeps a stale regular file, or any other path,
/// from passing discovery and failing later at dial time with a
/// message that never named the real problem.
#[cfg(not(unix))]
fn daemon_answers(_path: &Path, _timeout: Duration) -> bool {
    false
}

/// The error shown when a profile needs the platform credential store and it
/// cannot be opened.
const CREDENTIAL_STORE_CONTEXT: &str =
    "open the platform credential store; saved remote profiles need it and it never falls back to a file";

/// A credential store opened on first use, so a harness or local profile that
/// needs no stored credential never probes the OS keyring at all.
struct LazySecrets {
    opener: Box<dyn Fn() -> Result<Box<dyn SecretStore>, String>>,
    opened: std::sync::OnceLock<Result<Box<dyn SecretStore>, String>>,
}

impl LazySecrets {
    fn new(opener: impl Fn() -> Result<Box<dyn SecretStore>, String> + 'static) -> Self {
        Self {
            opener: Box::new(opener),
            opened: std::sync::OnceLock::new(),
        }
    }

    fn store(&self) -> std::result::Result<&dyn SecretStore, platform_api::SecretStoreError> {
        match self.opened.get_or_init(|| (self.opener)()) {
            Ok(store) => Ok(store.as_ref()),
            Err(reason) => Err(platform_api::SecretStoreError::Unavailable {
                reason: reason.clone(),
            }),
        }
    }

    fn open_failure(&self) -> Option<&str> {
        match self.opened.get() {
            Some(Err(reason)) => Some(reason.as_str()),
            _ => None,
        }
    }
}

impl SecretStore for LazySecrets {
    fn put(
        &self,
        reference: &platform_api::SecretRef,
        secret: &SecretString,
    ) -> std::result::Result<(), platform_api::SecretStoreError> {
        self.store()?.put(reference, secret)
    }

    fn get(
        &self,
        reference: &platform_api::SecretRef,
    ) -> std::result::Result<Option<SecretString>, platform_api::SecretStoreError> {
        self.store()?.get(reference)
    }

    fn delete(
        &self,
        reference: &platform_api::SecretRef,
    ) -> std::result::Result<bool, platform_api::SecretStoreError> {
        match self.store() {
            Ok(store) => store.delete(reference),
            // A binding without a password deletes any stale credential
            // reference. With no store to open there is nothing reachable to
            // delete, and no credential is needed to resolve that profile.
            Err(platform_api::SecretStoreError::Unavailable { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// The shared profile database and the platform credential store.
///
/// Both harnesses live in one database; a profile's family is fixed when it is
/// stored. The credential store opens lazily when a profile actually needs a
/// stored credential and never falls back to a file.
pub(crate) struct SavedProfiles {
    store: Store,
    secrets: LazySecrets,
}

impl SavedProfiles {
    /// Opens the profile database used by Sandcat on this machine.
    pub(crate) fn open() -> Result<Self> {
        let path = profile_database_path()?;
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("create the profile directory {}", directory.display()))?;
        }
        let store = Store::open(&path)
            .with_context(|| format!("open the profile database at {}", path.display()))?;
        let secrets = LazySecrets::new(|| {
            platform_api::PlatformSecretStore::open()
                .map(|store| Box::new(store) as Box<dyn SecretStore>)
                .map_err(|error| error.to_string())
        });
        profiles::recover_unpairs(&store, &secrets).context("recover an interrupted unpair")?;
        Ok(Self { store, secrets })
    }

    /// Opens a profile store over an explicit credential store, for tests.
    #[cfg(test)]
    fn with(store: Store, secrets: Box<dyn SecretStore>) -> Self {
        let slot = std::sync::Mutex::new(Some(secrets));
        let lazy = LazySecrets::new(move || {
            slot.lock()
                .map_err(|_| "the test credential store lock was poisoned".to_owned())?
                .take()
                .ok_or_else(|| "the test credential store was already opened".to_owned())
        });
        Self {
            store,
            secrets: lazy,
        }
    }

    /// Opens a profile store over a deferred opener, for tests.
    #[cfg(test)]
    fn with_opener(
        store: Store,
        opener: impl Fn() -> Result<Box<dyn SecretStore>, String> + 'static,
    ) -> Self {
        Self {
            store,
            secrets: LazySecrets::new(opener),
        }
    }

    fn stored(&self) -> Result<Vec<profiles::StoredServer>> {
        profiles::registered_profiles(&self.store)
            .context("read the saved connection profiles from the profile database")
    }

    /// Resolves saved profiles in the order they were requested.
    ///
    /// `--harness` alone requires exactly one saved profile of that family;
    /// several is an error that lists them, because choosing one silently
    /// would be guessing. A `--profile` name fixes the family when combined
    /// with `--harness` and otherwise accepts any saved family.
    ///
    /// The one exception is Amaretto with no saved profile at all: the
    /// running daemon at its default socket is attached instead, and when
    /// none is running the refusal names the socket that was checked. A
    /// daemon is never started.
    pub(crate) fn resolve(
        &self,
        names: &[String],
        harness: Option<crate::cli::Harness>,
    ) -> Result<Vec<SavedProfile>> {
        self.resolve_with_amaretto_socket(names, harness, &|| {
            profiles::amaretto_default_socket().map_err(|error| anyhow::anyhow!("{error}"))
        })
    }

    fn resolve_with_amaretto_socket(
        &self,
        names: &[String],
        harness: Option<crate::cli::Harness>,
        amaretto_socket: &dyn Fn() -> Result<PathBuf>,
    ) -> Result<Vec<SavedProfile>> {
        let stored = self.stored()?;
        let wanted = harness.map(harness_kind);
        let chosen: Vec<&profiles::StoredServer> = if names.is_empty() {
            let wanted = wanted.context("pass --profile or --harness to select a saved profile")?;
            let matching: Vec<&profiles::StoredServer> = stored
                .iter()
                .filter(|server| server.profile().harness == wanted)
                .collect();
            match matching.as_slice() {
                [] if wanted == HarnessKind::Amaretto => {
                    return Ok(vec![discovered_amaretto(amaretto_socket)?]);
                }
                [] => anyhow::bail!(
                    "no saved {} profile exists; add one in Sandcat first",
                    harness_label(wanted)
                ),
                [only] => vec![only],
                several => anyhow::bail!(
                    "several saved {} profiles exist; pass --profile with one of: {}",
                    harness_label(wanted),
                    join_names(several.iter().copied())
                ),
            }
        } else {
            let mut chosen = Vec::with_capacity(names.len());
            for name in names {
                let server = find_saved(&stored, name)?;
                if let Some(wanted) = wanted {
                    anyhow::ensure!(
                        server.profile().harness == wanted,
                        "profile {:?} is {}, not {}",
                        display_name(server),
                        harness_label(server.profile().harness),
                        harness_label(wanted)
                    );
                }
                chosen.push(server);
            }
            chosen
        };

        let mut resolved = Vec::with_capacity(chosen.len());
        for server in chosen {
            if let Some(fallback) = live_daemon_fallback(server, amaretto_socket) {
                resolved.push(fallback);
                continue;
            }
            let connector = match profiles::registered_connector(
                &self.store,
                &self.secrets,
                &server.identity(),
                profiles::ClientLimits::default(),
            ) {
                Ok(profiles::ProfileConnector::Configured(connector)) => connector,
                Ok(profiles::ProfileConnector::Missing) => anyhow::bail!(
                    "profile {} has no stored connection binding; pair it again",
                    display_name(server)
                ),
                Ok(profiles::ProfileConnector::NeedsExternalSetup) => {
                    anyhow::bail!("{}", setup_reason(server))
                }
                Ok(_) => anyhow::bail!(
                    "profile {} reported a connector state this build does not know",
                    display_name(server)
                ),
                Err(error) => {
                    if let Some(reason) = self.secrets.open_failure() {
                        return Err(anyhow::anyhow!("{reason}").context(CREDENTIAL_STORE_CONTEXT));
                    }
                    return Err(error).with_context(|| {
                        format!("prepare the connector for profile {}", display_name(server))
                    });
                }
            };
            resolved.push(SavedProfile {
                server: server.server(),
                harness: server.profile().harness,
                connector,
                locality: if server.profile().local {
                    ServerLocality::Local
                } else {
                    ServerLocality::Remote
                },
                ephemeral: false,
                notice: None,
            });
        }
        Ok(resolved)
    }

    /// Pairs a remote OpenCode server and selects it for later launches.
    pub(crate) async fn pair(
        &self,
        input: &str,
        security: TransportSecurity,
    ) -> Result<profiles::PairOutcome> {
        let password = margarita_password()?;
        let request = if input.contains("/auth/connect/") {
            profiles::PairRequest::Link(input.to_owned())
        } else {
            profiles::PairRequest::Manual {
                url: input.to_owned(),
                password,
            }
        };
        let options = profiles::PairOptions {
            allow_insecure_http: security == TransportSecurity::AllowPlaintext,
            ..profiles::PairOptions::default()
        };
        let outcome = profiles::pair(&self.store, &self.secrets, request, &options).await?;
        profiles::select_server(&self.store, outcome.resolved.server())
            .context("select the paired server")?;
        Ok(outcome)
    }

    /// Forgets one saved profile and its credential.
    pub(crate) fn unpair(&self, name: &str) -> Result<ServerId> {
        let stored = self.stored()?;
        let server = find_saved(&stored, name)?.server();
        let removed = profiles::unpair_server(&self.store, &self.secrets, server)
            .with_context(|| format!("remove the saved profile {name:?}"))?;
        anyhow::ensure!(removed, "profile {name:?} was not removed");
        Ok(server)
    }

    /// Records the selected server for the next launch.
    pub(crate) fn select(&self, server: ServerId) -> Result<()> {
        profiles::select_server(&self.store, server).context("save the selected profile")
    }
}

/// Builds the ephemeral Amaretto attachment for the daemon already running
/// at the default socket, or refuses with guidance naming that socket.
///
/// Nothing is persisted and nothing is started: a socket that is absent, is
/// not a socket, or cannot be resolved by the proto path rules is an error.
fn discovered_amaretto(amaretto_socket: &dyn Fn() -> Result<PathBuf>) -> Result<SavedProfile> {
    let path = live_daemon_socket(amaretto_socket)?;
    let server = deterministic_server_id(&path);
    Ok(attached_amaretto(&path, None, server, true))
}

/// The default daemon socket, when a live daemon is accepting there.
///
/// A stale socket file left by a crashed daemon is not enough: the
/// socket must also accept a connection, or the refusal names it
/// instead of attaching to a dead path and failing later at dial time.
fn live_daemon_socket(amaretto_socket: &dyn Fn() -> Result<PathBuf>) -> Result<PathBuf> {
    let path = amaretto_socket().map_err(|error| {
        anyhow::anyhow!(
            "no saved Amaretto profile exists and the default Amaretto socket could not be resolved ({error}); start the amaretto daemon, or create/pair a saved Amaretto profile first"
        )
    })?;
    anyhow::ensure!(
        path.is_absolute(),
        "no saved Amaretto profile exists and the resolved Amaretto socket path {} is relative; the XDG basedirectory specification requires absolute paths, so set an absolute XDG_RUNTIME_DIR, XDG_STATE_HOME or HOME",
        path.display()
    );
    if !is_socket(&path) || !daemon_answers(&path, PROBE_TIMEOUT) {
        anyhow::bail!(
            "no saved Amaretto profile exists and no running Amaretto daemon was found at {}; start the amaretto daemon, or create/pair a saved Amaretto profile first",
            path.display()
        );
    }
    Ok(path)
}
fn attached_amaretto(
    path: &Path,
    notice: Option<String>,
    server: ServerId,
    ephemeral: bool,
) -> SavedProfile {
    SavedProfile {
        server,
        harness: HarnessKind::Amaretto,
        connector: profiles::amaretto_socket_connector(path),
        locality: ServerLocality::Local,
        ephemeral,
        notice,
    }
}

/// The server identity for a purely discovered daemon, derived from
/// its socket path so repeat launches against the same daemon reuse
/// one storage file (`{server_id}.redb`) instead of minting a fresh
/// database per launch and orphaning the previous one. A saved-profile
/// fallback keeps the saved profile's own id instead (see
/// `live_daemon_fallback`), so pins and drafts recorded under that
/// profile carry over to the live daemon it fell back to.
fn deterministic_server_id(socket: &Path) -> ServerId {
    ServerId::from_uuid(uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        socket.as_os_str().as_encoded_bytes(),
    ))
}
/// Replaces a saved Amaretto profile whose socket refuses connection with
/// the live default daemon, when one answers. This daemon-level
/// fallback is the documented exception to PROJECT-RULES rule 2:
/// see `docs/adr-amaretto-live-daemon-fallback.md` for the
/// alternatives, tradeoffs, and rollback.
///
/// Returns None, leaving the saved profile exactly as it was, when the saved
/// socket answers, when the profile is not Amaretto, or when no live daemon
/// is found. The saved profile is never overwritten or deleted.
fn live_daemon_fallback(
    server: &profiles::StoredServer,
    amaretto_socket: &dyn Fn() -> Result<PathBuf>,
) -> Option<SavedProfile> {
    if server.profile().harness != HarnessKind::Amaretto {
        return None;
    }
    let saved = server.profile().amaretto.as_ref()?.socket.clone();
    if saved.is_empty() {
        return None;
    }
    let saved = PathBuf::from(saved);
    if daemon_answers(&saved, PROBE_TIMEOUT) {
        return None;
    }
    // live_daemon_socket already probed the live socket with a hello;
    // trusting that one result avoids probing it a second time.
    let live = live_daemon_socket(amaretto_socket).ok()?;
    let notice = format!(
        "Saved amaretto daemon at {} is not running; connected to the live daemon at {}.",
        saved.display(),
        live.display()
    );
    Some(attached_amaretto(
        &live,
        Some(notice),
        server.server(),
        false,
    ))
}

fn is_socket(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        // No Unix sockets exist off Unix, so no path is a socket:
        // refusing here is what keeps a stale regular file from
        // passing discovery on non-Unix builds.
        let _ = path;
        false
    }
}

fn find_saved<'a>(
    stored: &'a [profiles::StoredServer],
    name: &str,
) -> Result<&'a profiles::StoredServer> {
    let wanted = name.trim();
    if let Ok(id) = wanted.parse::<ServerId>() {
        if let Some(server) = stored.iter().find(|server| server.server() == id) {
            return Ok(server);
        }
    }
    let alias_matches: Vec<&profiles::StoredServer> = stored
        .iter()
        .filter(|server| {
            server
                .alias()
                .is_some_and(|alias| alias.eq_ignore_ascii_case(wanted))
        })
        .collect();
    match alias_matches.as_slice() {
        [only] => return Ok(only),
        [] => {}
        several => anyhow::bail!(
            "more than one saved profile is named {wanted:?} (case-insensitively): {}; pass a server id instead",
            several
                .iter()
                .map(|server| format!("{} ({})", display_name(server), server.server()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
    let available = stored
        .iter()
        .filter_map(|server| server.alias().map(str::to_owned))
        .collect::<Vec<_>>();
    if available.is_empty() {
        anyhow::bail!("no saved profiles exist; add one in Sandcat or pass --server <url>")
    }
    anyhow::bail!(
        "no saved profile is named {wanted:?}; available: {}",
        available.join(", ")
    )
}

fn display_name(server: &profiles::StoredServer) -> &str {
    server.alias().unwrap_or("unnamed profile")
}

fn join_names<'a>(servers: impl Iterator<Item = &'a profiles::StoredServer>) -> String {
    servers.map(display_name).collect::<Vec<_>>().join(", ")
}

fn harness_kind(harness: crate::cli::Harness) -> HarnessKind {
    match harness {
        crate::cli::Harness::OpenCode => HarnessKind::OpenCode,
        crate::cli::Harness::Codex => HarnessKind::Codex,
        crate::cli::Harness::Amaretto => HarnessKind::Amaretto,
    }
}

pub(crate) fn harness_label(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::OpenCode => "OpenCode",
        HarnessKind::Codex => "Codex",
        HarnessKind::Amaretto => "Amaretto",
    }
}

fn setup_reason(server: &profiles::StoredServer) -> String {
    match server.profile().harness {
        HarnessKind::Codex => {
            "Codex needs external setup: make sure the Codex app-server is running for this profile's CODEX_HOME, then reconnect. Margarita never starts or configures Codex.".to_owned()
        }
        HarnessKind::Amaretto => {
            "Amaretto needs an already-running Amaretto daemon socket: point this profile at a live daemon socket, then reconnect. Margarita never starts Amaretto.".to_owned()
        }
        HarnessKind::OpenCode => {
            "This OpenCode profile needs external setup before it can connect.".to_owned()
        }
    }
}

/// The profile database shared with Sandcat on this machine.
///
/// `MARGARITA_PROFILE_DB` names the file outright. Otherwise the platform data
/// directory holds `profiles.redb`, matching Sandcat's location so both clients
/// see the same saved profiles.
pub(crate) fn profile_database_path() -> Result<PathBuf> {
    if let Some(path) = env::var_os("MARGARITA_PROFILE_DB").filter(|value| !value.is_empty()) {
        return require_absolute_path(PathBuf::from(path), "MARGARITA_PROFILE_DB");
    }
    let base = if cfg!(windows) {
        match env::var_os("LOCALAPPDATA").or_else(|| env::var_os("APPDATA")) {
            Some(base) => require_absolute_path(PathBuf::from(base), "LOCALAPPDATA")?,
            None => anyhow::bail!(
                "set MARGARITA_PROFILE_DB when no platform data directory is available"
            ),
        }
    } else if let Some(base) = env::var_os("XDG_DATA_HOME") {
        require_absolute_path(PathBuf::from(base), "XDG_DATA_HOME")?
    } else if let Some(home) = env::var_os("HOME") {
        require_absolute_path(PathBuf::from(home), "HOME")?.join(".local/share")
    } else {
        anyhow::bail!("set MARGARITA_PROFILE_DB when no platform data directory is available");
    };
    Ok(base.join("sandcat").join("profiles.redb"))
}

/// Returns the path unchanged when it is absolute, and refuses a relative
/// one naming the variable it came from. State identity must not change
/// with the working directory, and the XDG basedirectory specification
/// requires absolute paths; the same rule is applied to the explicit
/// Margarita overrides so a relative value can never silently mean
/// wherever the process happened to start.
pub(crate) fn require_absolute_path(path: PathBuf, variable: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        path.is_absolute(),
        "the {variable} directory {} is relative; the XDG basedirectory specification requires absolute paths, so set an absolute {variable}",
        path.display()
    );
    Ok(path)
}

#[cfg(test)]
mod saved_profile_tests {
    use fake_opencode::FakeServer;
    use platform_api::MemorySecretStore;
    use storage_redb::Store;

    use super::SavedProfiles;
    use crate::cli::Harness;

    #[test]
    fn relative_state_paths_are_refused_and_absolute_ones_pass() {
        let err = super::require_absolute_path(
            std::path::PathBuf::from("relative/state"),
            "MARGARITA_STATE_DIR",
        )
        .expect_err("a relative state path must be refused");
        let message = err.to_string();
        assert!(message.contains("MARGARITA_STATE_DIR"), "{message}");
        assert!(message.contains("relative"), "{message}");
        let absolute = super::require_absolute_path(
            std::path::PathBuf::from("/tmp/margarita-state"),
            "MARGARITA_PROFILE_DB",
        )
        .expect("an absolute path passes unchanged");
        assert_eq!(absolute, std::path::PathBuf::from("/tmp/margarita-state"));
    }

    fn open(directory: &std::path::Path) -> (Store, Box<dyn platform_api::SecretStore>) {
        let store = Store::open(&directory.join("profiles.redb")).expect("profile store");
        let secrets = MemorySecretStore::new();
        (store, Box::new(secrets))
    }

    #[test]
    fn codex_profiles_resolve_without_opening_the_secret_store() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, _secrets) = open(directory.path());
        profiles::add_codex_profile(&store, &profiles::CodexRequest::default())
            .expect("saved Codex profile");
        let opens = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&opens);
        let saved = SavedProfiles::with_opener(store, move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("the keyring must not be opened".to_owned())
        });
        let resolved = saved
            .resolve(&[], Some(Harness::Codex))
            .expect("Codex needs no stored credential");
        assert_eq!(resolved.len(), 1);
        assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[cfg(unix)]
    #[test]
    fn amaretto_discovery_without_a_profile_opens_no_secret_store() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, _secrets) = open(directory.path());
        let socket = directory.path().join("amaretto-daemon.sock");
        let _listener = hello_daemon(&socket);
        let found = socket.clone();
        let opens = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&opens);
        let saved = SavedProfiles::with_opener(store, move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("the keyring must not be opened".to_owned())
        });
        let resolved = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(found.clone()))
            .expect("a running Amaretto daemon needs no credential");
        assert_eq!(resolved.len(), 1);
        assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_profile_needing_a_stored_credential_fails_with_the_clear_error() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let fake = FakeServer::start(fake_opencode::server::FakeConfig::default())
            .await
            .expect("fake OpenCode");
        profiles::pair_manual(
            &store,
            secrets.as_ref(),
            &fake.base_url(),
            profiles::TransportSecurity::AllowPlaintext,
            Some(platform_api::SecretString::new("test-password")),
            Some("Remote".to_owned()),
        )
        .expect("saved remote OpenCode profile");
        let opens = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&opens);
        let saved = SavedProfiles::with_opener(store, move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("the Secret Service is not usable in this test".to_owned())
        });
        let Err(error) = saved.resolve(&["Remote".to_owned()], Some(Harness::OpenCode)) else {
            panic!("a remote profile with a credential must not connect without its store");
        };
        assert_eq!(error.to_string(), super::CREDENTIAL_STORE_CONTEXT);
        assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn one_identity_per_saved_harness_and_no_guessing() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let codex = profiles::add_codex_profile(&store, &profiles::CodexRequest::default())
            .expect("saved Codex profile");
        let codex_name = profiles::codex_profiles(&store)
            .expect("codex profiles")
            .first()
            .and_then(|profile| profile.alias().map(str::to_owned))
            .expect("Codex alias");

        let fake = FakeServer::start(fake_opencode::server::FakeConfig::default())
            .await
            .expect("fake OpenCode");
        let opencode = profiles::pair_manual(
            &store,
            secrets.as_ref(),
            &fake.base_url(),
            profiles::TransportSecurity::AllowPlaintext,
            None,
            Some("Fake OpenCode".to_owned()),
        )
        .expect("saved OpenCode profile");
        let saved = SavedProfiles::with(store, secrets);

        let both = saved
            .resolve(&[codex_name.clone(), "fake opencode".to_owned()], None)
            .expect("both families resolve from one store");
        assert_eq!(both.len(), 2);
        assert_ne!(both[0].server, both[1].server);
        assert_eq!(both[0].harness, storage_redb::HarnessKind::Codex);
        assert_eq!(both[1].harness, storage_redb::HarnessKind::OpenCode);
        assert_eq!(both[1].server, opencode.server());

        let codex_only = saved
            .resolve(&[], Some(Harness::Codex))
            .expect("the one Codex profile");
        assert_eq!(codex_only.len(), 1);
        assert_eq!(codex_only[0].server, codex);
        assert_eq!(codex_only[0].harness, storage_redb::HarnessKind::Codex);

        let by_id = saved
            .resolve(&[opencode.server().to_string()], None)
            .expect("a saved profile by identity");
        assert_eq!(by_id[0].server, opencode.server());

        let Err(wrong_family) = saved.resolve(&["Fake OpenCode".to_owned()], Some(Harness::Codex))
        else {
            panic!("a family conflict must be refused");
        };
        assert!(
            wrong_family.to_string().contains("not Codex"),
            "family conflict names both sides: {wrong_family}"
        );

        let Err(missing) = saved.resolve(&["no such profile".to_owned()], None) else {
            panic!("an unknown name must be refused");
        };
        assert!(
            missing.to_string().contains("Fake OpenCode"),
            "the refusal lists available profiles: {missing}"
        );
    }

    #[test]
    fn an_alias_matching_several_profiles_is_refused_and_lists_them() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        for alias in ["Work", "work"] {
            profiles::add_codex_profile(
                &store,
                &profiles::CodexRequest {
                    alias: Some(alias.to_owned()),
                    ..profiles::CodexRequest::default()
                },
            )
            .expect("case-variant Codex profile");
        }
        let saved = SavedProfiles::with(store, secrets);
        let Err(error) = saved.resolve(&["WORK".to_owned()], None) else {
            panic!("an ambiguous alias must not select a profile silently");
        };
        let message = error.to_string();
        assert!(message.contains("more than one saved profile"), "{message}");
        assert!(message.contains("Work"), "lists the first: {message}");
        assert!(message.contains("work"), "lists the second: {message}");
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn amaretto_profile_resolves_by_harness_and_name() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let socket = directory.path().join("amaretto.sock");
        // A live saved socket keeps the profile; no discovery of the real daemon.
        let _daemon = hello_daemon(&socket);
        let amaretto = profiles::add_amaretto_profile(&store, &socket, directory.path())
            .expect("saved Amaretto profile");
        let saved = SavedProfiles::with(store, secrets);

        let by_harness = saved
            .resolve(&[], Some(Harness::Amaretto))
            .expect("the one Amaretto profile");
        assert_eq!(by_harness.len(), 1);
        assert_eq!(by_harness[0].server, amaretto);
        assert_eq!(by_harness[0].harness, storage_redb::HarnessKind::Amaretto);

        let by_name = saved
            .resolve(&["Amaretto".to_owned()], Some(Harness::Amaretto))
            .expect("the Amaretto profile by name");
        assert_eq!(by_name[0].server, amaretto);

        let Err(wrong_family) = saved.resolve(&["Amaretto".to_owned()], Some(Harness::Codex))
        else {
            panic!("an Amaretto profile must not resolve as Codex");
        };
        assert!(
            wrong_family.to_string().contains("not Codex"),
            "family conflict names both sides: {wrong_family}"
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn amaretto_without_a_profile_attaches_to_the_running_daemon() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved = SavedProfiles::with(store, secrets);
        let socket = directory.path().join("amaretto-daemon.sock");
        let _listener = hello_daemon(&socket);
        let found = socket.clone();
        let resolved = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(found.clone()))
            .expect("the running daemon attaches");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].harness, storage_redb::HarnessKind::Amaretto);
        assert_eq!(resolved[0].locality, client_core::ServerLocality::Local);
        assert!(resolved[0].ephemeral, "discovery persists nothing");
        assert!(
            saved.stored().expect("stored profiles").is_empty(),
            "no profile was written for the discovered daemon"
        );
    }

    #[test]
    fn amaretto_without_a_profile_or_daemon_names_the_checked_socket() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved = SavedProfiles::with(store, secrets);
        let missing = directory.path().join("amaretto-daemon.sock");
        let checked = missing.clone();
        let Err(error) = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(checked.clone()))
        else {
            panic!("a missing daemon must be refused");
        };
        let message = error.to_string();
        assert!(
            message.contains(&missing.display().to_string()),
            "names the checked path: {message}"
        );
        assert!(
            message.contains("start the amaretto daemon"),
            "guidance: {message}"
        );
        assert!(message.contains("create/pair"), "guidance: {message}");

        let regular = directory.path().join("not-a-socket");
        std::fs::write(&regular, b"not a daemon").expect("regular file");
        let checked = regular.clone();
        let Err(error) = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(checked.clone()))
        else {
            panic!("a non-socket file must not be attached to");
        };
        assert!(
            error.to_string().contains(&regular.display().to_string()),
            "names the checked path: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_discovered_socket_file_is_refused_not_attached() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved = SavedProfiles::with(store, secrets);
        // A socket file whose daemon died: the file is a socket, but
        // nothing accepts connections on it.
        let stale = directory.path().join("stale.sock");
        drop(std::os::unix::net::UnixListener::bind(&stale).expect("bind then drop"));
        let checked = stale.clone();
        let Err(error) = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(checked.clone()))
        else {
            panic!("a stale socket file must not be attached to");
        };
        assert!(
            error.to_string().contains(&stale.display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn a_relative_discovered_socket_path_is_refused() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved = SavedProfiles::with(store, secrets);
        let Err(error) = saved.resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| {
            Ok(std::path::PathBuf::from("relative/amaretto.sock"))
        }) else {
            panic!("a relative socket path must be refused");
        };
        let message = error.to_string();
        assert!(message.contains("relative"), "{message}");
        assert!(message.contains("relative/amaretto.sock"), "{message}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discovered_amaretto_identity_is_stable_for_the_same_socket() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved = SavedProfiles::with(store, secrets);
        let socket = directory.path().join("amaretto-daemon.sock");
        let _listener = hello_daemon(&socket);
        let found = socket.clone();
        let first = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(found.clone()))
            .expect("first discovery");
        let second = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(found.clone()))
            .expect("second discovery");
        assert_eq!(
            first[0].server, second[0].server,
            "repeat launches against the same daemon reuse one storage identity"
        );
        assert!(
            super::PROBE_TIMEOUT >= std::time::Duration::from_secs(2),
            "probe window stays generous"
        );
    }
    #[test]
    fn amaretto_socket_resolution_failure_keeps_the_guidance() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved = SavedProfiles::with(store, secrets);
        let Err(error) = saved.resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| {
            Err(anyhow::anyhow!(
                "socket path is 120 bytes (limit 100): /too/long"
            ))
        }) else {
            panic!("an unresolvable socket path must be refused");
        };
        let message = error.to_string();
        assert!(message.contains("120 bytes"), "keeps the cause: {message}");
        assert!(
            message.contains("start the amaretto daemon"),
            "guidance: {message}"
        );
        assert!(message.contains("create/pair"), "guidance: {message}");
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_amaretto_profile_wins_over_daemon_discovery() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let socket = directory.path().join("saved.sock");
        let _daemon = hello_daemon(&socket);
        let amaretto = profiles::add_amaretto_profile(&store, &socket, directory.path())
            .expect("saved Amaretto profile");
        let saved = SavedProfiles::with(store, secrets);
        let resolved = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| {
                panic!("a saved profile must not consult daemon discovery")
            })
            .expect("the saved profile");
        assert_eq!(resolved[0].server, amaretto);
        assert!(!resolved[0].ephemeral);
    }

    #[test]
    fn codex_without_a_profile_does_not_discover_anything() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved = SavedProfiles::with(store, secrets);
        let Err(error) = saved.resolve_with_amaretto_socket(&[], Some(Harness::Codex), &|| {
            panic!("Codex must not consult daemon discovery")
        }) else {
            panic!("Codex without a profile must be refused");
        };
        assert!(
            error.to_string().contains("no saved Codex profile exists"),
            "{error}"
        );
    }
    #[tokio::test]
    async fn several_profiles_of_one_harness_are_not_chosen_silently() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        profiles::add_codex_profile(&store, &profiles::CodexRequest::default())
            .expect("first Codex profile");
        profiles::add_codex_profile(&store, &profiles::CodexRequest::default())
            .expect("second Codex profile");
        let saved = SavedProfiles::with(store, secrets);

        let Err(error) = saved.resolve(&[], Some(Harness::Codex)) else {
            panic!("two Codex profiles must not be chosen silently");
        };
        assert!(
            error.to_string().contains("pass --profile with one of"),
            "the refusal names the selector: {error}"
        );
        assert!(
            error.to_string().contains("Codex"),
            "the refusal lists both profiles: {error}"
        );
    }

    /// A test daemon that answers the Amaretto hello on its socket
    /// for as long as the guard lives, counting the connections it
    /// accepted so a test can prove a socket was probed exactly once.
    #[cfg(unix)]
    struct HelloDaemon {
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    #[cfg(unix)]
    impl HelloDaemon {
        fn connections(&self) -> usize {
            self.connections.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    #[cfg(unix)]
    impl Drop for HelloDaemon {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                // Stopping is best-effort: a panicked server thread must not turn the drop into a second panic.
                drop(handle.join());
            }
        }
    }

    #[cfg(unix)]
    fn hello_daemon(path: &std::path::Path) -> HelloDaemon {
        use std::io::Read;
        use std::io::Write;

        let listener =
            std::os::unix::net::UnixListener::bind(path).expect("bind a hello daemon socket");
        listener
            .set_nonblocking(true)
            .expect("daemon listener is nonblocking");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let thread_stop = stop.clone();
        let thread_connections = connections.clone();
        let handle = std::thread::spawn(move || loop {
            if thread_stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    thread_connections.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    // Timeouts only bound the fake server; the test does not depend on them.
                    drop(stream.set_read_timeout(Some(std::time::Duration::from_secs(2))));
                    // Timeouts only bound the fake server; the test does not depend on them.
                    drop(stream.set_write_timeout(Some(std::time::Duration::from_secs(2))));
                    let mut header = [0u8; 4];
                    if stream.read_exact(&mut header).is_ok() {
                        let length = usize::try_from(u32::from_be_bytes(header)).unwrap_or(0);
                        if length > 0 && length <= 8 * 1024 * 1024 {
                            let mut frame = vec![0u8; length];
                            if stream.read_exact(&mut frame).is_ok() {
                                let payload = concat!(
                                    "{\"t\":\"reply\",\"id\":1,\"body\":{\"ok\":true,",
                                    "\"result\":{\"protocol\":1,",
                                    "\"daemon\":\"amaretto-daemon/test\"}}}",
                                );
                                let mut reply = Vec::with_capacity(4 + payload.len());
                                reply.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                                reply.extend_from_slice(payload.as_bytes());
                                // The reply is best-effort: the client may already have hung up.
                                drop(stream.write_all(&reply));
                            }
                        }
                    }
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        });
        HelloDaemon {
            stop,
            connections,
            handle: Some(handle),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_hello_speaking_socket_answers_the_probe_exactly_once() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let socket = directory.path().join("amaretto-daemon.sock");
        let daemon = hello_daemon(&socket);
        assert!(super::daemon_answers(&socket, super::PROBE_TIMEOUT));
        assert_eq!(daemon.connections(), 1, "one probe connection");
    }

    #[cfg(unix)]
    #[test]
    fn a_listener_that_does_not_speak_hello_does_not_count_as_a_daemon() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let socket = directory.path().join("silent.sock");
        let listener =
            std::os::unix::net::UnixListener::bind(&socket).expect("bind a silent socket");
        std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        });
        assert!(!super::daemon_answers(
            &socket,
            std::time::Duration::from_millis(300),
        ));
    }

    #[test]
    fn a_dot_or_dotdot_cwd_spelling_lands_on_the_plain_directory() {
        let plain = super::location(super::Locality::Local, None).expect("current directory");
        assert_eq!(
            super::location(super::Locality::Local, Some(".")).expect("dot cwd"),
            plain,
            "--cwd . is the current directory"
        );
        assert_eq!(
            super::location(super::Locality::Local, Some("sub/../")).expect("dotdot cwd"),
            plain,
            "--cwd sub/../ is the current directory"
        );
        assert_eq!(
            super::normalize_path(std::path::Path::new("/a/b/../c/")),
            std::path::PathBuf::from("/a/c"),
            "an absolute spelling collapses lexically"
        );
        assert_eq!(
            super::normalize_path(std::path::Path::new("/../a")),
            std::path::PathBuf::from("/a"),
            "a .. at the root stays at the root"
        );
    }

    #[test]
    fn a_non_unicode_password_variable_is_named_not_dropped() {
        let absent = super::password_from_env_result(Err(std::env::VarError::NotPresent))
            .expect("absent is no password");
        assert!(absent.is_none());
        let present =
            super::password_from_env_result(Ok("secret".to_owned())).expect("text password");
        assert!(present.is_some());
        let err = super::password_from_env_result(Err(std::env::VarError::NotUnicode(
            std::ffi::OsString::from("not-unicode"),
        )))
        .expect_err("non-Unicode must be refused");
        assert!(
            err.to_string().contains("MARGARITA_PASSWORD"),
            "the refusal names the variable: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_payload_read_shares_the_header_deadline() {
        use std::io::Read;
        use std::io::Write;
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let socket = directory.path().join("slow.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind a slow socket");
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut header = [0u8; 4];
            if stream.read_exact(&mut header).is_err() {
                return;
            }
            let length = usize::try_from(u32::from_be_bytes(header)).unwrap_or(0);
            let mut frame = vec![0u8; length];
            if stream.read_exact(&mut frame).is_err() {
                return;
            }
            let payload = r#"{"t":"reply","id":1,"body":{"ok":true,"result":{"protocol":1,"daemon":"amaretto-daemon/test"}}}"#;
            // Header lands inside a 300ms probe window; the payload
            // lands 250ms later, outside what remains of it. A
            // fresh per-read window would accept this reply.
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(stream.write_all(&(payload.len() as u32).to_be_bytes()));
            std::thread::sleep(std::time::Duration::from_millis(250));
            drop(stream.write_all(payload.as_bytes()));
        });
        assert!(
            !super::daemon_answers(&socket, std::time::Duration::from_millis(300)),
            "one probe takes one deadline, not one per read"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hello_reply_validation_requires_a_real_amaretto_answer() {
        let good = br#"{"t":"reply","id":1,"body":{"ok":true,"result":{"protocol":1,"daemon":"amaretto-daemon/1.0"}}}"#;
        assert!(super::is_amaretto_hello_reply(good));
        let wrong_daemon = br#"{"t":"reply","id":1,"body":{"ok":true,"result":{"protocol":1,"daemon":"something-else/1.0"}}}"#;
        assert!(!super::is_amaretto_hello_reply(wrong_daemon));
        let wrong_protocol = br#"{"t":"reply","id":1,"body":{"ok":true,"result":{"protocol":99,"daemon":"amaretto-daemon/1.0"}}}"#;
        assert!(!super::is_amaretto_hello_reply(wrong_protocol));
        let refused = br#"{"t":"reply","id":1,"body":{"ok":false,"result":{"protocol":1,"daemon":"amaretto-daemon/1.0"}}}"#;
        assert!(!super::is_amaretto_hello_reply(refused));
        assert!(!super::is_amaretto_hello_reply(b"not json"));
    }

    #[cfg(unix)]
    #[test]
    fn a_dead_saved_amaretto_socket_falls_back_to_the_live_daemon() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let dead = directory.path().join("saved-dead.sock");
        let amaretto = profiles::add_amaretto_profile(&store, &dead, directory.path())
            .expect("saved Amaretto profile");
        let live = directory.path().join("amaretto-daemon.sock");
        let daemon = hello_daemon(&live);
        let saved = SavedProfiles::with(store, secrets);
        let found = live.clone();
        let resolved = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(found.clone()))
            .expect("the live daemon is attached in place of the dead saved socket");
        assert_eq!(resolved.len(), 1);
        assert!(
            !resolved[0].ephemeral,
            "the fallback keeps the saved profile, so it stays selectable"
        );
        assert_eq!(
            daemon.connections(),
            1,
            "the live socket is probed once, not twice"
        );
        assert_eq!(
            resolved[0].server, amaretto,
            "the saved profile keeps its identity on the live daemon, so its pins and drafts carry over"
        );
        assert_eq!(
            resolved[0].notice.as_deref(),
            Some(
                format!(
                    "Saved amaretto daemon at {} is not running; connected to the live daemon at {}.",
                    dead.display(),
                    live.display()
                )
                .as_str()
            ),
        );
        let stored = saved.stored().expect("stored profiles");
        assert!(
            stored.iter().any(|server| server.server() == amaretto),
            "the saved profile is neither overwritten nor deleted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_live_saved_amaretto_socket_is_used_without_a_notice() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let saved_socket = directory.path().join("saved.sock");
        let _daemon = hello_daemon(&saved_socket);
        let amaretto = profiles::add_amaretto_profile(&store, &saved_socket, directory.path())
            .expect("saved Amaretto profile");
        let saved = SavedProfiles::with(store, secrets);
        let resolved = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| {
                panic!("a live saved socket must not consult daemon discovery")
            })
            .expect("the saved profile");
        assert_eq!(resolved[0].server, amaretto);
        assert!(!resolved[0].ephemeral);
        assert_eq!(resolved[0].notice, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_dead_saved_socket_with_no_live_daemon_keeps_the_saved_profile() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let dead = directory.path().join("saved-dead.sock");
        let amaretto = profiles::add_amaretto_profile(&store, &dead, directory.path())
            .expect("saved Amaretto profile");
        let missing = directory.path().join("no-daemon.sock");
        let saved = SavedProfiles::with(store, secrets);
        let resolved = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(missing.clone()))
            .expect("the saved profile is still resolved as before");
        assert_eq!(resolved[0].server, amaretto);
        assert!(!resolved[0].ephemeral);
        assert_eq!(resolved[0].notice, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_discovered_socket_that_is_not_live_is_not_a_fallback() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let dead = directory.path().join("saved-dead.sock");
        let amaretto = profiles::add_amaretto_profile(&store, &dead, directory.path())
            .expect("saved Amaretto profile");
        // A socket file with no listener is still a socket to the file system.
        let stale = directory.path().join("stale.sock");
        drop(hello_daemon(&stale));
        let saved = SavedProfiles::with(store, secrets);
        let found = stale.clone();
        let resolved = saved
            .resolve_with_amaretto_socket(&[], Some(Harness::Amaretto), &|| Ok(found.clone()))
            .expect("the saved profile is kept");
        assert_eq!(resolved[0].server, amaretto);
        assert!(!resolved[0].ephemeral);
        assert_eq!(resolved[0].notice, None);
    }
}
