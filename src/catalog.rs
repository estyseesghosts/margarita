//! Session-scoped model and agent picker state and rendering.

use std::fmt;

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use harness_api::AgentInfo;
use harness_api::ModelInfo;
use harness_api::ModelRef;
use identity::LocationKey;
use identity::SessionKey;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::Clear;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use runtime::ServerSnapshot;

use crate::editor::Editor;

/// Which catalog the picker presents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogKind {
    /// A chat model and optional model variant.
    Model,
    /// A primary or all-purpose agent.
    Agent,
}

/// A typed value ready for the corresponding shared-core operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CatalogChoice {
    /// Provider-qualified model identity, including its selected variant.
    Model(ModelRef),
    /// Canonical agent ID and its display name.
    Agent { id: String, name: String },
}

/// A temporary picker action for the app's route handler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickerAction {
    /// The key did not belong to this picker.
    Unhandled,
    /// Selection moved to another row.
    Moved,
    /// The user pressed Enter and should validate the selected choice.
    Accept,
    /// The user dismissed the picker.
    Cancel,
}

/// Why a picker could not be created from the latest server snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PickerUnavailable {
    /// The requested session belongs to a different server.
    WrongServer,
    /// The requested session is not the active conversation.
    SessionNotActive,
    /// The exact session is absent from the server's session catalog.
    SessionMissing,
    /// No catalog has been published for the session's location.
    LocationCatalogMissing,
    /// The requested catalog has not completed a successful read.
    CatalogNotLoaded,
    /// The location catalog read completed with a reported failure.
    CatalogReadFailed(String),
}

impl fmt::Display for PickerUnavailable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongServer => formatter.write_str("session belongs to another server"),
            Self::SessionNotActive => formatter.write_str("session is no longer active"),
            Self::SessionMissing => {
                formatter.write_str("session is missing from the server catalog")
            }
            Self::LocationCatalogMissing => {
                formatter.write_str("no catalog is available for this session location")
            }
            Self::CatalogNotLoaded => formatter.write_str("catalog is not loaded yet"),
            Self::CatalogReadFailed(reason) => write!(formatter, "catalog read failed · {reason}"),
        }
    }
}

impl std::error::Error for PickerUnavailable {}

#[derive(Clone, Debug)]
struct PickerEntry {
    choice: CatalogChoice,
    label: String,
    detail: String,
    /// Lower-cased provider, model identity, display name and variant used by
    /// the query filter. Never rendered.
    search: String,
}

/// An owned catalog view captured for one exact active session.
///
/// The selection remains tied to its server, session, location, and connection
/// epoch. Call [`Self::selected_if_current`] immediately before dispatching it.
pub struct CatalogPicker {
    kind: CatalogKind,
    scope: PickerScope,
    location: LocationKey,
    epoch: identity::ConnectionEpoch,
    session_title: String,
    entries: Vec<PickerEntry>,
    selected: usize,
    /// The query editor; the visible rows are its filter over `entries`.
    query: Editor,
    /// The model whose variants are unfolded under it, as (provider, id).
    unfolded: Option<(String, String)>,
}

/// What a picker chooses for: an open session, or a blank new session that
/// does not exist on the server yet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PickerScope {
    /// The active conversation.
    Session(SessionKey),
    /// A new session at this location; nothing is sent until it is created.
    New(identity::ServerId),
}

impl CatalogPicker {
    /// Copies selectable entries for a blank new session at `location`,
    /// starting on the choice it will be created with.
    pub fn for_new_session(
        snapshot: &ServerSnapshot,
        location: &LocationKey,
        kind: CatalogKind,
        model: Option<&ModelRef>,
        agent: Option<&str>,
    ) -> Result<Self, PickerUnavailable> {
        let catalog = snapshot
            .catalog_for_location(location)
            .ok_or(PickerUnavailable::LocationCatalogMissing)?;
        let entries = entries_for(catalog, kind)?;
        let selected = selected_entry(&entries, model, agent);
        let mut picker = Self {
            kind,
            scope: PickerScope::New(snapshot.server),
            location: catalog.location.clone(),
            epoch: snapshot.epoch,
            session_title: "new session".to_owned(),
            entries,
            selected,
            query: Editor::new(),
            unfolded: None,
        };
        picker.reveal();
        Ok(picker)
    }

    /// Copies selectable entries from the loaded catalog for the exact active
    /// session and its current server-reported location.
    pub fn from_snapshot(
        snapshot: &ServerSnapshot,
        session: &SessionKey,
        kind: CatalogKind,
    ) -> Result<Self, PickerUnavailable> {
        if snapshot.server != session.server() {
            return Err(PickerUnavailable::WrongServer);
        }
        if !snapshot
            .active
            .as_ref()
            .is_some_and(|active| active.key == *session)
        {
            return Err(PickerUnavailable::SessionNotActive);
        }
        let summary = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == *session)
            .ok_or(PickerUnavailable::SessionMissing)?;
        let catalog = snapshot
            .catalog_for(session)
            .ok_or(PickerUnavailable::LocationCatalogMissing)?;

        let entries = entries_for(catalog, kind)?;
        let selected = selected_entry(&entries, summary.model.as_ref(), summary.agent.as_deref());

        let mut picker = Self {
            kind,
            scope: PickerScope::Session(session.clone()),
            location: catalog.location.clone(),
            epoch: snapshot.epoch,
            session_title: safe_text(&summary.title),
            entries,
            selected,
            query: Editor::new(),
            unfolded: None,
        };
        picker.reveal();
        Ok(picker)
    }

    /// Starts the selection on `model`, e.g. a change waiting for the next
    /// message, so the picker and effort cycling continue from it.
    pub fn select_model(&mut self, model: &ModelRef) {
        let target = CatalogChoice::Model(model.clone());
        if let Some(index) = self.entries.iter().position(|entry| entry.choice == target) {
            self.selected = index;
            self.reveal();
        }
    }

    /// Starts the selection on `model` with its variants visible, for a bare
    /// `/effort`. The model's default row (`variant: None`) clears an explicit
    /// override exactly as it does in the shared catalog.
    pub fn select_effort(&mut self, model: &ModelRef) {
        self.select_model(model);
        if let Some(CatalogChoice::Model(selected)) =
            self.entries.get(self.selected).map(|entry| &entry.choice)
        {
            self.unfolded = Some((selected.provider_id.clone(), selected.id.clone()));
        }
    }

    /// The current filter query. Exposed for the route handler's tests.
    #[cfg(test)]
    #[must_use]
    pub fn query(&self) -> &str {
        self.query.text()
    }

    /// Inserts pasted text into the filter as a single line.
    pub fn insert_query(&mut self, text: &str) {
        let text = text.replace(['\n', '\r', '\t'], " ");
        if self.query.insert(&text) {
            self.reconcile_selection();
        }
    }

    /// Keeps the selected row visible: a chosen variant unfolds its model.
    fn reveal(&mut self) {
        if let Some(CatalogChoice::Model(model)) =
            self.entries.get(self.selected).map(|e| &e.choice)
        {
            if model.variant.is_some() {
                self.unfolded = Some((model.provider_id.clone(), model.id.clone()));
            }
        }
    }

    fn query_text(&self) -> String {
        self.query.text().trim().to_lowercase()
    }

    /// Whether entry `index` passes the query, ignoring variant folding.
    fn matches_query(&self, index: usize, query: &str) -> bool {
        query.is_empty()
            || self
                .entries
                .get(index)
                .is_some_and(|entry| entry.search.contains(query))
    }

    /// Whether a variant row is the only thing the query names.
    fn variant_names_query(&self, index: usize, query: &str) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        let CatalogChoice::Model(model) = &entry.choice else {
            return false;
        };
        model.variant.is_some()
            && !query.is_empty()
            && model
                .variant
                .as_deref()
                .is_some_and(|variant| variant.to_lowercase().contains(query))
    }

    /// Whether entry `index` is shown: it passes the query and, for a variant
    /// row, its model is unfolded or the query names that variant directly.
    fn visible(&self, index: usize, query: &str) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        if !self.matches_query(index, query) {
            return false;
        }
        match &entry.choice {
            CatalogChoice::Model(model) if model.variant.is_some() => {
                self.unfolded
                    .as_ref()
                    .is_some_and(|(provider, id)| *provider == model.provider_id && *id == model.id)
                    || self.variant_names_query(index, query)
            }
            _ => true,
        }
    }

    /// Visible entry indices in catalog order.
    fn shown(&self) -> Vec<usize> {
        let query = self.query_text();
        (0..self.entries.len())
            .filter(|index| self.visible(*index, &query))
            .collect()
    }

    /// Whether Enter may submit: a row must be visible and selected.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        let query = self.query_text();
        self.visible(self.selected, &query)
    }

    /// After the query changes, keep the selected identity when it is still
    /// visible; otherwise select the first match, or none.
    fn reconcile_selection(&mut self) {
        if self.has_selection() {
            return;
        }
        let query = self.query_text();
        if let Some(first) = (0..self.entries.len()).find(|index| self.visible(*index, &query)) {
            self.selected = first;
            self.reveal();
        }
    }

    /// The default row of the selected entry's model.
    fn model_row(&self) -> Option<usize> {
        let CatalogChoice::Model(current) = &self.entries.get(self.selected)?.choice else {
            return None;
        };
        self.entries.iter().position(|entry| {
            matches!(&entry.choice, CatalogChoice::Model(model)
                if model.variant.is_none() && model.id == current.id && model.provider_id == current.provider_id)
        })
    }

    /// What this picker was opened for.
    #[must_use]
    pub const fn scope(&self) -> &PickerScope {
        &self.scope
    }

    /// Advances through the visible entries, wrapping at both ends. Used by
    /// the Shift+Tab agent cycle, which bypasses the picker's key gate.
    pub fn step(&mut self, delta: isize) {
        let shown = self.shown();
        if shown.is_empty() {
            return;
        }
        let position = shown
            .iter()
            .position(|index| *index == self.selected)
            .unwrap_or(0);
        self.selected = shown[stepped_index(position, shown.len(), delta)];
        self.reveal();
    }

    /// Advances through the variants of the currently selected model only.
    pub fn step_variant(&mut self, delta: isize) {
        let choices = self
            .entries
            .iter()
            .map(|entry| entry.choice.clone())
            .collect::<Vec<_>>();
        let Some(CatalogChoice::Model(current)) = choices.get(self.selected) else {
            return;
        };
        let indices = variant_indices(&choices, current);
        if indices.is_empty() {
            return;
        }
        let position = indices
            .iter()
            .position(|index| *index == self.selected)
            .unwrap_or(0);
        self.selected = indices[stepped_index(position, indices.len(), delta)];
        self.reveal();
    }

    /// Moves the current row, edits the query, or reports an accept/cancel.
    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return PickerAction::Unhandled;
        }
        let shown = self.shown();
        match key.code {
            KeyCode::Up if !shown.is_empty() => {
                let position = shown
                    .iter()
                    .position(|index| *index == self.selected)
                    .unwrap_or(0);
                self.selected = shown[stepped_index(position, shown.len(), -1)];
                PickerAction::Moved
            }
            KeyCode::Down if !shown.is_empty() => {
                let position = shown
                    .iter()
                    .position(|index| *index == self.selected)
                    .unwrap_or(shown.len().saturating_sub(1));
                self.selected = shown[stepped_index(position, shown.len(), 1)];
                PickerAction::Moved
            }
            // → unfolds the selected model's variants; ← folds them away.
            KeyCode::Right => {
                if let Some(row) = self.model_row() {
                    if let CatalogChoice::Model(model) = &self.entries[row].choice {
                        self.unfolded = Some((model.provider_id.clone(), model.id.clone()));
                    }
                    let query = self.query_text();
                    if self.selected == row && self.visible(row + 1, &query) {
                        self.selected = row + 1;
                    }
                }
                PickerAction::Moved
            }
            KeyCode::Left => {
                if let Some(row) = self.model_row() {
                    self.selected = row;
                }
                self.unfolded = None;
                PickerAction::Moved
            }
            KeyCode::Enter if self.has_selection() => PickerAction::Accept,
            KeyCode::Enter => PickerAction::Moved,
            KeyCode::Esc => PickerAction::Cancel,
            KeyCode::Backspace => {
                self.query.backspace();
                self.reconcile_selection();
                PickerAction::Moved
            }
            KeyCode::Delete => {
                self.query.delete();
                self.reconcile_selection();
                PickerAction::Moved
            }
            KeyCode::Home => {
                self.query.home();
                PickerAction::Moved
            }
            KeyCode::End => {
                self.query.end();
                PickerAction::Moved
            }
            KeyCode::Char(character) if !character.is_control() => {
                self.query.insert(character.encode_utf8(&mut [0; 4]));
                self.reconcile_selection();
                PickerAction::Moved
            }
            _ => PickerAction::Unhandled,
        }
    }

    /// Returns the selected typed value only if the live snapshot still
    /// belongs to this route, connection, location, and catalog entry.
    #[must_use]
    pub fn selected_if_current(
        &self,
        snapshot: &ServerSnapshot,
        current_session: Option<&SessionKey>,
    ) -> Option<CatalogChoice> {
        let catalog = match &self.scope {
            PickerScope::Session(session) => {
                if current_session != Some(session)
                    || snapshot.server != session.server()
                    || !snapshot
                        .active
                        .as_ref()
                        .is_some_and(|active| active.key == *session)
                {
                    return None;
                }
                snapshot.catalog_for(session)?
            }
            PickerScope::New(server) => {
                if current_session.is_some() || snapshot.server != *server {
                    return None;
                }
                snapshot.catalog_for_location(&self.location)?
            }
        };
        if snapshot.epoch != self.epoch || catalog.location != self.location {
            return None;
        }
        if !self.has_selection() {
            return None;
        }
        let entry = self.entries.get(self.selected)?;
        match (&entry.choice, self.kind) {
            (CatalogChoice::Model(selected), CatalogKind::Model) => {
                let model = catalog.models.loaded()?.iter().find(|model| {
                    model.enabled
                        && model.model_id() == selected.id
                        && model.provider_id == selected.provider_id
                        && model_kind_is_chat(model)
                })?;
                if let Some(variant) = &selected.variant {
                    model
                        .variants
                        .iter()
                        .any(|item| &item.id == variant)
                        .then_some(())?;
                }
                Some(CatalogChoice::Model(selected.clone()))
            }
            (CatalogChoice::Agent { id, .. }, CatalogKind::Agent) => {
                let agent =
                    catalog.agents.loaded()?.iter().find(|agent| {
                        agent.id == *id && !agent.hidden && agent.mode.selectable()
                    })?;
                Some(CatalogChoice::Agent {
                    id: agent.id.clone(),
                    name: safe_text(&agent.name),
                })
            }
            _ => None,
        }
    }

    /// Renders the picker in a centered, bounded modal without clearing the
    /// conversation behind it.
    pub fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }
        let width = area.width.min(76);
        let height = area.height.min(16);
        let modal = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, modal);

        let title = match self.kind {
            CatalogKind::Model => format!(" Model · {} ", self.session_title),
            CatalogKind::Agent => format!(" Agent · {} ", self.session_title),
        };
        let block = Block::new()
            .borders(Borders::ALL)
            .title(title)
            .border_style(crate::theme::PERMISSION);
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
        if inner.is_empty() {
            return;
        }

        let query_area = Rect::new(inner.x, inner.y, inner.width, 1);
        frame.render_widget(
            Line::from(vec![
                Span::styled(" ❯ ", Style::default().fg(crate::theme::ACCENT)),
                Span::raw(safe_text(self.query.text())),
                Span::styled(
                    if self.query.text().is_empty() {
                        " type to filter"
                    } else {
                        ""
                    },
                    Style::default().fg(crate::theme::DIM),
                ),
            ]),
            query_area,
        );
        let rows = inner.height.saturating_sub(2);
        let list_area = Rect::new(inner.x, inner.y.saturating_add(1), inner.width, rows);
        let footer_area = Rect::new(inner.x, inner.y + rows + 1, inner.width, 1);
        if self.entries.is_empty() {
            let label = match self.kind {
                CatalogKind::Model => "No selectable models are available for this location.",
                CatalogKind::Agent => "No selectable agents are available for this location.",
            };
            frame.render_widget(Paragraph::new(label), list_area);
        } else {
            let shown = self.shown();
            if shown.is_empty() {
                let label = match self.kind {
                    CatalogKind::Model => "No model matches this filter.",
                    CatalogKind::Agent => "No agent matches this filter.",
                };
                frame.render_widget(Paragraph::new(label), list_area);
            } else {
                let items: Vec<ListItem<'_>> = shown
                    .iter()
                    .map(|index| &self.entries[*index])
                    .map(|entry| {
                        ListItem::new(Line::from(vec![
                            entry.label.clone().into(),
                            Span::styled(
                                format!("  {}", entry.detail),
                                Style::default().fg(crate::theme::DIM),
                            ),
                        ]))
                    })
                    .collect();
                let mut state = ListState::default();
                state.select(shown.iter().position(|index| *index == self.selected));
                frame.render_stateful_widget(
                    List::new(items).highlight_symbol("› ").highlight_style(
                        Style::default()
                            .fg(crate::theme::INVERSE_TEXT)
                            .bg(crate::theme::PERMISSION),
                    ),
                    list_area,
                    &mut state,
                );
            }
        }
        frame.render_widget(
            Line::from(match self.kind {
                CatalogKind::Model => {
                    " Esc Cancel  ↑/↓ Move  →/← Variants  Type Filter  Enter Select "
                }
                CatalogKind::Agent => " Esc Cancel  ↑/↓ Move  Type Filter  Enter Select ",
            })
            .fg(crate::theme::DIM),
            footer_area,
        );
    }
}

fn model_entries(models: &[ModelInfo]) -> Vec<PickerEntry> {
    let mut entries = Vec::new();
    // Alphabetical by provider, then by model name within each provider.
    let mut models: Vec<&ModelInfo> = models.iter().collect();
    models.sort_by_cached_key(|model| {
        let name = model
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(model.model_id());
        (model.provider_id.to_lowercase(), name.to_lowercase())
    });
    for model in models {
        let id = model.model_id();
        if !model.enabled || id.is_empty() || !model_kind_is_chat(model) {
            continue;
        }
        let label = model
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(id);
        let name = safe_text(label);
        let provider = safe_text(&model.provider_id);
        let identity = format!(
            "{} {} {} {}",
            model.provider_id.to_lowercase(),
            id.to_lowercase(),
            label.to_lowercase(),
            format!("{}/{}", model.provider_id, id).to_lowercase()
        );
        entries.push(PickerEntry {
            choice: CatalogChoice::Model(ModelRef {
                id: id.to_owned(),
                provider_id: model.provider_id.clone(),
                variant: None,
            }),
            label: name.clone(),
            detail: match model.variants.len() {
                0 => provider.clone(),
                count => format!("{provider} · {count} variants ›"),
            },
            search: identity.clone(),
        });
        for variant in &model.variants {
            entries.push(PickerEntry {
                choice: CatalogChoice::Model(ModelRef {
                    id: id.to_owned(),
                    provider_id: model.provider_id.clone(),
                    variant: Some(variant.id.clone()),
                }),
                label: format!("  ↳ {}", safe_text(&variant.id)),
                detail: name.clone(),
                search: format!("{identity} {}", variant.id.to_lowercase()),
            });
        }
    }
    entries
}

fn agent_entries(agents: &[AgentInfo]) -> Vec<PickerEntry> {
    agents
        .iter()
        .filter(|agent| !agent.hidden && agent.mode.selectable())
        .map(|agent| {
            let name = safe_text(&agent.name);
            PickerEntry {
                choice: CatalogChoice::Agent {
                    id: agent.id.clone(),
                    name: name.clone(),
                },
                label: name,
                detail: safe_text(&agent.id),
                search: format!("{} {}", agent.id.to_lowercase(), agent.name.to_lowercase()),
            }
        })
        .collect()
}

fn model_kind_is_chat(model: &ModelInfo) -> bool {
    model.kind.as_deref().is_none_or(|kind| kind == "chat")
}

fn stepped_index(selected: usize, len: usize, delta: isize) -> usize {
    let current = isize::try_from(selected.min(len)).unwrap_or(isize::MAX);
    let length = isize::try_from(len).unwrap_or(isize::MAX);
    usize::try_from((current + delta).rem_euclid(length)).unwrap_or(0)
}

fn variant_indices(choices: &[CatalogChoice], current: &ModelRef) -> Vec<usize> {
    choices
        .iter()
        .enumerate()
        .filter(|(_, choice)| {
            matches!(choice, CatalogChoice::Model(model)
                if model.id == current.id && model.provider_id == current.provider_id)
        })
        .map(|(index, _)| index)
        .collect()
}

fn selected_entry(
    entries: &[PickerEntry],
    current_model: Option<&ModelRef>,
    current_agent: Option<&str>,
) -> usize {
    let current = entries.iter().position(|entry| match &entry.choice {
        CatalogChoice::Model(model) => current_model == Some(model),
        CatalogChoice::Agent { id, .. } => current_agent == Some(id.as_str()),
    });
    current.unwrap_or(0)
}

fn safe_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                '�'
            } else {
                character
            }
        })
        .collect()
}

fn entries_for(
    catalog: &runtime::LocationCatalog,
    kind: CatalogKind,
) -> Result<Vec<PickerEntry>, PickerUnavailable> {
    fn entries<T>(catalog: &runtime::CatalogView<T>) -> Result<&[T], PickerUnavailable> {
        catalog.loaded().ok_or_else(|| match &catalog.status {
            runtime::CatalogStatus::Failed { message } => {
                PickerUnavailable::CatalogReadFailed(message.clone())
            }
            _ => PickerUnavailable::CatalogNotLoaded,
        })
    }
    Ok(match kind {
        CatalogKind::Model => model_entries(entries(&catalog.models)?),
        CatalogKind::Agent => agent_entries(entries(&catalog.agents)?),
    })
}

#[cfg(test)]
mod tests {
    use harness_api::ModelRef;

    use super::stepped_index;

    use super::variant_indices;

    use super::CatalogChoice;

    #[test]
    fn models_sort_by_provider_then_name() {
        let wire: Vec<protocol_v2::ModelInfo> = serde_json::from_str(
            r#"[
                {"modelID": "z", "providerID": "openai", "name": "Zeta", "type": "chat"},
                {"modelID": "b", "providerID": "anthropic", "name": "beta", "type": "chat"},
                {"modelID": "a", "providerID": "openai", "name": "Alpha", "type": "chat"},
                {"modelID": "c", "providerID": "Anthropic2", "name": "Alpha", "type": "chat"}
            ]"#,
        )
        .expect("models");
        let models: Vec<_> = wire.iter().map(backend_opencode::model_info).collect();
        let order: Vec<String> = super::model_entries(&models)
            .into_iter()
            .map(|entry| format!("{} {}", entry.detail, entry.label))
            .collect();
        assert_eq!(
            order,
            [
                "anthropic beta",
                "Anthropic2 Alpha",
                "openai Alpha",
                "openai Zeta",
            ]
        );
    }

    #[test]
    fn variants_fold_under_their_model_until_unfolded() {
        let wire: Vec<protocol_v2::ModelInfo> = serde_json::from_str(
            r#"[
                {"modelID": "a", "providerID": "p", "name": "Alpha", "type": "chat",
                 "variants": [{"id": "high"}, {"id": "low"}]},
                {"modelID": "b", "providerID": "p", "name": "Beta", "type": "chat"}
            ]"#,
        )
        .expect("models");
        let models: Vec<_> = wire.iter().map(backend_opencode::model_info).collect();
        let entries = super::model_entries(&models);
        let mut picker = super::CatalogPicker {
            kind: super::CatalogKind::Model,
            scope: super::PickerScope::New(identity::ServerId::new()),
            location: identity::LocationKey::try_new("/w").expect("location"),
            epoch: identity::ConnectionEpoch::default(),
            session_title: String::new(),
            entries,
            selected: 0,
            query: crate::editor::Editor::new(),
            unfolded: None,
        };
        let key = |code| crossterm::event::KeyEvent::from(code);
        let chosen = |picker: &super::CatalogPicker| match &picker.entries[picker.selected].choice {
            CatalogChoice::Model(model) => (model.id.clone(), model.variant.clone()),
            CatalogChoice::Agent { .. } => unreachable!(),
        };
        // Down skips the folded variants.
        picker.handle_key(key(crossterm::event::KeyCode::Down));
        assert_eq!(chosen(&picker), ("b".into(), None));
        picker.handle_key(key(crossterm::event::KeyCode::Up));
        picker.handle_key(key(crossterm::event::KeyCode::Right));
        assert_eq!(chosen(&picker), ("a".into(), Some("high".into())));
        picker.handle_key(key(crossterm::event::KeyCode::Down));
        assert_eq!(chosen(&picker), ("a".into(), Some("low".into())));
        picker.handle_key(key(crossterm::event::KeyCode::Left));
        assert_eq!(chosen(&picker), ("a".into(), None));
    }

    #[test]
    fn cycling_wraps_in_both_directions() {
        assert_eq!(stepped_index(0, 3, 1), 1);
        assert_eq!(stepped_index(2, 3, 1), 0);
        assert_eq!(stepped_index(0, 3, -1), 2);
    }

    fn test_picker(models: &[protocol_v2::ModelInfo]) -> super::CatalogPicker {
        let models: Vec<_> = models.iter().map(backend_opencode::model_info).collect();
        super::CatalogPicker {
            kind: super::CatalogKind::Model,
            scope: super::PickerScope::New(identity::ServerId::new()),
            location: identity::LocationKey::try_new("/w").expect("location"),
            epoch: identity::ConnectionEpoch::default(),
            session_title: String::new(),
            entries: super::model_entries(&models),
            selected: 0,
            query: crate::editor::Editor::new(),
            unfolded: None,
        }
    }

    fn chosen(picker: &super::CatalogPicker) -> (String, Option<String>) {
        match &picker.entries[picker.selected].choice {
            CatalogChoice::Model(model) => (model.id.clone(), model.variant.clone()),
            CatalogChoice::Agent { .. } => unreachable!(),
        }
    }

    fn type_text(picker: &mut super::CatalogPicker, text: &str) {
        for character in text.chars() {
            picker.handle_key(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Char(character),
            ));
        }
    }

    #[test]
    fn a_tiny_terminal_keeps_the_escape_hint_without_underflowing() {
        let wire: Vec<protocol_v2::ModelInfo> = serde_json::from_str(
            r#"[{"modelID": "deepseek-4.1", "providerID": "opencode", "name": "DeepSeek", "type": "chat"}]"#,
        )
        .expect("models");
        let picker = test_picker(&wire);
        for (width, height) in [(24, 8), (12, 5), (8, 4), (4, 2), (1, 1)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                    .expect("catalog backend");
            terminal
                .draw(|frame| picker.render(frame, frame.area()))
                .expect("render bounded catalog");
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).expect("backend");
        terminal
            .draw(|frame| picker.render(frame, frame.area()))
            .expect("render catalog");
        let text: String = (0..8)
            .map(|row| {
                (0..24)
                    .filter_map(|column| terminal.backend().buffer().cell((column, row)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Esc"), "escape hint survives: {text}");
    }

    #[test]
    fn the_query_filters_provider_model_and_variant_case_insensitively() {
        let wire: Vec<protocol_v2::ModelInfo> = serde_json::from_str(
            r#"[
                {"modelID": "deepseek-4.1", "providerID": "opencode", "name": "DeepSeek",
                 "type": "chat", "variants": [{"id": "high"}, {"id": "low"}]},
                {"modelID": "gpt-5", "providerID": "openai", "name": "GPT", "type": "chat"}
            ]"#,
        )
        .expect("models");
        let mut picker = test_picker(&wire);
        type_text(&mut picker, "DeepSeek");
        assert_eq!(picker.query(), "DeepSeek");
        assert_eq!(chosen(&picker), ("deepseek-4.1".into(), None));
        picker.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Esc,
        ));

        let mut opencode = test_picker(&wire);
        type_text(&mut opencode, "OPENCODE");
        assert_eq!(chosen(&opencode), ("deepseek-4.1".into(), None));

        let mut variant = test_picker(&wire);
        type_text(&mut variant, "HIGH");
        assert_eq!(
            chosen(&variant),
            ("deepseek-4.1".into(), Some("high".into()))
        );

        let mut no_match = test_picker(&wire);
        type_text(&mut no_match, "zzz");
        assert!(!no_match.has_selection());
        assert_eq!(
            no_match.handle_key(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Enter
            )),
            super::PickerAction::Moved,
            "Enter cannot submit a filter with no matches"
        );
    }

    #[test]
    fn filtering_keeps_variants_expanded_and_selection_by_identity() {
        let wire: Vec<protocol_v2::ModelInfo> = serde_json::from_str(
            r#"[
                {"modelID": "a", "providerID": "p", "name": "Alpha", "type": "chat",
                 "variants": [{"id": "high"}, {"id": "low"}]},
                {"modelID": "b", "providerID": "p", "name": "Beta", "type": "chat"}
            ]"#,
        )
        .expect("models");
        let mut picker = test_picker(&wire);
        picker.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Right,
        ));
        assert_eq!(chosen(&picker), ("a".into(), Some("high".into())));
        type_text(&mut picker, "hi");
        assert_eq!(
            chosen(&picker),
            ("a".into(), Some("high".into())),
            "the selected variant stays selected while it remains visible"
        );
        let shown = picker.shown();
        assert_eq!(shown.len(), 1, "only the matching variant is shown");
        picker.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Backspace,
        ));
        picker.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Backspace,
        ));
        assert_eq!(picker.query(), "");
        assert_eq!(chosen(&picker), ("a".into(), Some("high".into())));
    }

    #[test]
    fn bare_effort_unfolds_the_current_model_and_keeps_its_identity() {
        let wire: Vec<protocol_v2::ModelInfo> = serde_json::from_str(
            r#"[
                {"modelID": "a", "providerID": "p", "name": "Alpha", "type": "chat",
                 "variants": [{"id": "high"}, {"id": "low"}]},
                {"modelID": "b", "providerID": "p", "name": "Beta", "type": "chat"}
            ]"#,
        )
        .expect("models");
        let mut picker = test_picker(&wire);
        let folded = picker.shown().len();
        let base = ModelRef {
            id: "a".to_owned(),
            provider_id: "p".to_owned(),
            variant: None,
        };
        picker.select_effort(&base);
        assert_eq!(chosen(&picker), ("a".into(), None));
        assert!(
            picker.shown().len() > folded,
            "the current model's variants are visible for effort"
        );
        let high = ModelRef {
            variant: Some("low".to_owned()),
            ..base
        };
        picker.select_effort(&high);
        assert_eq!(chosen(&picker), ("a".into(), Some("low".into())));
    }

    #[test]
    fn effort_cycling_stays_on_the_current_model() {
        let base = ModelRef {
            id: "model-a".to_owned(),
            provider_id: "provider".to_owned(),
            variant: None,
        };
        let other = ModelRef {
            id: "model-b".to_owned(),
            ..base.clone()
        };
        let choices = [
            CatalogChoice::Model(base.clone()),
            CatalogChoice::Model(other),
            CatalogChoice::Model(ModelRef {
                variant: Some("high".to_owned()),
                ..base.clone()
            }),
        ];
        assert_eq!(variant_indices(&choices, &base), [0, 2]);
    }
}
