//! Select the primary OpenCode endpoint without managing the service process.

use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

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

pub(crate) struct Conversation {
    pub(crate) session: Option<SessionKey>,
    pub(crate) model: Option<ModelRef>,
    pub(crate) prompt: Option<String>,
    pub(crate) overview: bool,
}

pub(crate) fn location(remote: bool, directory: Option<&str>) -> Result<LocationKey> {
    if remote {
        return Ok(LocationKey::try_new(
            directory.context("pass a server directory with --cwd")?,
        )?);
    }
    let current = || env::current_dir().context("read the current directory");
    let path = match directory.map(PathBuf::from) {
        Some(path) if path.is_absolute() => path,
        Some(path) => current()?.join(path),
        None => current()?,
    };
    let path = path
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("the current directory isn't valid UTF-8; pass --cwd"))?;
    Ok(LocationKey::try_new(path)?)
}

pub struct Primary {
    pub endpoint: ServerEndpoint,
    pub credential: Option<Credential>,
    pub locality: ServerLocality,
}

impl Primary {
    pub fn resolve(url: Option<&str>, security: TransportSecurity) -> Result<Self> {
        if let Some(url) = url {
            let endpoint = ServerEndpoint::parse(url, security)?;
            let credential =
                env::var("MARGARITA_PASSWORD")
                    .ok()
                    .map(|password| Credential::Basic {
                        username: env::var("MARGARITA_USERNAME")
                            .unwrap_or_else(|_| "opencode".to_owned()),
                        password: SecretString::new(password),
                    });
            return Ok(Self {
                endpoint,
                credential,
                locality: ServerLocality::Remote,
            });
        }
        Self::discover(&platform_api::state_home()?)
    }

    fn discover(state_home: &Path) -> Result<Self> {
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
        )
    }

    fn from_candidates(
        candidates: impl Iterator<Item = Result<Option<platform_api::ServiceRegistration>>>,
    ) -> Result<Self> {
        for service in candidates {
            let Some(service) = service? else {
                continue;
            };
            let endpoint =
                ServerEndpoint::parse(service.url().as_str(), TransportSecurity::AllowPlaintext)?;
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
        anyhow::bail!("No local OpenCode service is registered. Check `opencode service status` or pass --server <url>.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_channel_precedes_local_and_local_is_the_fallback() {
        let registration = |port: u16| {
            platform_api::ServiceRegistration::parse(&format!(
                r#"{{"id":"svc_{port}","version":"2.4.3","url":"http://127.0.0.1:{port}","pid":1}}"#
            ))
            .expect("valid registration")
        };
        let default = registration(4100);
        let local = registration(4200);
        let primary = Primary::from_candidates(
            [Ok(Some(default.clone())), Ok(Some(local.clone()))].into_iter(),
        )
        .expect("the default channel is used");
        assert!(
            format!("{:?}", primary.endpoint).contains("4100"),
            "the released channel wins: {:?}",
            primary.endpoint
        );
        assert_eq!(primary.locality, ServerLocality::Local);
        let fallback = Primary::from_candidates([Ok(None), Ok(Some(local))].into_iter())
            .expect("the local channel is the fallback");
        assert!(
            format!("{:?}", fallback.endpoint).contains("4200"),
            "the local channel is used when the default is absent: {:?}",
            fallback.endpoint
        );
        assert_eq!(fallback.locality, ServerLocality::Local);
        let refused = Primary::from_candidates([Ok(None), Ok(None)].into_iter());
        assert!(refused.is_err(), "no registration is a clear failure");
    }

    #[test]
    fn absence_has_an_actionable_diagnostic() {
        let root = tempfile::tempdir().expect("temporary service state");
        let Err(error) = Primary::discover(root.path()) else {
            panic!("no registration was provided");
        };
        assert!(error.to_string().contains("opencode service status"));
    }

    #[test]
    fn refuses_a_malformed_registration_without_hiding_the_cause() {
        let root = tempfile::tempdir().expect("temporary service state");
        let file = ServiceRegistrationFile::new(root.path(), ServiceChannel::Default);
        std::fs::create_dir_all(file.path()).expect("make registration path a directory");
        let Err(error) = Primary::discover(root.path()) else {
            panic!("expected an invalid registration error");
        };
        assert!(error.to_string().contains("service.json"));
        assert!(error
            .downcast_ref::<platform_api::RegistrationError>()
            .is_some());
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
    /// read from the profile database. Nothing is persisted for it.
    pub(crate) ephemeral: bool,
}

/// The shared profile database and the platform credential store.
///
/// Both harnesses live in one database; a profile's family is fixed when it is
/// stored. The credential store is opened once and never falls back to a file.
pub(crate) struct SavedProfiles {
    store: Store,
    secrets: Box<dyn SecretStore>,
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
        let secrets = platform_api::PlatformSecretStore::open().context(
            "open the platform credential store; saved remote profiles need it and it never falls back to a file",
        )?;
        profiles::recover_unpairs(&store, &secrets).context("recover an interrupted unpair")?;
        Ok(Self {
            store,
            secrets: Box::new(secrets),
        })
    }

    /// Opens a profile store over an explicit credential store, for tests.
    #[cfg(test)]
    fn with(store: Store, secrets: Box<dyn SecretStore>) -> Self {
        Self { store, secrets }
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
            let connector = match profiles::registered_connector(
                &self.store,
                self.secrets.as_ref(),
                &server.identity(),
                profiles::ClientLimits::default(),
            )
            .with_context(|| {
                format!("prepare the connector for profile {}", display_name(server))
            })? {
                profiles::ProfileConnector::Configured(connector) => connector,
                profiles::ProfileConnector::Missing => anyhow::bail!(
                    "profile {} has no stored connection binding; pair it again",
                    display_name(server)
                ),
                profiles::ProfileConnector::NeedsExternalSetup => {
                    anyhow::bail!("{}", setup_reason(server))
                }
                _ => anyhow::bail!(
                    "profile {} reported a connector state this build does not know",
                    display_name(server)
                ),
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
        let password = env::var("MARGARITA_PASSWORD").ok().map(SecretString::new);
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
        let outcome = profiles::pair(&self.store, self.secrets.as_ref(), request, &options).await?;
        profiles::select_server(&self.store, outcome.resolved.server())
            .context("select the paired server")?;
        Ok(outcome)
    }

    /// Forgets one saved profile and its credential.
    pub(crate) fn unpair(&self, name: &str) -> Result<ServerId> {
        let stored = self.stored()?;
        let server = find_saved(&stored, name)?.server();
        let removed = profiles::unpair_server(&self.store, self.secrets.as_ref(), server)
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
    let path = amaretto_socket().map_err(|error| {
        anyhow::anyhow!(
            "no saved Amaretto profile exists and the default Amaretto socket could not be resolved ({error}); start the amaretto daemon, or create/pair a saved Amaretto profile first"
        )
    })?;
    if !is_socket(&path) {
        anyhow::bail!(
            "no saved Amaretto profile exists and no running Amaretto daemon was found at {}; start the amaretto daemon, or create/pair a saved Amaretto profile first",
            path.display()
        );
    }
    Ok(SavedProfile {
        server: ServerId::new(),
        harness: HarnessKind::Amaretto,
        connector: profiles::amaretto_socket_connector(&path),
        locality: ServerLocality::Local,
        ephemeral: true,
    })
}

fn is_socket(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        path.exists()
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
    if let Some(server) = stored.iter().find(|server| {
        server
            .alias()
            .is_some_and(|alias| alias.eq_ignore_ascii_case(wanted))
    }) {
        return Ok(server);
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
        return Ok(PathBuf::from(path));
    }
    let base = if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .or_else(|| env::var_os("APPDATA"))
            .map(PathBuf::from)
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
    }
    .context("set MARGARITA_PROFILE_DB when no platform data directory is available")?;
    Ok(base.join("sandcat").join("profiles.redb"))
}

#[cfg(test)]
mod saved_profile_tests {
    use fake_opencode::FakeServer;
    use platform_api::MemorySecretStore;
    use storage_redb::Store;

    use super::SavedProfiles;
    use crate::cli::Harness;

    fn open(directory: &std::path::Path) -> (Store, Box<dyn platform_api::SecretStore>) {
        let store = Store::open(&directory.join("profiles.redb")).expect("profile store");
        let secrets = MemorySecretStore::new();
        (store, Box::new(secrets))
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

    #[tokio::test]
    async fn amaretto_profile_resolves_by_harness_and_name() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let socket = directory.path().join("amaretto.sock");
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
        let _listener = tokio::net::UnixListener::bind(&socket).expect("bind daemon socket");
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

    #[test]
    fn a_saved_amaretto_profile_wins_over_daemon_discovery() {
        let directory = tempfile::tempdir().expect("temporary profile directory");
        let (store, secrets) = open(directory.path());
        let socket = directory.path().join("saved.sock");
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
}
