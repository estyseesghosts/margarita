//! Startup and lifecycle integration with Sandcat's shared client core.

use std::path::Path;
use std::sync::Arc;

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
pub struct ClientService {
    registry: ServerRegistry,
    coordinator: ClientCoordinator<String>,
}

impl ClientService {
    /// Opens the shared client registry on an existing Tokio runtime.
    pub fn try_new(
        database: impl AsRef<Path>,
        storage: StorageConfig,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self> {
        let registry = ServerRegistry::new(database, storage, runtime)
            .context("create shared server registry")?;
        Ok(Self {
            registry,
            coordinator: ClientCoordinator::new(),
        })
    }

    /// Registers a server, attaches its shared handle, and applies its
    /// explicitly supplied locality to overview rows.
    ///
    /// `initial_session` is qualified by `server` and is opened by the
    /// supervisor after it connects. The coordinator route is selected later,
    /// after the corresponding session appears in a published snapshot.
    pub fn register_server(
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
    pub fn register_connector(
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

    /// Subscribes to snapshot publications from all registered servers.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<ServerSnapshot>> {
        self.registry.subscribe()
    }

    /// Returns the latest authoritative snapshot for one registered server.
    #[must_use]
    pub fn snapshot(&self, server: ServerId) -> Option<Arc<ServerSnapshot>> {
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
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let snapshot = updates.borrow_and_update().clone();
                match snapshot.status {
                    runtime::ConnectionStatus::Ready => return Ok(snapshot),
                    runtime::ConnectionStatus::Unauthorized => {
                        anyhow::bail!("the selected server rejected the credentials")
                    }
                    runtime::ConnectionStatus::Incompatible
                    | runtime::ConnectionStatus::Stopped => {
                        anyhow::bail!("the selected server cannot connect: {:?}", snapshot.status);
                    }
                    _ => {}
                }
                updates
                    .changed()
                    .await
                    .context("the connection supervisor stopped")?;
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
        self.load_catalogs(server, location.clone()).await?;
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let snapshot = updates.borrow_and_update().clone();
                if snapshot.status == runtime::ConnectionStatus::Ready {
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
                        anyhow::bail!("the selected server cannot connect: {:?}", snapshot.status);
                    }
                    _ => {}
                }
                updates
                    .changed()
                    .await
                    .context("the connection supervisor stopped")?;
            }
        })
        .await
        .context("timed out loading the model catalog for the target directory")?
    }

    /// Portable storage handle owned by this process's server registry.
    #[must_use]
    pub fn storage(&self) -> storage_redb::StorageHandle {
        self.registry.storage()
    }

    /// Shared client coordinator.
    #[must_use]
    pub const fn coordinator(&self) -> &ClientCoordinator<String> {
        &self.coordinator
    }

    /// Asks a server to read every catalog for `location` (models, agents,
    /// commands), e.g. for a blank new session there. Already loaded or
    /// in-flight catalogs are not read again.
    pub async fn load_catalogs(
        &self,
        server: ServerId,
        location: identity::LocationKey,
    ) -> Result<()> {
        self.request_location_catalogs(server, location)?.await
    }

    /// Captures a catalog read for the event loop to run off the input path.
    pub fn request_location_catalogs(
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
    pub fn request_default_model(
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
                .context("read the default model")?;
            Ok(model.map(|model| harness_api::ModelRef {
                id: model.model_id().to_owned(),
                provider_id: model.provider_id.clone(),
                variant: None,
            }))
        })
    }

    /// Mutable client coordinator for frontend-owned navigation and drafts.
    pub fn coordinator_mut(&mut self) -> &mut ClientCoordinator<String> {
        &mut self.coordinator
    }

    /// Requests the exact server session be opened, then updates visible
    /// navigation after the runtime accepts the command into its mailbox.
    ///
    /// Sending first keeps the current route intact when the supervisor has
    /// already stopped. The session must already be present in the server's
    /// catalog or active conversation snapshot.
    pub async fn select_session(&mut self, session: &SessionKey) -> Result<()> {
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
    pub async fn shutdown(mut self) -> Result<Vec<RetiredPrompt<String>>> {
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
            service
                .coordinator_mut()
                .settle_prompt(outcome, Some(&second_session), true),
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
}
