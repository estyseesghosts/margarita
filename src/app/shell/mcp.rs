//! MCP server management from the bottom overlay slot.
//!
//! The runtime already publishes each location's MCP inventory, with every
//! server's connection state and failure text. This leaf adds the controls
//! around that inventory: add or replace a non-OAuth server, remove one after
//! confirmation, and connect or disconnect one. It follows the overlay
//! grammar exactly: no border box, hints on the last row, Esc restores the
//! base route.

use std::collections::BTreeMap;

use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use harness_api::McpAuth;
use harness_api::McpLocalTransport;
use harness_api::McpRemoteTransport;
use harness_api::McpServerConfig;
use harness_api::McpServerInfo;
use harness_api::McpStatus;
use harness_api::McpTransport;
use identity::SessionKey;
use ratatui::text::Line;
use runtime::CatalogStatus;
use runtime::CatalogView;

use super::App;
use crate::app::notice::Notice;
use crate::app::screen::Screen;
use crate::app::shell::effects::Effects;
use crate::app::shell::overlay::LinesContent;
use crate::editor::composer_lines;
use crate::editor::Editor;
use crate::service::ClientService;

/// The MCP overlay's reader state.
///
/// The selection indexes the inventory last shown, the mode names what the
/// overlay currently accepts, and `pending` blocks a second mutation while
/// one is in flight. `feedback` carries a refusal or a parse error next to
/// the control that produced it.
pub(crate) struct Mcp {
    selection: usize,
    mode: McpMode,
    pending: bool,
    feedback: Option<String>,
}

enum McpMode {
    List,
    Add(Box<Editor>),
    ConfirmRemove(String),
    /// One server's resources and templates, read from the location.
    Resources(ResourcesView),
}

/// What the resources view knows about one server.
struct ResourcesView {
    server: String,
    state: ResourcesState,
}

enum ResourcesState {
    Loading,
    Loaded(harness_api::McpResourceCatalog),
    Failed(String),
}

impl Mcp {
    pub(crate) const fn new() -> Self {
        Self {
            selection: 0,
            mode: McpMode::List,
            pending: false,
            feedback: None,
        }
    }

    /// Forgets the selection and any half-finished step.
    pub(crate) fn reset(&mut self) {
        *self = Self::new();
    }

    fn select(&mut self, index: usize, count: usize) {
        self.selection = index.min(count.saturating_sub(1));
    }

    fn set_feedback(&mut self, text: impl Into<String>) {
        self.feedback = Some(text.into());
    }

    /// Handles Esc. Returns true when the key was consumed: a sub-step goes
    /// back to the list, and the list closes the overlay onto its base.
    pub(crate) fn escape(&mut self, screen: &mut Screen) -> bool {
        match &self.mode {
            McpMode::List => {
                screen.close_overlay();
            }
            McpMode::Add(_) | McpMode::ConfirmRemove(_) | McpMode::Resources(_) => {
                self.mode = McpMode::List;
                self.feedback = None;
            }
        }
        true
    }

    fn set_pending(&mut self, pending: bool) {
        self.pending = pending;
    }
}

impl Default for Mcp {
    fn default() -> Self {
        Self::new()
    }
}

/// One MCP mutation sent through the neutral catalog contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum McpAction {
    /// Install or replace a server.
    Add(McpServerConfig),
    /// Remove a server by name.
    Remove(String),
    /// Connect a server at runtime.
    Connect(String),
    /// Disconnect a server at runtime.
    Disconnect(String),
}

impl McpAction {
    /// What the completion reports, in the present tense: the result says
    /// whether it happened.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Add(config) => format!("Add {}", config.name),
            Self::Remove(name) => format!("Remove {name}"),
            Self::Connect(name) => format!("Connect {name}"),
            Self::Disconnect(name) => format!("Disconnect {name}"),
        }
    }
}

/// Parses the add line.
///
/// Grammar: `name command [args…]` for a local server, or
/// `name https://host/path [Header:value …] [--oauth]` for a remote one.
/// `--oauth` marks the server as requiring authentication on purpose: the
/// adapter refuses it before sending anything, so the refusal is reported
/// rather than silently authenticating.
pub(crate) fn parse_add(input: &str) -> Result<McpServerConfig, String> {
    let mut words = input.split_whitespace();
    let name = words
        .next()
        .ok_or_else(|| "Name the server first: name command [args…]".to_owned())?
        .to_owned();
    let reach = words
        .next()
        .ok_or_else(|| "Give a command or a URL after the server name".to_owned())?;
    if reach.starts_with("http://") || reach.starts_with("https://") {
        let mut headers = BTreeMap::new();
        let mut auth = McpAuth::Unspecified;
        for word in words {
            if word == "--oauth" {
                auth = McpAuth::Required;
                continue;
            }
            let Some((header, value)) = word.split_once(':') else {
                return Err(format!("Remote header {word} must be Name:value"));
            };
            if header.is_empty() || value.is_empty() {
                return Err(format!(
                    "Remote header {word} needs both a name and a value"
                ));
            }
            headers.insert(header.to_owned(), value.to_owned());
        }
        return Ok(McpServerConfig {
            name,
            disabled: false,
            transport: McpTransport::Remote(McpRemoteTransport {
                url: reach.to_owned(),
                headers,
                auth,
            }),
        });
    }
    if reach.starts_with('-') {
        return Err("A local server starts with its command, not a flag".to_owned());
    }
    let mut command = vec![reach.to_owned()];
    command.extend(words.map(str::to_owned));
    Ok(McpServerConfig {
        name,
        disabled: false,
        transport: McpTransport::Local(McpLocalTransport {
            command,
            cwd: None,
            environment: BTreeMap::new(),
        }),
    })
}

/// One server's state word and the failure text the server reported, if any.
pub(crate) fn server_state(status: &McpStatus) -> (&'static str, Option<&str>) {
    match status {
        McpStatus::Connected => ("connected", None),
        McpStatus::Pending => ("starting", None),
        McpStatus::Disabled => ("disabled", None),
        McpStatus::Failed { error } => ("failed", Some(error)),
        McpStatus::NeedsAuth { error } => ("needs auth", Some(error)),
        McpStatus::Unknown => ("unknown state", None),
    }
}

/// Inventory rows for the list mode.
///
/// The capability reason wins over any data: an unsupported harness does not
/// get a dead list. A location never read is named as such, and an empty
/// inventory says none are configured rather than showing zero.
pub(crate) fn inventory_lines(
    unavailable: Option<&str>,
    catalog: Option<&CatalogView<McpServerInfo>>,
    selected: usize,
) -> Vec<Line<'static>> {
    if let Some(reason) = unavailable {
        return vec![Line::from(format!(
            "MCP is unavailable on this harness · {reason}"
        ))];
    }
    let Some(catalog) = catalog else {
        return vec![Line::from(
            "MCP servers have not been read for this location yet.",
        )];
    };
    match &catalog.status {
        CatalogStatus::Unloaded => vec![Line::from(
            "MCP servers have not been read for this location yet.",
        )],
        CatalogStatus::Loading => vec![Line::from("Reading MCP servers…")],
        CatalogStatus::Failed { message } => {
            vec![Line::from(format!("The MCP catalog failed · {message}"))]
        }
        CatalogStatus::Loaded => {
            if catalog.items.is_empty() {
                return vec![Line::from(
                    "No MCP servers are configured for this location.",
                )];
            }
            let label_width = catalog
                .items
                .iter()
                .map(|server| unicode_width::UnicodeWidthStr::width(server.name.as_str()))
                .max()
                .unwrap_or(0)
                .max(1);
            catalog
                .items
                .iter()
                .enumerate()
                .map(|(index, server)| {
                    let (state, failure) = server_state(&server.status);
                    let detail = match failure {
                        Some(error) => format!("{state} · {error}"),
                        None => match &server.title {
                            Some(title) => format!("{state} · {title}"),
                            None => state.to_owned(),
                        },
                    };
                    margarita_ui::ui::list_row(
                        &margarita_ui::ui::Row {
                            label: &server.name,
                            detail: &detail,
                            selected: index == selected,
                            enabled: true,
                        },
                        label_width,
                        200,
                    )
                })
                .collect()
        }
    }
}

/// Rows for one server's resources and templates.
///
/// The runtime read is location-wide, so entries owned by another server are
/// left out: this view is about the selected one. An empty catalog for it is a
/// real answer, distinct from a failed read.
fn resources_lines(server: &str, state: &ResourcesState) -> Vec<Line<'static>> {
    match state {
        ResourcesState::Loading => vec![Line::from(format!("Reading resources for {server}…"))],
        ResourcesState::Failed(reason) => {
            vec![Line::from(format!(
                "Resources could not be read · {reason}"
            ))]
        }
        ResourcesState::Loaded(catalog) => {
            let mut lines: Vec<Line<'static>> = catalog
                .resources
                .iter()
                .filter(|resource| resource.server == server)
                .map(|resource| Line::from(format!("{} ({})", resource.name, resource.uri)))
                .collect();
            lines.extend(
                catalog
                    .templates
                    .iter()
                    .filter(|template| template.server == server)
                    .map(|template| {
                        Line::from(format!(
                            "{} (template {})",
                            template.name, template.uri_template
                        ))
                    }),
            );
            if lines.is_empty() {
                lines.push(Line::from(format!(
                    "No resources are reported for {server}."
                )));
            }
            lines
        }
    }
}

impl App {
    /// MCP overlay content: the inventory, the add line, a removal
    /// confirmation, or one server's resources.
    pub(super) fn mcp_overlay_lines(&self, width: u16) -> LinesContent {
        let snapshot = self.conversation.snapshot.as_deref();
        let session = self.conversation.session.as_ref();
        let unavailable = snapshot.and_then(|snapshot| {
            snapshot
                .capabilities
                .state(harness_api::Feature::Mcp)
                .reason()
        });
        let catalog = session
            .zip(snapshot)
            .and_then(|(session, snapshot)| snapshot.catalog_for(session))
            .map(|catalog| &catalog.mcp_servers);
        match &self.mcp.mode {
            McpMode::List => {
                let mut lines = inventory_lines(unavailable, catalog, self.mcp.selection);
                if self.mcp.pending {
                    lines.push(Line::from("Waiting for the server…"));
                }
                if let Some(feedback) = &self.mcp.feedback {
                    lines.push(Line::from(feedback.clone()));
                } else if !self.notice.text.is_empty() {
                    lines.push(Line::from(self.notice.text.clone()));
                }
                let listed = catalog.is_some_and(|catalog| {
                    matches!(catalog.status, CatalogStatus::Loaded) && !catalog.items.is_empty()
                });
                let mut hints = Vec::new();
                if listed {
                    hints.push("↑/↓ to select".to_owned());
                    hints.push("enter connect/disconnect".to_owned());
                }
                hints.push("a to add".to_owned());
                if listed {
                    hints.push("d to remove".to_owned());
                    hints.push("r to read resources".to_owned());
                }
                hints.push("esc to close".to_owned());
                LinesContent {
                    title: "MCP servers".to_owned(),
                    subtitle: None,
                    hints,
                    lines,
                    scroll: self.mcp.selection,
                }
            }
            McpMode::Add(editor) => {
                let body_width = usize::from(width.max(1)).saturating_sub(4).max(1);
                let layout = composer_lines(editor.text(), editor.cursor(), body_width);
                let mut lines = vec![
                    Line::from("Add or replace an MCP server for this location."),
                    Line::from("  name command [args…]"),
                    Line::from("  name https://host/path [Header:value …] [--oauth]"),
                    Line::from(""),
                ];
                lines.extend(layout.lines.into_iter().map(Line::from));
                if let Some(feedback) = &self.mcp.feedback {
                    lines.push(Line::from(feedback.clone()));
                }
                LinesContent {
                    title: "Add MCP server".to_owned(),
                    subtitle: None,
                    hints: vec!["enter to add".to_owned(), "esc to cancel".to_owned()],
                    lines,
                    scroll: 0,
                }
            }
            McpMode::Resources(view) => LinesContent {
                title: "MCP resources".to_owned(),
                subtitle: Some(view.server.clone()),
                hints: vec!["esc to go back".to_owned()],
                lines: resources_lines(&view.server, &view.state),
                scroll: 0,
            },
            McpMode::ConfirmRemove(name) => LinesContent {
                title: "Remove MCP server".to_owned(),
                subtitle: None,
                hints: vec!["y to remove".to_owned(), "esc to keep".to_owned()],
                lines: vec![
                    Line::from(format!("Remove {name}?")),
                    Line::from("Its tools leave this session until it is added again."),
                ],
                scroll: 0,
            },
        }
    }
}

impl App {
    /// MCP overlay keys: list navigation, add, remove, connect, disconnect.
    pub(super) async fn mcp_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        if key.code == KeyCode::Esc {
            self.mcp.escape(&mut self.screen);
            return Ok(());
        }
        if self.mcp.pending || key.kind != KeyEventKind::Press {
            return Ok(());
        }
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        let Some(snapshot) = self.conversation.snapshot.clone() else {
            return Ok(());
        };
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == session)
        else {
            return Ok(());
        };
        let location = summary.location.clone();
        let mode = std::mem::replace(&mut self.mcp.mode, McpMode::List);
        match mode {
            McpMode::Add(mut editor) => match key.code {
                KeyCode::Enter => match parse_add(editor.text()) {
                    Ok(config) => {
                        if let Some(reason) =
                            capability_reason(&snapshot, harness_api::Feature::McpMutation)
                        {
                            self.mcp.set_feedback(reason);
                            self.mcp.mode = McpMode::List;
                            return Ok(());
                        }
                        let Some(handle) = service
                            .coordinator()
                            .servers()
                            .handle(session.server())
                            .cloned()
                        else {
                            self.mcp
                                .set_feedback("The harness is not attached".to_owned());
                            return Ok(());
                        };
                        self.mcp.feedback = None;
                        self.mcp.pending = true;
                        effects.mcp_mutation(handle, location, McpAction::Add(config), session);
                    }
                    Err(message) => {
                        self.mcp.set_feedback(message);
                        self.mcp.mode = McpMode::Add(editor);
                    }
                },
                KeyCode::Backspace => {
                    editor.backspace();
                    self.mcp.mode = McpMode::Add(editor);
                }
                KeyCode::Delete => {
                    editor.delete();
                    self.mcp.mode = McpMode::Add(editor);
                }
                KeyCode::Left => {
                    editor.move_left();
                    self.mcp.mode = McpMode::Add(editor);
                }
                KeyCode::Right => {
                    editor.move_right();
                    self.mcp.mode = McpMode::Add(editor);
                }
                KeyCode::Home => {
                    editor.home();
                    self.mcp.mode = McpMode::Add(editor);
                }
                KeyCode::End => {
                    editor.end();
                    self.mcp.mode = McpMode::Add(editor);
                }
                KeyCode::Char(ch)
                    if !ch.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
                {
                    editor.insert(ch.encode_utf8(&mut [0; 4]));
                    self.mcp.mode = McpMode::Add(editor);
                }
                _ => self.mcp.mode = McpMode::Add(editor),
            },
            McpMode::ConfirmRemove(name) => {
                if key.code == KeyCode::Char('y') {
                    if let Some(reason) =
                        capability_reason(&snapshot, harness_api::Feature::McpMutation)
                    {
                        self.mcp.set_feedback(reason);
                        return Ok(());
                    }
                    let Some(handle) = service
                        .coordinator()
                        .servers()
                        .handle(session.server())
                        .cloned()
                    else {
                        self.mcp
                            .set_feedback("The harness is not attached".to_owned());
                        return Ok(());
                    };
                    self.mcp.feedback = None;
                    self.mcp.pending = true;
                    effects.mcp_mutation(handle, location, McpAction::Remove(name), session);
                } else {
                    self.mcp.mode = McpMode::ConfirmRemove(name);
                }
            }
            McpMode::List => {
                let servers = snapshot
                    .catalog_for(&session)
                    .map(|catalog| catalog.mcp_servers.items.clone())
                    .unwrap_or_default();
                match key.code {
                    KeyCode::Up => {
                        self.mcp
                            .select(self.mcp.selection.saturating_sub(1), servers.len());
                    }
                    KeyCode::Down => {
                        let next = self.mcp.selection.saturating_add(1);
                        self.mcp.select(next, servers.len());
                    }
                    KeyCode::Char('a') => {
                        self.mcp.mode = McpMode::Add(Box::new(Editor::new()));
                    }
                    KeyCode::Char('d') => {
                        if let Some(server) = servers.get(self.mcp.selection) {
                            self.mcp.mode = McpMode::ConfirmRemove(server.name.clone());
                        }
                    }
                    KeyCode::Enter => {
                        let Some(server) = servers.get(self.mcp.selection) else {
                            return Ok(());
                        };
                        let name = server.name.clone();
                        if matches!(server.status, McpStatus::NeedsAuth { .. }) {
                            self.mcp.set_feedback(format!(
                                "{name} requires OAuth · provider authentication is not part of this operation"
                            ));
                            return Ok(());
                        }
                        let (feature, action) = if server.status.is_connected() {
                            (
                                harness_api::Feature::McpConnection,
                                McpAction::Disconnect(name),
                            )
                        } else {
                            (
                                harness_api::Feature::McpConnection,
                                McpAction::Connect(name),
                            )
                        };
                        if let Some(reason) = capability_reason(&snapshot, feature) {
                            self.mcp.set_feedback(format!("Unavailable · {reason}"));
                            return Ok(());
                        }
                        let Some(handle) = service
                            .coordinator()
                            .servers()
                            .handle(session.server())
                            .cloned()
                        else {
                            self.mcp
                                .set_feedback("The harness is not attached".to_owned());
                            return Ok(());
                        };
                        self.mcp.feedback = None;
                        self.mcp.pending = true;
                        effects.mcp_mutation(handle, location, action, session);
                    }
                    KeyCode::Char('r') => {
                        let Some(server) = servers.get(self.mcp.selection) else {
                            return Ok(());
                        };
                        let name = server.name.clone();
                        if let Some(reason) =
                            capability_reason(&snapshot, harness_api::Feature::McpResources)
                        {
                            self.mcp.set_feedback(format!("Unavailable · {reason}"));
                            return Ok(());
                        }
                        let Some(handle) = service
                            .coordinator()
                            .servers()
                            .handle(session.server())
                            .cloned()
                        else {
                            self.mcp
                                .set_feedback("The harness is not attached".to_owned());
                            return Ok(());
                        };
                        self.mcp.feedback = None;
                        self.mcp.pending = true;
                        self.mcp.mode = McpMode::Resources(ResourcesView {
                            server: name.clone(),
                            state: ResourcesState::Loading,
                        });
                        effects.mcp_resources(handle, location.clone(), name, session.clone());
                    }
                    _ => {}
                }
            }
            McpMode::Resources(view) => self.mcp.mode = McpMode::Resources(view),
        }
        Ok(())
    }
}

/// The reason one harness feature is unavailable, if it is.
fn capability_reason(
    snapshot: &runtime::ServerSnapshot,
    feature: harness_api::Feature,
) -> Option<String> {
    snapshot
        .capabilities
        .state(feature)
        .reason()
        .map(str::to_owned)
}

impl App {
    /// Settles one MCP mutation in the overlay that dispatched it.
    pub(super) fn complete_mcp_mutation(
        &mut self,
        session: &SessionKey,
        action: &McpAction,
        result: Result<(), String>,
    ) {
        if self.conversation.session.as_ref() != Some(session) {
            return;
        }
        self.mcp.set_pending(false);
        match result {
            Ok(()) => {
                self.mcp.feedback = None;
                self.notice = Notice::info(format!("{} · accepted", action.describe()));
            }
            Err(reason) => {
                self.mcp.feedback = Some(format!("{} failed · {reason}", action.describe()));
            }
        }
    }

    /// Settles one resources read in the view that asked for it. A reply for
    /// another server is dropped, never shown as this one's.
    pub(super) fn complete_mcp_resources(
        &mut self,
        session: &SessionKey,
        server: &str,
        result: Result<harness_api::McpResourceCatalog, String>,
    ) {
        if self.conversation.session.as_ref() != Some(session) {
            return;
        }
        self.mcp.pending = false;
        let McpMode::Resources(view) = &mut self.mcp.mode else {
            return;
        };
        if view.server != server {
            return;
        }
        view.state = match result {
            Ok(catalog) => ResourcesState::Loaded(catalog),
            Err(reason) => ResourcesState::Failed(reason),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use client_core::ServerLocality;
    use fake_opencode::server::FakeConfig;
    use fake_opencode::FakeServer;
    use harness_api::BackendError;
    use harness_api::Connection;
    use harness_api::Connector;
    use harness_api::McpAuth;
    use harness_api::McpLocalTransport;
    use harness_api::McpRemoteTransport;
    use harness_api::McpServerConfig;
    use harness_api::McpTransport;
    use identity::ConnectionEpoch;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use profiles::ServerEndpoint;
    use profiles::TransportSecurity;
    use storage_redb::StorageConfig;
    use tempfile::tempdir;
    use tempfile::TempDir;

    use super::inventory_lines;
    use super::parse_add;
    use super::Mcp;
    use super::McpAction;
    use crate::app::screen::Route;
    use crate::app::screen::Screen;
    use crate::app::shell::app::Completion;
    use crate::app::shell::effects::Effects;
    use crate::service::ClientService;

    fn local(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.to_owned(),
            disabled: false,
            transport: McpTransport::Local(McpLocalTransport {
                command: vec!["node".to_owned(), "server.js".to_owned()],
                cwd: None,
                environment: BTreeMap::new(),
            }),
        }
    }

    fn oauth_remote(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.to_owned(),
            disabled: false,
            transport: McpTransport::Remote(McpRemoteTransport {
                url: "https://mcp.example.test".to_owned(),
                headers: BTreeMap::new(),
                auth: McpAuth::Required,
            }),
        }
    }

    fn session_key(server: ServerId) -> SessionKey {
        SessionKey::new(
            server,
            SessionId::try_new("ses_management").expect("session id"),
        )
    }

    async fn fixture(config: FakeConfig) -> (FakeServer, TempDir, ClientService, ServerId) {
        let fake = FakeServer::start(config).await.expect("fake server");
        let directory = tempdir().expect("temporary directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("service");
        let server = ServerId::new();
        service
            .register_server(
                server,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("endpoint"),
                None,
                None,
                ServerLocality::Local,
            )
            .expect("register the fake server");
        (fake, directory, service, server)
    }

    fn row_text(line: &ratatui::text::Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn the_add_line_parses_a_local_command_and_its_arguments() {
        let config = parse_add("files node server.js --stdio").expect("local config");
        assert_eq!(config.name, "files");
        let McpTransport::Local(local) = config.transport else {
            panic!("a plain command is local");
        };
        assert_eq!(local.command, ["node", "server.js", "--stdio"]);
        assert!(local.environment.is_empty());
    }

    #[test]
    fn the_add_line_parses_a_remote_url_headers_and_oauth() {
        let config =
            parse_add("docs https://mcp.example.test X-Token:abc --oauth").expect("remote config");
        let McpTransport::Remote(remote) = config.transport else {
            panic!("a URL is remote");
        };
        assert_eq!(remote.url, "https://mcp.example.test");
        assert_eq!(remote.headers["X-Token"], "abc");
        assert_eq!(remote.auth, McpAuth::Required);
        let plain = parse_add("docs https://mcp.example.test").expect("remote config");
        let McpTransport::Remote(plain) = plain.transport else {
            panic!("a URL is remote");
        };
        assert_eq!(plain.auth, McpAuth::Unspecified);
        assert!(plain.headers.is_empty());
    }

    #[test]
    fn a_malformed_add_line_names_what_is_missing() {
        assert!(parse_add("").expect_err("no name").contains("Name"));
        assert!(parse_add("files")
            .expect_err("no reach")
            .contains("command"));
        assert!(parse_add("docs https://host token")
            .expect_err("bare header")
            .contains("Name:value"));
        assert!(parse_add("files -x")
            .expect_err("flag first")
            .contains("command"));
    }

    #[test]
    fn the_inventory_names_empty_loading_failed_and_unsupported_separately() {
        let unavailable = inventory_lines(Some("no MCP"), None, 0);
        assert!(row_text(&unavailable[0]).contains("unavailable"));
        assert!(row_text(&unavailable[0]).contains("no MCP"));

        let never = inventory_lines(None, None, 0);
        assert!(row_text(&never[0]).contains("not been read"));

        let empty: runtime::CatalogView<harness_api::McpServerInfo> = runtime::CatalogView {
            status: runtime::CatalogStatus::Loaded,
            items: std::sync::Arc::from([]),
        };
        let empty = inventory_lines(None, Some(&empty), 0);
        assert!(row_text(&empty[0]).contains("No MCP servers"));

        let failed: runtime::CatalogView<harness_api::McpServerInfo> = runtime::CatalogView {
            status: runtime::CatalogStatus::Failed {
                message: "boom".to_owned(),
            },
            items: std::sync::Arc::from([]),
        };
        let failed = inventory_lines(None, Some(&failed), 0);
        assert!(row_text(&failed[0]).contains("failed"));
        assert!(row_text(&failed[0]).contains("boom"));
    }

    #[test]
    fn the_inventory_rows_carry_state_and_failure_text() {
        let servers: std::sync::Arc<[harness_api::McpServerInfo]> = std::sync::Arc::from([
            harness_api::McpServerInfo {
                name: "files".to_owned(),
                status: harness_api::McpStatus::Connected,
                title: None,
                integration_id: None,
            },
            harness_api::McpServerInfo {
                name: "private".to_owned(),
                status: harness_api::McpStatus::NeedsAuth {
                    error: "login required".to_owned(),
                },
                title: None,
                integration_id: None,
            },
        ]);
        let view: runtime::CatalogView<harness_api::McpServerInfo> = runtime::CatalogView {
            status: runtime::CatalogStatus::Loaded,
            items: servers,
        };
        let rows = inventory_lines(None, Some(&view), 1);
        assert_eq!(rows.len(), 2);
        assert!(row_text(&rows[0]).contains("connected"));
        assert!(row_text(&rows[1]).contains("needs auth"));
        assert!(row_text(&rows[1]).contains("login required"));
    }

    #[test]
    fn esc_returns_a_sub_step_to_the_list_and_the_list_to_its_base() {
        let mut screen = Screen::new(false);
        screen.route = Route::Conversation;
        screen.base_for_overlay();
        screen.route = Route::Mcp;
        let mut mcp = Mcp::new();
        mcp.mode = super::McpMode::Add(Box::new(crate::editor::Editor::new()));
        assert!(mcp.escape(&mut screen));
        assert!(
            matches!(screen.route, Route::Mcp),
            "a sub-step keeps the overlay"
        );
        assert!(matches!(mcp.mode, super::McpMode::List));
        assert!(mcp.escape(&mut screen));
        assert!(
            matches!(screen.route, Route::Conversation),
            "the list restores the base"
        );
    }

    #[tokio::test]
    async fn add_and_remove_dispatch_through_the_catalog_contract() {
        let (fake, _directory, service, server) = fixture(FakeConfig::default()).await;
        let mut effects = Effects::new();
        let session = session_key(server);
        let handle = service
            .coordinator()
            .servers()
            .handle(server)
            .cloned()
            .expect("server handle");
        effects.mcp_mutation(
            handle,
            "/work".to_owned(),
            McpAction::Add(local("files")),
            session.clone(),
        );
        let completion = effects
            .join_next()
            .await
            .expect("task")
            .expect("completion");
        let Completion::McpMutation { result, .. } = completion else {
            panic!("expected an MCP completion");
        };
        assert_eq!(result, Ok(()));
        {
            let state = fake.state();
            let locked = state.lock().await;
            assert_eq!(locked.mcp_add_requests.len(), 1);
            assert_eq!(locked.mcp_add_requests[0].0, "/work");
            assert_eq!(locked.mcp_add_requests[0].1, "files");
        }
        let handle = service
            .coordinator()
            .servers()
            .handle(server)
            .cloned()
            .expect("server handle");
        effects.mcp_mutation(
            handle,
            "/work".to_owned(),
            McpAction::Remove("files".to_owned()),
            session,
        );
        let completion = effects
            .join_next()
            .await
            .expect("task")
            .expect("completion");
        let Completion::McpMutation { result, .. } = completion else {
            panic!("expected an MCP completion");
        };
        assert_eq!(result, Ok(()));
        let state = fake.state();
        let locked = state.lock().await;
        assert_eq!(
            locked.mcp_remove_requests,
            [("/work".to_owned(), "files".to_owned())]
        );
        drop(locked);
        fake.shutdown();
    }

    #[tokio::test]
    async fn connect_and_disconnect_dispatch_through_the_catalog_contract() {
        let config = FakeConfig {
            mcp_servers: vec![serde_json::json!({
                "name": "files",
                "status": {"status": "disabled"},
            })],
            ..FakeConfig::default()
        };
        let (fake, _directory, service, server) = fixture(config).await;
        let mut effects = Effects::new();
        let session = session_key(server);
        for action in [
            McpAction::Connect("files".to_owned()),
            McpAction::Disconnect("files".to_owned()),
        ] {
            let handle = service
                .coordinator()
                .servers()
                .handle(server)
                .cloned()
                .expect("server handle");
            effects.mcp_mutation(handle, "/work".to_owned(), action, session.clone());
            let completion = effects
                .join_next()
                .await
                .expect("task")
                .expect("completion");
            let Completion::McpMutation { result, .. } = completion else {
                panic!("expected an MCP completion");
            };
            assert_eq!(result, Ok(()));
        }
        let state = fake.state();
        let locked = state.lock().await;
        assert_eq!(
            locked.mcp_connect_requests,
            [("/work".to_owned(), "files".to_owned())]
        );
        assert_eq!(
            locked.mcp_disconnect_requests,
            [("/work".to_owned(), "files".to_owned())]
        );
        drop(locked);
        fake.shutdown();
    }

    #[tokio::test]
    async fn an_oauth_server_is_refused_before_any_request() {
        let (fake, _directory, service, server) = fixture(FakeConfig::default()).await;
        let mut effects = Effects::new();
        let handle = service
            .coordinator()
            .servers()
            .handle(server)
            .cloned()
            .expect("server handle");
        effects.mcp_mutation(
            handle,
            "/work".to_owned(),
            McpAction::Add(oauth_remote("private")),
            session_key(server),
        );
        let completion = effects
            .join_next()
            .await
            .expect("task")
            .expect("completion");
        let Completion::McpMutation { result, .. } = completion else {
            panic!("expected an MCP completion");
        };
        let reason = result.expect_err("OAuth is refused");
        assert!(reason.contains("OAuth"), "{reason}");
        let state = fake.state();
        let locked = state.lock().await;
        assert!(
            locked.mcp_add_requests.is_empty(),
            "a refused configuration never reaches the server"
        );
        drop(locked);
        fake.shutdown();
    }

    /// Wraps the real connector and counts every prepared connection.
    #[derive(Debug)]
    struct CountingConnector {
        inner: Arc<dyn Connector>,
        connects: Arc<AtomicUsize>,
    }

    impl Connector for CountingConnector {
        fn connect(
            &self,
            server: ServerId,
            epoch: ConnectionEpoch,
        ) -> Result<Arc<dyn Connection>, BackendError> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            self.inner.connect(server, epoch)
        }
    }

    #[tokio::test]
    async fn a_mutation_reuses_the_attached_supervisor_connection() {
        let config = FakeConfig {
            mcp_servers: vec![serde_json::json!({
                "name": "files",
                "status": {"status": "disabled"},
            })],
            ..FakeConfig::default()
        };
        let fake = FakeServer::start(config).await.expect("fake server");
        let directory = tempdir().expect("temporary directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("service");
        let server = ServerId::new();
        let connects = Arc::new(AtomicUsize::new(0));
        let connector = CountingConnector {
            inner: profiles::opencode_connector(
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("endpoint"),
                None,
                profiles::ClientLimits::default(),
            ),
            connects: Arc::clone(&connects),
        };
        service
            .register_connector(server, Arc::new(connector), None, ServerLocality::Local)
            .expect("register the counting connector");
        service
            .ready_snapshot(server)
            .await
            .expect("the server becomes ready");
        let baseline = connects.load(Ordering::SeqCst);
        assert!(baseline >= 1, "registration prepared one connection");
        let handle = service
            .coordinator()
            .servers()
            .handle(server)
            .cloned()
            .expect("server handle");
        let mut effects = Effects::new();
        effects.mcp_mutation(
            handle,
            "/work".to_owned(),
            McpAction::Connect("files".to_owned()),
            session_key(server),
        );
        let completion = effects
            .join_next()
            .await
            .expect("task")
            .expect("completion");
        let Completion::McpMutation { result, .. } = completion else {
            panic!("expected an MCP completion");
        };
        assert_eq!(result, Ok(()));
        assert_eq!(
            connects.load(Ordering::SeqCst),
            baseline,
            "an MCP command must not prepare a second connection"
        );
        fake.shutdown();
    }
}

#[cfg(test)]
mod resources_tests {
    use super::resources_lines;
    use super::ResourcesState;
    use harness_api::McpResource;
    use harness_api::McpResourceCatalog;
    use harness_api::McpResourceTemplate;

    fn text(line: &ratatui::text::Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn one_servers_resources_and_templates_are_listed_and_others_are_not() {
        let catalog = McpResourceCatalog {
            resources: vec![
                McpResource {
                    server: "files".to_owned(),
                    name: "notes".to_owned(),
                    uri: "file:///notes".to_owned(),
                },
                McpResource {
                    server: "other".to_owned(),
                    name: "hidden".to_owned(),
                    uri: "file:///x".to_owned(),
                },
            ],
            templates: vec![McpResourceTemplate {
                server: "files".to_owned(),
                name: "doc".to_owned(),
                uri_template: "file:///{name}".to_owned(),
            }],
        };
        let rows: Vec<String> = resources_lines("files", &ResourcesState::Loaded(catalog))
            .iter()
            .map(text)
            .collect();
        assert!(
            rows.iter()
                .any(|row| row.contains("notes") && row.contains("file:///notes")),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("doc")
                && row.contains("template")
                && row.contains("file:///{name}")),
            "{rows:?}"
        );
        assert!(!rows.iter().any(|row| row.contains("hidden")), "{rows:?}");
    }

    #[test]
    fn an_empty_catalog_is_named_not_shown_as_a_failure() {
        let rows = resources_lines(
            "files",
            &ResourcesState::Loaded(McpResourceCatalog::default()),
        );
        assert_eq!(text(&rows[0]), "No resources are reported for files.");
    }

    #[test]
    fn loading_and_failure_are_distinct() {
        let loading = resources_lines("files", &ResourcesState::Loading);
        assert!(text(&loading[0]).contains("Reading"));
        let failed = resources_lines("files", &ResourcesState::Failed("offline".to_owned()));
        assert!(text(&failed[0]).contains("could not be read"));
        assert!(text(&failed[0]).contains("offline"));
    }

    #[test]
    fn esc_from_the_resources_view_returns_to_the_server_list() {
        use crate::app::screen::Route;
        use crate::app::screen::Screen;

        let mut screen = Screen::new(false);
        screen.route = Route::Conversation;
        screen.base_for_overlay();
        screen.route = Route::Mcp;
        let mut mcp = super::Mcp::new();
        mcp.mode = super::McpMode::Resources(super::ResourcesView {
            server: "files".to_owned(),
            state: super::ResourcesState::Loading,
        });
        assert!(mcp.escape(&mut screen));
        assert!(
            matches!(screen.route, Route::Mcp),
            "the list keeps the overlay"
        );
        assert!(matches!(mcp.mode, super::McpMode::List));
    }
}
