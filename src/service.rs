//! Startup and lifecycle integration with Sandcat's shared client core.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use client_core::ClientCoordinator;
use client_core::RetiredPrompt;
use client_core::ServerLocality;
use client_core::SessionSelection;
use identity::ServerId;
use identity::SessionKey;
use profiles::ClientLimits;
use profiles::Credential;
use profiles::ServerEndpoint;
use runtime::ServerCommand;
use runtime::ServerRegistry;
use runtime::ServerSnapshot;
use runtime::SupervisorConfig;
use storage_redb::StorageConfig;
use tokio::sync::broadcast;

/// Owns the runtime registry and shared application coordinator for Margarita.
///
/// The registry owns server supervisors and their shared storage worker. The
/// coordinator owns client navigation and draft state, while the snapshots
/// remain authoritative in the runtime.
pub(crate) struct ClientService {
    registry: ServerRegistry,
    coordinator: ClientCoordinator<String>,
    /// The connector each server was registered with, kept so an explicit
    /// reconnect can replace the connection under the same identity.
    connectors: std::collections::BTreeMap<ServerId, Arc<dyn harness_api::Connector>>,
}

/// The backend diagnostic for a catalog read that failed, if it did.
/// Mirrors the catalog picker's failure mapping so a failed read is
/// reported at once instead of being mistaken for a slow load.
/// The cannot-connect message, carrying the backend diagnostic when the
/// snapshot published one so a protocol mismatch names its cause.
/// How long an Offline connection with a recorded error is given to recover
/// before a startup wait reports it as unreachable.
///
/// Margarita only attaches to backends, but another frontend may have just
/// asked the local service to start. The supervisor redials a failed
/// connection at 1.0-1.5 s and again 2.0-2.5 s later, so a backend that is
/// ready within two seconds is reached by its second redial just under four
/// seconds. That covers a service still coming up while reporting a
/// genuinely missing socket or refused address well inside the old
/// thirty-second wait.
const CONNECTION_FAILURE_GRACE: Duration = Duration::from_secs(4);

/// Tracks how long a failed connection has stayed Offline with a diagnostic.
#[derive(Debug, Default)]
pub(crate) struct OfflineGrace {
    since: Option<tokio::time::Instant>,
}

impl OfflineGrace {
    /// Observes one snapshot and returns how much grace remains while the
    /// connection is Offline with an error. `Some(Duration::ZERO)` means the
    /// grace has elapsed and the wait should report the failure. A Ready
    /// status clears the window so a later drop gets a fresh one.
    pub(crate) fn observe(
        &mut self,
        status: runtime::ConnectionStatus,
        last_error: Option<&str>,
    ) -> Option<Duration> {
        if status == runtime::ConnectionStatus::Ready {
            self.since = None;
            return None;
        }
        if status != runtime::ConnectionStatus::Offline {
            return None;
        }
        // A dropped stream reports Offline without an error before the next
        // redial records one; starting the window here keeps that redial's
        // failure from adding another full grace.
        let since = *self.since.get_or_insert_with(tokio::time::Instant::now);
        if !last_error
            .map(str::trim)
            .is_some_and(|detail| !detail.is_empty())
        {
            return None;
        }
        Some(CONNECTION_FAILURE_GRACE.saturating_sub(since.elapsed()))
    }
}

pub(crate) fn cannot_connect_message(
    status: runtime::ConnectionStatus,
    last_error: Option<&str>,
) -> String {
    match last_error
        .map(str::trim)
        .filter(|detail| !detail.is_empty())
    {
        Some(detail) => format!("the selected server cannot connect ({status:?}): {detail}"),
        None => format!("the selected server cannot connect: {status:?}"),
    }
}

/// The failure message of a catalog that finished with Failed, if any.
fn model_catalog_failure<T>(catalog: &runtime::CatalogView<T>) -> Option<&str> {
    match &catalog.status {
        runtime::CatalogStatus::Failed { message } => Some(message.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod model_catalog_failure_tests {
    use super::model_catalog_failure;

    #[test]
    fn a_failed_catalog_names_its_message_and_loading_states_do_not() {
        let failed: runtime::CatalogView<harness_api::ModelInfo> = runtime::CatalogView {
            status: runtime::CatalogStatus::Failed {
                message: "boom".to_owned(),
            },
            items: std::sync::Arc::from([]),
        };
        assert_eq!(model_catalog_failure(&failed), Some("boom"));
        let loading: runtime::CatalogView<harness_api::ModelInfo> = runtime::CatalogView {
            status: runtime::CatalogStatus::Loading,
            items: std::sync::Arc::from([]),
        };
        assert_eq!(model_catalog_failure(&loading), None);
    }
}

impl ClientService {
    /// Opens the shared client registry on an existing Tokio runtime.
    pub(crate) fn try_new(
        database: impl AsRef<Path>,
        storage: StorageConfig,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self> {
        let registry = ServerRegistry::new(database, storage, runtime)
            .context("create shared server registry")?;
        Ok(Self {
            registry,
            coordinator: ClientCoordinator::new(),
            connectors: std::collections::BTreeMap::new(),
        })
    }

    /// Registers a server, attaches its shared handle, and applies its
    /// explicitly supplied locality to overview rows.
    ///
    /// `initial_session` is qualified by `server` and is opened by the
    /// supervisor after it connects. The coordinator route is selected later,
    /// after the corresponding session appears in a published snapshot.
    pub(crate) fn register_server(
        &mut self,
        server: ServerId,
        endpoint: ServerEndpoint,
        credential: Option<Credential>,
        initial_session: Option<SessionKey>,
        locality: ServerLocality,
    ) -> Result<ServerId> {
        let connector = profiles::opencode_connector(endpoint, credential, ClientLimits::default());
        self.register_connector(server, connector, initial_session, locality)
    }

    /// Registers a saved profile's prepared connector.
    ///
    /// The connector's harness is fixed by the stored profile. Registering it
    /// here starts nothing and touches no service; the supervisor owns the
    /// connection generation and publishes an independent snapshot.
    pub(crate) fn register_connector(
        &mut self,
        server: ServerId,
        connector: std::sync::Arc<dyn harness_api::Connector>,
        initial_session: Option<SessionKey>,
        locality: ServerLocality,
    ) -> Result<ServerId> {
        if let Some(session) = &initial_session {
            anyhow::ensure!(
                session.server() == server,
                "initial session {session} belongs to another server"
            );
        }

        self.connectors.insert(server, Arc::clone(&connector));
        let config = SupervisorConfig {
            server,
            connection: runtime::ConnectionSpec { connector },
            initial_session,
            storage: None,
            residency: runtime::ResidencyBudget::default(),
        };
        self.registry
            .register(config)
            .context("register the server supervisor")?;

        let handle = self
            .registry
            .handle(server)
            .context("registered supervisor did not provide a handle")?;
        self.coordinator.attach(handle);
        self.coordinator
            .set_server_locality(server, locality)
            .context("set the server locality")?;

        Ok(server)
    }

    /// The connector one server was registered with, for an explicit
    /// reconnect that keeps its identity.
    #[must_use]
    pub(crate) fn connector(&self, server: ServerId) -> Option<Arc<dyn harness_api::Connector>> {
        self.connectors.get(&server).cloned()
    }

    /// Subscribes to snapshot publications from all registered servers.
    #[must_use]
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Arc<ServerSnapshot>> {
        self.registry.subscribe()
    }

    /// Returns the latest authoritative snapshot for one registered server.
    #[must_use]
    pub(crate) fn snapshot(&self, server: ServerId) -> Option<Arc<ServerSnapshot>> {
        self.registry.snapshot(server)
    }

    pub(crate) async fn continue_session(
        &self,
        server: ServerId,
        location: &identity::LocationKey,
    ) -> Result<SessionKey> {
        self.ready_snapshot(server)
            .await?
            .sessions
            .iter()
            .filter(|item| {
                item.parent.is_none() && !item.archived && item.location == location.as_str()
            })
            .max_by_key(|item| (item.updated_ms, &item.key))
            .map(|item| item.key.clone())
            .context("no top-level session in this directory on the selected server")
    }

    pub(crate) async fn ready_snapshot(&self, server: ServerId) -> Result<Arc<ServerSnapshot>> {
        let mut updates = self
            .registry
            .handle(server)
            .context("the server is not registered")?
            .subscribe();
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut grace = OfflineGrace::default();
            loop {
                let snapshot = updates.borrow_and_update().clone();
                match snapshot.status {
                    runtime::ConnectionStatus::Ready => return Ok(snapshot),
                    runtime::ConnectionStatus::Unauthorized => {
                        anyhow::bail!("the selected server rejected the credentials")
                    }
                    runtime::ConnectionStatus::Incompatible
                    | runtime::ConnectionStatus::Stopped => {
                        anyhow::bail!(
                            "{}",
                            cannot_connect_message(snapshot.status, snapshot.last_error.as_deref())
                        );
                    }
                    _ => {}
                }
                let bound = grace.observe(snapshot.status, snapshot.last_error.as_deref());
                if bound == Some(Duration::ZERO) {
                    anyhow::bail!(
                        "{}",
                        cannot_connect_message(snapshot.status, snapshot.last_error.as_deref())
                    );
                }
                match bound {
                    Some(remaining) => {
                        if tokio::time::timeout(remaining, updates.changed())
                            .await
                            .is_ok_and(|changed| changed.is_ok())
                        {
                            continue;
                        }
                        // Either the grace elapsed or the supervisor stopped;
                        // the next pass reports the first and the change
                        // error the second.
                    }
                    None => updates
                        .changed()
                        .await
                        .context("the connection supervisor stopped")?,
                }
            }
        })
        .await
        .context("timed out connecting to the selected server")?
    }

    pub(crate) async fn validate_launch_model(
        &self,
        server: ServerId,
        location: &identity::LocationKey,
        model: &harness_api::ModelRef,
    ) -> Result<()> {
        let mut updates = self
            .registry
            .handle(server)
            .context("the server is not registered")?
            .subscribe();
        tokio::time::timeout(Duration::from_secs(30), async {
            // The catalog load is inside the same deadline as the wait for
            // its reply, so a catalog that never arrives cannot hang the
            // launch before the timeout even starts.
            self.load_catalogs(server, location.clone()).await?;
            let mut grace = OfflineGrace::default();
            loop {
                let snapshot = updates.borrow_and_update().clone();
                if snapshot.status == runtime::ConnectionStatus::Ready {
                    if let Some(catalog) = snapshot.catalog_for_location(location) {
                        if let Some(message) = model_catalog_failure(&catalog.models) {
                            anyhow::bail!(
                                "the model catalog failed to load for the target directory: {message}"
                            );
                        }
                    }
                    if let Some(models) = snapshot
                        .catalog_for_location(location)
                        .and_then(|catalog| catalog.models.loaded())
                    {
                        return harness_api::check_model(model, Some(models)).map_err(|reason| {
                            anyhow::anyhow!("the requested model or variant is unavailable at the target directory: {reason}")
                        });
                    }
                }
                match snapshot.status {
                    runtime::ConnectionStatus::Unauthorized => {
                        anyhow::bail!("the selected server rejected the credentials")
                    }
                    runtime::ConnectionStatus::Incompatible
                    | runtime::ConnectionStatus::Stopped => {
                        anyhow::bail!("{}", cannot_connect_message(snapshot.status, snapshot.last_error.as_deref()));
                    }
                    _ => {}
                }
                let bound = grace.observe(snapshot.status, snapshot.last_error.as_deref());
                if bound == Some(Duration::ZERO) {
                    anyhow::bail!("{}", cannot_connect_message(snapshot.status, snapshot.last_error.as_deref()));
                }
                match bound {
                    Some(remaining) => {
                        // A grace timeout loops to report the failure; a
                        // closed supervisor surfaces on the next await.
                        if tokio::time::timeout(remaining, updates.changed())
                            .await
                            .is_ok_and(|changed| changed.is_ok())
                        {
                            continue;
                        }
                    }
                    None => updates
                        .changed()
                        .await
                        .context("the connection supervisor stopped")?,
                }
            }
        })
        .await
        .context("timed out loading the model catalog for the target directory")?
    }

    /// Portable storage handle owned by this process's server registry.
    #[must_use]
    pub(crate) fn storage(&self) -> storage_redb::StorageHandle {
        self.registry.storage()
    }

    /// Shared client coordinator.
    #[must_use]
    pub(crate) const fn coordinator(&self) -> &ClientCoordinator<String> {
        &self.coordinator
    }

    /// Asks a server to read every catalog for `location` (models, agents,
    /// commands), e.g. for a blank new session there. Already loaded or
    /// in-flight catalogs are not read again.
    pub(crate) async fn load_catalogs(
        &self,
        server: ServerId,
        location: identity::LocationKey,
    ) -> Result<()> {
        self.request_location_catalogs(server, location)?.await
    }

    /// Captures a catalog read for the event loop to run off the input path.
    pub(crate) fn request_location_catalogs(
        &self,
        server: ServerId,
        location: identity::LocationKey,
    ) -> Result<impl std::future::Future<Output = Result<()>> + 'static> {
        let handle = self
            .registry
            .handle(server)
            .context("the server is not registered")?
            .clone();
        Ok(async move {
            handle
                .load_catalogs(location)
                .await
                .context("request the location catalogs")
        })
    }

    /// Captures a read of the server's configured default for `directory`.
    pub(crate) fn request_default_model(
        &self,
        server: ServerId,
        directory: String,
    ) -> Result<impl std::future::Future<Output = Result<Option<harness_api::ModelRef>>> + 'static>
    {
        let handle = self
            .registry
            .handle(server)
            .context("the server is not registered")?
            .clone();
        Ok(async move {
            let model = handle
                .default_model(directory)
                .await
                .context("read the default model")?
                .map_err(|reason| anyhow::anyhow!(reason))?;
            Ok(model.map(|model| harness_api::ModelRef {
                id: model.model_id().to_owned(),
                provider_id: model.provider_id.clone(),
                variant: None,
            }))
        })
    }

    /// Mutable client coordinator for frontend-owned navigation and drafts.
    pub(crate) fn coordinator_mut(&mut self) -> &mut ClientCoordinator<String> {
        &mut self.coordinator
    }

    /// Requests the exact server session be opened, then updates visible
    /// navigation after the runtime accepts the command into its mailbox.
    ///
    /// Sending first keeps the current route intact when the supervisor has
    /// already stopped. The session must already be present in the server's
    /// catalog or active conversation snapshot.
    pub(crate) async fn select_session(&mut self, session: &SessionKey) -> Result<()> {
        let server = session.server();
        let snapshot = self
            .registry
            .snapshot(server)
            .with_context(|| format!("server {server} is not registered"))?;
        let is_known = snapshot
            .sessions
            .iter()
            .any(|summary| summary.key == *session)
            || snapshot
                .active
                .as_ref()
                .is_some_and(|active| active.key == *session);
        anyhow::ensure!(is_known, "session {session} is not in the server snapshot");

        let selection = SessionSelection::new(server, session.clone())
            .context("session selection has inconsistent server identity")?;
        let handle = self
            .registry
            .handle(server)
            .with_context(|| format!("server {server} is not registered"))?;
        handle
            .send(ServerCommand::OpenSession(session.clone()))
            .await
            .with_context(|| format!("request opening session {session}"))?;

        self.coordinator
            .select(selection)
            .context("select session in client navigation")?;
        Ok(())
    }

    /// Retires client-owned outstanding prompts, then shuts down all
    /// supervisors and the shared storage worker.
    pub(crate) async fn shutdown(mut self) -> Result<Vec<RetiredPrompt<String>>> {
        let retired_prompts = self.coordinator.shutdown();
        self.registry
            .shutdown()
            .await
            .context("shut down server registry")?;
        Ok(retired_prompts)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use client_core::ComposerAction;
    use client_core::ComposerContent;
    use client_core::PromptSettlement;
    use client_core::ServerLocality;
    use fake_opencode::server::FakeConfig;
    use fake_opencode::FakeServer;
    use harness_api::PromptDraft;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use profiles::ServerEndpoint;
    use profiles::TransportSecurity;
    use runtime::ConnectionStatus;
    use runtime::SubmissionOutcome;
    use storage_redb::StorageConfig;
    use tempfile::tempdir;
    use tokio::sync::broadcast;

    #[cfg(unix)]
    use amaretto_proto::client::CommandInfo as ProtoCommand;
    #[cfg(unix)]
    use amaretto_proto::client::ModelStatus;
    #[cfg(unix)]
    use amaretto_proto::client::Prompt;
    #[cfg(unix)]
    use amaretto_proto::client::PromptKind;
    #[cfg(unix)]
    use amaretto_proto::client::ProviderStatus;
    #[cfg(unix)]
    use amaretto_proto::events::PromptChoice;
    #[cfg(unix)]
    use fake_amaretto::assistant_message_event;
    #[cfg(unix)]
    use fake_amaretto::session_meta;
    #[cfg(unix)]
    use fake_amaretto::turn_ended_event;
    #[cfg(unix)]
    use fake_amaretto::turn_started_event;
    #[cfg(unix)]
    use fake_amaretto::user_message_event;
    #[cfg(unix)]
    use fake_amaretto::FakeDaemon;
    #[cfg(unix)]
    use fake_amaretto::Scenario;
    #[cfg(unix)]
    use fake_amaretto::SessionScenario;
    #[cfg(unix)]
    use harness_api::AnswerValue;
    #[cfg(unix)]
    use harness_api::FormAnswer;
    #[cfg(unix)]
    use harness_api::PermissionReply;

    use super::ClientService;

    const WAIT: Duration = Duration::from_secs(10);

    fn session_key(server: ServerId) -> SessionKey {
        SessionKey::new(
            server,
            SessionId::try_new("ses_long").expect("valid fake session id"),
        )
    }

    async fn wait_for_active_session(
        service: &ClientService,
        updates: &mut broadcast::Receiver<Arc<runtime::ServerSnapshot>>,
        server: ServerId,
        expected: &SessionKey,
    ) -> Arc<runtime::ServerSnapshot> {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if snapshot.status == ConnectionStatus::Ready
                    && snapshot
                        .active
                        .as_ref()
                        .is_some_and(|active| &active.key == expected)
                {
                    return snapshot;
                }
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "server did not publish its initial session"
            );
            match tokio::time::timeout(remaining, updates.recv()).await {
                Ok(Ok(snapshot)) if snapshot.server == server => {
                    if snapshot.status == ConnectionStatus::Ready
                        && snapshot
                            .active
                            .as_ref()
                            .is_some_and(|active| &active.key == expected)
                    {
                        return snapshot;
                    }
                }
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    panic!("server snapshot subscription closed unexpectedly")
                }
                Err(_) => panic!("timed out waiting for server snapshot"),
            }
        }
    }

    async fn wait_for_inbox_text(
        service: &ClientService,
        updates: &mut broadcast::Receiver<Arc<runtime::ServerSnapshot>>,
        server: ServerId,
        text: &str,
    ) -> Arc<runtime::ServerSnapshot> {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if snapshot.inbox.iter().any(|item| item.payload.text == text) {
                    return snapshot;
                }
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "accepted prompt did not appear in the inbox"
            );
            match tokio::time::timeout(remaining, updates.recv()).await {
                Ok(Ok(snapshot)) if snapshot.server == server => {
                    if snapshot.inbox.iter().any(|item| item.payload.text == text) {
                        return snapshot;
                    }
                }
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    panic!("server snapshot subscription closed unexpectedly")
                }
                Err(_) => panic!("timed out waiting for accepted prompt snapshot"),
            }
        }
    }

    #[tokio::test]
    async fn a_failed_catalog_read_bails_from_launch_validation_without_timing_out() {
        // A model entry that cannot decode makes the whole catalog
        // read fail, so the runtime slot reports Failed. Driving
        // validate_launch_model itself (not just the message
        // helper) proves the wait loop bails on that status
        // instead of holding out for its 30-second deadline.
        let mut config = FakeConfig::long(1);
        config.models = vec![serde_json::json!("not-a-model-object")];
        let fake = FakeServer::start(config).await.expect("fake server");
        let directory = tempdir().expect("temporary database directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        service
            .register_server(
                server,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("valid fake endpoint"),
                None,
                None,
                ServerLocality::Local,
            )
            .expect("register fake server");
        let location = identity::LocationKey::try_new("/srv/long").expect("fixture directory");
        let model = harness_api::ModelRef {
            provider_id: "p".to_owned(),
            id: "m".to_owned(),
            variant: None,
        };
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            service.validate_launch_model(server, &location, &model),
        )
        .await
        .expect("launch validation settles well inside its own 30s deadline");
        let error = outcome.expect_err("a failed catalog read must be refused");
        let text = format!("{error:#}");
        assert!(
            text.contains("failed to load"),
            "the refusal names the failed read, not a timeout: {text}"
        );
        assert!(
            !text.contains("timed out"),
            "the refusal is not the generic timeout: {text}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the bail is prompt, not the full deadline"
        );
        service.shutdown().await.expect("graceful client shutdown");
        fake.shutdown();
    }

    #[test]
    fn cannot_connect_carries_the_backend_diagnostic() {
        assert_eq!(
            super::cannot_connect_message(
                runtime::ConnectionStatus::Incompatible,
                Some("protocol mismatch on socket x"),
            ),
            "the selected server cannot connect (Incompatible): protocol mismatch on socket x"
        );
        assert_eq!(
            super::cannot_connect_message(runtime::ConnectionStatus::Stopped, None),
            "the selected server cannot connect: Stopped"
        );
    }

    #[tokio::test]
    async fn authentication_failure_is_actionable_and_never_echoes_the_secret() {
        let mut config = FakeConfig::long(1);
        config.password = Some("correct-horse-battery".to_owned());
        let fake = FakeServer::start(config).await.expect("fake server");
        let directory = tempdir().expect("temporary database directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        service
            .register_server(
                server,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("valid fake endpoint"),
                None,
                None,
                ServerLocality::Local,
            )
            .expect("register fake server");
        let error = service
            .ready_snapshot(server)
            .await
            .expect_err("a missing credential must be refused");
        let text = format!("{error:#}");
        assert!(
            text.contains("rejected the credentials"),
            "actionable cause: {text}"
        );
        assert!(
            !text.contains("correct-horse-battery"),
            "the secret must never appear: {text}"
        );
        service.shutdown().await.expect("graceful client shutdown");
        fake.shutdown();
    }

    #[tokio::test]
    async fn continue_selects_the_most_recent_session_on_the_exact_host() {
        let database = tempdir().expect("temporary database directory");
        let first_fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("first fake server");
        let second_fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("second fake server");
        let mut service = ClientService::try_new(
            database.path().join("margarita.redb"),
            StorageConfig::default(),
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
                        .expect("valid fake endpoint"),
                    None,
                    None,
                    ServerLocality::Local,
                )
                .expect("register fake server");
            service
                .ready_snapshot(server)
                .await
                .expect("fake host ready");
        }
        let location = identity::LocationKey::try_new("/srv/long").expect("fixture directory");
        let first = service
            .continue_session(first_server, &location)
            .await
            .expect("first host continues its own session");
        let second = service
            .continue_session(second_server, &location)
            .await
            .expect("second host continues its own session");
        assert_eq!(first, session_key(first_server));
        assert_eq!(second, session_key(second_server));
        assert_ne!(first, second, "identical upstream IDs stay qualified");
        service.shutdown().await.expect("graceful client shutdown");
        first_fake.shutdown();
        second_fake.shutdown();
    }

    #[tokio::test]
    async fn export_preserves_source_and_an_existing_destination() {
        let directory = tempdir().expect("temporary export directory");
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("start fake server");
        let server = ServerId::new();
        let session = session_key(server);
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let mut updates = service.subscribe();
        let endpoint = ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
            .expect("valid fake endpoint");
        service
            .register_server(
                server,
                endpoint,
                None,
                Some(session.clone()),
                ServerLocality::Local,
            )
            .expect("register fake server");
        wait_for_active_session(&service, &mut updates, server, &session).await;
        service
            .select_session(&session)
            .await
            .expect("select fake session");
        let coordinator = service.coordinator();
        let target = coordinator.action_target(&session).expect("export target");
        let handle = coordinator.servers().handle(server).expect("server handle");
        let destination = directory.path().join("transcript.json");

        let count = crate::export::export(handle.clone(), target.clone(), destination.clone())
            .await
            .expect("save authoritative transcript");
        assert!(count > 0);
        let existing = std::fs::read(&destination).expect("read transcript");
        let document: serde_json::Value = serde_json::from_slice(&existing).expect("valid JSON");
        assert_eq!(document["schema"], "sandcat.transcript.v2");

        let error = crate::export::export(handle.clone(), target, destination.clone())
            .await
            .expect_err("reject a duplicate path");
        assert!(error.to_string().contains("already exists"));
        assert_eq!(
            std::fs::read(destination).expect("read existing file"),
            existing
        );
        service.shutdown().await.expect("graceful client shutdown");
        fake.shutdown();
    }

    #[tokio::test]
    async fn two_server_admission_keeps_identical_session_ids_qualified() {
        let database = tempdir().expect("temporary database directory");
        let first_fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("start first fake server");
        let second_fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("start second fake server");

        let mut service = ClientService::try_new(
            database.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let mut updates = service.subscribe();
        let first_server = ServerId::new();
        let second_server = ServerId::new();
        let first_session = session_key(first_server);
        let second_session = session_key(second_server);

        for (server, fake, session) in [
            (first_server, &first_fake, &first_session),
            (second_server, &second_fake, &second_session),
        ] {
            let endpoint =
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("valid fake endpoint");
            service
                .register_server(
                    server,
                    endpoint,
                    None,
                    Some(session.clone()),
                    ServerLocality::Local,
                )
                .expect("register fake server");
        }

        let first_snapshot =
            wait_for_active_session(&service, &mut updates, first_server, &first_session).await;
        let second_snapshot =
            wait_for_active_session(&service, &mut updates, second_server, &second_session).await;

        assert_eq!(
            first_snapshot.active.as_ref().map(|active| &active.key),
            Some(&first_session)
        );
        assert_eq!(
            second_snapshot.active.as_ref().map(|active| &active.key),
            Some(&second_session)
        );
        assert_ne!(first_session, second_session);

        service
            .select_session(&second_session)
            .await
            .expect("open and select exact second server session");
        assert_eq!(
            service.coordinator().navigation().session(),
            Some(&second_session),
            "navigation must retain the server-qualified session identity"
        );

        let prompt_text = "admit through the attached second server";
        let prompt = PromptDraft {
            text: prompt_text.to_owned(),
            ..PromptDraft::default()
        };
        let outcome = service
            .coordinator_mut()
            .prepare_prompt(
                &second_session,
                ComposerAction::Send,
                prompt_text.to_owned(),
                prompt,
            )
            .expect("prepare prompt for the selected server")
            .dispatch()
            .await;
        assert!(
            matches!(&outcome.result, Ok(SubmissionOutcome::Accepted { .. })),
            "fake server should acknowledge prompt admission: {outcome:?}"
        );
        assert!(matches!(
            service.coordinator_mut().settle_prompt(
                outcome,
                Some(&second_session),
                ComposerContent::Empty
            ),
            PromptSettlement::Finished(_)
        ));
        let admitted =
            wait_for_inbox_text(&service, &mut updates, second_server, prompt_text).await;
        assert!(
            admitted
                .inbox
                .iter()
                .any(|item| item.payload.text == prompt_text),
            "the accepted prompt should be present in the canonical inbox snapshot"
        );

        let retired = service.shutdown().await.expect("graceful client shutdown");
        assert!(
            retired.is_empty(),
            "no prompts were submitted in this scenario"
        );
        first_fake.shutdown();
        second_fake.shutdown();
    }

    async fn wait_for_status(
        service: &ClientService,
        server: ServerId,
        wanted: ConnectionStatus,
    ) -> Arc<runtime::ServerSnapshot> {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if snapshot.status == wanted {
                    return snapshot;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server {server} did not reach {wanted:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn mixed_harness_rows_stay_independent_across_an_opencode_reconnect() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake OpenCode server");
        let directory = tempdir().expect("temporary database directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let opencode = ServerId::new();
        service
            .register_server(
                opencode,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("valid fake endpoint"),
                None,
                None,
                ServerLocality::Local,
            )
            .expect("register the fake OpenCode server");
        let codex = ServerId::new();
        // A Codex profile with no reachable app-server settles as incompatible
        // without starting anything. It is a second, independent service row.
        let missing = directory.path().join("no-codex-here");
        service
            .register_connector(
                codex,
                Arc::new(backend_codex::CodexConnector(
                    backend_codex::CodexSettings::new(missing),
                )),
                None,
                ServerLocality::Local,
            )
            .expect("register the Codex connector");

        let opencode_before = service
            .ready_snapshot(opencode)
            .await
            .expect("the OpenCode row becomes ready");
        let codex_before = wait_for_status(&service, codex, ConnectionStatus::Incompatible).await;
        assert_ne!(opencode_before.server, codex_before.server);
        assert_eq!(
            codex_before.status,
            ConnectionStatus::Incompatible,
            "the Codex row reports its own connection failure"
        );
        assert_eq!(
            opencode_before.status,
            ConnectionStatus::Ready,
            "the OpenCode row is unaffected by the Codex row"
        );

        // Force the OpenCode transport to reconnect. The Codex row must keep
        // its own generation and status throughout.
        let codex_epoch = codex_before.epoch;
        fake.state().disconnect_event_streams().await;
        let _offline = wait_for_status(&service, opencode, ConnectionStatus::Offline).await;
        let opencode_after = wait_for_status(&service, opencode, ConnectionStatus::Ready).await;
        assert_ne!(
            opencode_after.epoch, opencode_before.epoch,
            "a reconnect advances only the reconnected service"
        );
        let codex_after = service
            .snapshot(codex)
            .expect("the Codex snapshot survives");
        assert_eq!(codex_after.epoch, codex_epoch);
        assert_eq!(codex_after.status, ConnectionStatus::Incompatible);

        service.shutdown().await.expect("graceful client shutdown");
        fake.shutdown();
    }

    #[cfg(unix)]
    const AMARETTO_SID: &str = "ses_amaretto";

    #[cfg(unix)]
    fn amaretto_key(server: ServerId) -> SessionKey {
        SessionKey::new(
            server,
            SessionId::try_new(AMARETTO_SID).expect("valid fake Amaretto session id"),
        )
    }

    #[cfg(unix)]
    fn approval_prompt() -> Prompt {
        Prompt {
            prompt_id: "p-0123456789abcdef".to_owned(),
            tool_call_id: "call_1".to_owned(),
            title: "Run shell command?".to_owned(),
            detail: "cargo test".to_owned(),
            choices: vec![
                PromptChoice {
                    id: "approve_once".to_owned(),
                    key: "y".to_owned(),
                    label: "Allow once".to_owned(),
                },
                PromptChoice {
                    id: "deny".to_owned(),
                    key: "n".to_owned(),
                    label: "Deny".to_owned(),
                },
            ],
            kind: PromptKind::Approval,
            allow_text: false,
            text_placeholder: None,
            timeout_s: None,
            via_child: None,
            questions: Vec::new(),
        }
    }

    #[cfg(unix)]
    fn question_prompt() -> Prompt {
        Prompt {
            prompt_id: "p-fedcba9876543210".to_owned(),
            tool_call_id: "call_2".to_owned(),
            title: "Which colour?".to_owned(),
            detail: String::new(),
            // No predefined choices: a free-text question. Choice-bearing
            // questions currently cannot be answered through the
            // coordinator at all, because the backend labels them with
            // field kind "select" and the runtime form validation
            // rejects that kind. See docs/phase3-notes/repair-fake.md.
            choices: Vec::new(),
            kind: PromptKind::Question,
            allow_text: true,
            text_placeholder: Some("type an answer".to_owned()),
            timeout_s: None,
            via_child: None,
            questions: Vec::new(),
        }
    }

    /// Registers a stored Amaretto profile against the fake daemon, exactly
    /// as a resolved saved profile would be: the profile store owns the
    /// socket, `profiles::amaretto_connector` builds the connector, and
    /// Margarita's service registers it with the session already open.
    /// Nothing here starts a daemon; the fake is already listening.
    #[cfg(unix)]
    fn amaretto_service(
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
        let session = amaretto_key(server);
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

    #[cfg(unix)]
    async fn wait_for_amaretto_snapshot<F>(
        service: &ClientService,
        server: ServerId,
        what: &str,
        predicate: F,
    ) -> Arc<runtime::ServerSnapshot>
    where
        F: Fn(&runtime::ServerSnapshot) -> bool,
    {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if predicate(&snapshot) {
                    return snapshot;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}: {:?}",
                service.snapshot(server).map(|snapshot| (
                    snapshot.status,
                    snapshot.sessions.len(),
                    snapshot.permissions.len(),
                    snapshot.forms.len(),
                    snapshot.models.len(),
                    snapshot.commands.len(),
                    snapshot.last_error.clone(),
                ))
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    fn active_bodies(snapshot: &runtime::ServerSnapshot) -> Vec<String> {
        snapshot
            .active
            .as_ref()
            .map(|active| active.items.iter().map(|item| item.body.clone()).collect())
            .unwrap_or_default()
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn amaretto_profile_lists_attaches_and_runs_a_turn_to_completion() {
        let directory = tempdir().expect("temporary Amaretto directory");
        let mut meta = session_meta(AMARETTO_SID);
        meta.cwd = directory
            .path()
            .to_str()
            .expect("temporary path is text")
            .to_owned();
        let scenario = Scenario::default()
            .with_session(
                SessionScenario::new(meta)
                    .event(turn_started_event(1, "t-1"))
                    .event(user_message_event(2, "earlier prompt"))
                    .event(assistant_message_event(3, "earlier answer"))
                    .event(turn_ended_event(4, "t-1", "end_turn"))
                    .commands(vec![
                        ProtoCommand {
                            name: "status".to_owned(),
                            args: String::new(),
                            description: "Show status".to_owned(),
                            hidden: false,
                        },
                        ProtoCommand {
                            name: "compact".to_owned(),
                            args: String::new(),
                            description: "Compact context".to_owned(),
                            hidden: false,
                        },
                    ]),
            )
            .with_model(ModelStatus {
                model_ref: "fake/test-model".to_owned(),
                autocompact_at_tokens: Some(400_000),
                prompt_caching: true,
                vision: true,
                pdf: false,
                variants: Vec::new(),
            })
            .with_provider(ProviderStatus {
                name: "fake".to_owned(),
                auth_configured: true,
            });
        let daemon = FakeDaemon::start(scenario).await.expect("bind fake daemon");
        let (mut service, server, session) =
            amaretto_service(directory.path(), daemon.socket_path());
        let mut updates = service.subscribe();

        // The profile connects, lists the session, and the initial session
        // attaches with its replayed history.
        let ready = service
            .ready_snapshot(server)
            .await
            .expect("the Amaretto profile becomes ready");
        assert!(
            ready.sessions.iter().any(|item| item.key == session),
            "the listed sessions carry the fake session qualified by the profile server"
        );
        let attached = wait_for_active_session(&service, &mut updates, server, &session).await;
        assert!(
            active_bodies(&attached)
                .iter()
                .any(|body| body == "earlier answer"),
            "attach replays the scripted history into the active conversation"
        );

        // Models come from daemon.status; commands from the attach push.
        let location = identity::LocationKey::try_new(directory.path().to_str().expect("text"))
            .expect("fixture directory");
        service
            .load_catalogs(server, location)
            .await
            .expect("load the Amaretto catalogs");
        let catalogued = wait_for_amaretto_snapshot(
            &service,
            server,
            "model and command catalogs",
            |snapshot| !snapshot.models.is_empty() && !snapshot.commands.is_empty(),
        )
        .await;
        assert_eq!(catalogued.models.len(), 1);
        assert_eq!(catalogued.models[0].provider_id, "fake");
        assert_eq!(catalogued.models[0].id, "test-model");
        assert!(catalogued.models[0].enabled);
        let names: Vec<&str> = catalogued
            .commands
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(names, vec!["status", "compact"]);
        assert_eq!(
            catalogued.commands[1].description.as_deref(),
            Some("Compact context")
        );

        // Send a prompt through the coordinator. The fake echoes it back
        // and closes the turn; the snapshot must show the answer with the
        // session no longer busy.
        let prompt_text = "hello amaretto";
        let outcome = service
            .coordinator_mut()
            .prepare_prompt(
                &session,
                ComposerAction::Send,
                prompt_text.to_owned(),
                PromptDraft {
                    text: prompt_text.to_owned(),
                    ..PromptDraft::default()
                },
            )
            .expect("prepare prompt for the Amaretto session")
            .dispatch()
            .await;
        assert!(
            matches!(&outcome.result, Ok(SubmissionOutcome::Accepted { .. })),
            "the fake daemon should acknowledge prompt admission: {outcome:?}"
        );
        assert!(matches!(
            service.coordinator_mut().settle_prompt(
                outcome,
                Some(&session),
                ComposerContent::Empty
            ),
            PromptSettlement::Finished(_)
        ));
        let echo = format!("echo: {prompt_text}");
        let finished = wait_for_amaretto_snapshot(
            &service,
            server,
            "the echoed answer with the turn closed",
            |snapshot| {
                active_bodies(snapshot).iter().any(|body| body == &echo)
                    && snapshot
                        .sessions
                        .iter()
                        .any(|item| item.key == session && !item.busy)
            },
        )
        .await;
        assert!(
            finished
                .active
                .as_ref()
                .expect("active conversation")
                .items
                .iter()
                .any(|item| item.kind == projection::ItemKind::AssistantText && item.body == echo),
            "the turn ends with the fake assistant answer in the transcript"
        );
        let inputs = daemon.received_of_type(amaretto_proto::client::SESSION_INPUT);
        assert_eq!(
            inputs.len(),
            1,
            "exactly one input frame reached the daemon"
        );
        assert_eq!(inputs[0].body["text"], prompt_text);

        service.shutdown().await.expect("graceful client shutdown");
        daemon.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn amaretto_permission_and_question_prompts_are_answered_through_the_coordinator() {
        let directory = tempdir().expect("temporary Amaretto directory");
        let mut meta = session_meta(AMARETTO_SID);
        meta.cwd = directory
            .path()
            .to_str()
            .expect("temporary path is text")
            .to_owned();
        let prompt = approval_prompt();
        let scenario = Scenario::default().with_session(
            SessionScenario::new(meta)
                .event(user_message_event(1, "earlier prompt"))
                .prompt(prompt.clone()),
        );
        let daemon = FakeDaemon::start(scenario).await.expect("bind fake daemon");
        let (mut service, server, session) =
            amaretto_service(directory.path(), daemon.socket_path());
        let mut updates = service.subscribe();

        drop(wait_for_active_session(&service, &mut updates, server, &session).await);

        // The approval seeded on attach surfaces as a pending permission.
        let pending = wait_for_amaretto_snapshot(
            &service,
            server,
            "the seeded approval permission",
            |snapshot| {
                snapshot
                    .permissions
                    .iter()
                    .any(|view| view.request.id.as_str() == prompt.prompt_id)
            },
        )
        .await;
        let view = pending
            .permissions
            .iter()
            .find(|view| view.request.id.as_str() == prompt.prompt_id)
            .expect("the approval permission")
            .clone();
        assert_eq!(view.request.action, "Run shell command?");
        assert!(view.request.decisions.contains(&PermissionReply::Once));
        assert!(view.request.decisions.contains(&PermissionReply::Reject));
        let outcome = service
            .coordinator_mut()
            .prepare_permission_reply(&session, &view, PermissionReply::Once)
            .expect("prepare the permission reply")
            .dispatch()
            .await;
        assert!(
            outcome.result.is_ok(),
            "allowing once should be admitted: {outcome:?}"
        );
        drop(
            wait_for_amaretto_snapshot(&service, server, "the permission to clear", |snapshot| {
                snapshot.permissions.is_empty()
            })
            .await,
        );
        let responded = daemon.received_of_type(amaretto_proto::client::SESSION_RESPOND);
        assert_eq!(responded.len(), 1);
        assert_eq!(responded[0].body["prompt_id"], prompt.prompt_id);
        assert_eq!(responded[0].body["choice"], "approve_once");

        // A question pushed live becomes a one-field form; a free-text
        // answer goes back as the daemon's __text choice.
        let question = question_prompt();
        daemon.set_prompt(AMARETTO_SID, &question);
        let pending_form =
            wait_for_amaretto_snapshot(&service, server, "the live question form", |snapshot| {
                snapshot
                    .forms
                    .iter()
                    .any(|view| view.form.id.as_str() == question.prompt_id)
            })
            .await;
        let form_view = pending_form
            .forms
            .iter()
            .find(|view| view.form.id.as_str() == question.prompt_id)
            .expect("the question form")
            .clone();
        assert_eq!(form_view.form.fields.len(), 1);
        let field = form_view.form.fields[0].key.clone();
        assert!(
            form_view.form.fields[0].custom,
            "the question allows free text"
        );
        let mut answer = FormAnswer::new();
        answer.insert(field, AnswerValue::Text("blue".to_owned()));
        let outcome = service
            .coordinator_mut()
            .prepare_form_reply(&session, &form_view, answer)
            .expect("prepare the form reply")
            .dispatch()
            .await;
        assert!(
            outcome.result.is_ok(),
            "answering the question should be admitted: {outcome:?}"
        );
        drop(
            wait_for_amaretto_snapshot(&service, server, "the form to clear", |snapshot| {
                snapshot.forms.is_empty()
            })
            .await,
        );
        let responded = daemon.received_of_type(amaretto_proto::client::SESSION_RESPOND);
        assert_eq!(responded.len(), 2);
        assert_eq!(responded[1].body["prompt_id"], question.prompt_id);
        assert_eq!(responded[1].body["choice"], "__text");
        assert_eq!(responded[1].body["text"], "blue");

        service.shutdown().await.expect("graceful client shutdown");
        daemon.shutdown().await;
    }

    /// A connector that refuses until a backend has had time to start, then
    /// delegates to the real fake server connector.
    #[derive(Debug)]
    struct DelayedConnector {
        inner: Arc<dyn harness_api::Connector>,
        ready_at: std::time::Instant,
    }

    impl harness_api::Connector for DelayedConnector {
        fn connect(
            &self,
            server: ServerId,
            epoch: identity::ConnectionEpoch,
        ) -> Result<Arc<dyn harness_api::Connection>, harness_api::BackendError> {
            if std::time::Instant::now() < self.ready_at {
                return Err(harness_api::BackendError::new(
                    harness_api::ErrorKind::Transport,
                    "the backend is still starting",
                ));
            }
            self.inner.connect(server, epoch)
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_amaretto_socket_reports_its_reason_promptly() {
        let directory = tempdir().expect("temporary database directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        let socket = directory.path().join("missing-amaretto.sock");
        service
            .register_connector(
                server,
                profiles::amaretto_socket_connector(&socket),
                None,
                ServerLocality::Local,
            )
            .expect("register the missing Amaretto socket");
        let started = std::time::Instant::now();
        let error = tokio::time::timeout(Duration::from_secs(5), service.ready_snapshot(server))
            .await
            .expect("an unreachable backend must report inside five seconds")
            .expect_err("a missing socket cannot connect");
        let text = format!("{error:#}");
        assert!(
            text.contains("cannot connect"),
            "the refusal uses the cannot-connect message: {text}"
        );
        assert!(
            text.contains(&socket.display().to_string()),
            "the refusal keeps the backend diagnostic naming the socket: {text}"
        );
        assert!(
            !text.contains("timed out connecting"),
            "the refusal is not the generic thirty-second timeout: {text}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "reported promptly: {:?}",
            started.elapsed()
        );
        service.shutdown().await.expect("graceful client shutdown");
    }

    #[tokio::test]
    async fn a_refused_opencode_address_reports_its_reason_promptly() {
        // Bound but never listening: connections are refused, and no other
        // test can be given the port while this socket is open.
        let refusing = tokio::net::TcpSocket::new_v4().expect("a TCP socket");
        refusing
            .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("bind a loopback port");
        let port = refusing.local_addr().expect("bound address").port();
        let directory = tempdir().expect("temporary database directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        service
            .register_server(
                server,
                ServerEndpoint::parse(
                    &format!("http://127.0.0.1:{port}"),
                    TransportSecurity::AllowPlaintext,
                )
                .expect("valid refused endpoint"),
                None,
                None,
                ServerLocality::Remote,
            )
            .expect("register the refused address");
        let started = std::time::Instant::now();
        let error = tokio::time::timeout(Duration::from_secs(5), service.ready_snapshot(server))
            .await
            .expect("a refused address must report inside five seconds")
            .expect_err("a refused address cannot connect");
        let text = format!("{error:#}");
        assert!(
            text.contains("cannot connect"),
            "the refusal uses the cannot-connect message: {text}"
        );
        assert!(
            text.contains("connection failed"),
            "the refusal keeps the backend diagnostic: {text}"
        );
        assert!(
            !text.contains("timed out connecting"),
            "the refusal is not the generic thirty-second timeout: {text}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "reported promptly: {:?}",
            started.elapsed()
        );
        service.shutdown().await.expect("graceful client shutdown");
    }

    #[tokio::test]
    async fn a_backend_that_comes_up_after_two_seconds_still_connects() {
        let fake = FakeServer::start(FakeConfig::long(1))
            .await
            .expect("fake server");
        let directory = tempdir().expect("temporary database directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("create Margarita service");
        let server = ServerId::new();
        let endpoint = ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
            .expect("valid fake endpoint");
        let connector = Arc::new(DelayedConnector {
            inner: profiles::opencode_connector(endpoint, None, profiles::ClientLimits::default()),
            ready_at: std::time::Instant::now() + Duration::from_secs(2),
        });
        service
            .register_connector(server, connector, None, ServerLocality::Local)
            .expect("register the starting backend");
        let snapshot = tokio::time::timeout(Duration::from_secs(8), service.ready_snapshot(server))
            .await
            .expect("a backend starting within the grace still connects")
            .expect("the delayed backend becomes ready");
        assert_eq!(snapshot.status, ConnectionStatus::Ready);
        service.shutdown().await.expect("graceful client shutdown");
        fake.shutdown();
    }
}
