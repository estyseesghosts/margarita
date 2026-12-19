//! The new-session catalog and the caches the header reads.
//!
//! A blank session's model/agent choice is captured per server and location,
//! with the epoch it was read on, so a pick from an old connection can never
//! be applied to a new one. The greeting and slash-command caches live beside
//! it because they are also read from the painted snapshot rather than owned
//! by the conversation.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;

use identity::LocationKey;
use identity::ServerId;
use identity::SessionKey;
use ratatui::layout::Rect;
use runtime::ServerSnapshot;

use super::overview::Overview;
use super::screen::Route;
use super::screen::Screen;
use super::AgentTarget;
use super::InitialPrompt;
use super::NewLocationRead;
use super::PendingForkLanding;
use super::PendingUnknownCreate;
use super::WelcomeCache;
use anyhow::Context;
use anyhow::Result;

use crate::catalog::CatalogKind;
use crate::catalog::CatalogPicker;
use crate::editor::Editor;
use crate::service::ClientService;
use harness_api::ModelRef;

/// The not-yet-created session's model and agent choice.
///
/// Fields are `pub(super)`: the shell and its update leaves read and write
/// them, nothing outside the application does.
#[derive(Clone, Debug, Default)]
pub(crate) struct NewChoice {
    pub(super) model: Option<ModelRef>,
    pub(super) agent: Option<String>,
    /// Whether the defaults were read for the current blank session.
    pub(super) seeded: bool,
    pub(super) model_source: NewModelSource,
    pub(super) explicit_agent: bool,
    pub(super) epoch: Option<identity::ConnectionEpoch>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum NewModelSource {
    #[default]
    ServerDefault,
    Inherited,
    Cli,
    Picker,
    /// A project or application pin from the shared preference store.
    Pin,
}

/// The blank session's editor and the revision its text was last saved at.
pub(crate) struct NewEditor {
    pub(super) editor: Editor,
    pub(super) revision: u64,
    pub(super) literal: bool,
}

/// Everything captured for the not-yet-created session.
pub(crate) struct Catalog {
    pub(super) new_choice: NewChoice,
    pub(super) new_choice_target: Option<(LocationKey, ServerId)>,
    pub(super) new_choices: BTreeMap<(LocationKey, ServerId), NewChoice>,
    pub(super) new_snapshot: Option<Arc<ServerSnapshot>>,
    pub(super) new_location_reads: BTreeSet<NewLocationRead>,
    /// Scopes whose defaults read failed (error or timeout). Kept out of
    /// the active reads so a failure cannot hot-retry every tick, and
    /// retried when the new-session flow is re-entered for the scope.
    pub(super) new_location_failed_reads: BTreeSet<NewLocationRead>,
    /// Whether the previous drive was inside the new-session flow, so a
    /// re-entry (not every tick) can retry a failed catalog slot.
    pub(super) was_choosing_new: bool,
    /// The new-session target at the previous drive, for the same retry.
    pub(super) last_new_target: Option<(LocationKey, ServerId)>,
    /// Sessions already listed for the pending creation target when the
    /// create was dispatched. An Unknown outcome may land only on a
    /// session outside this set: the daemon-created one, never a guess.
    pub(super) create_baseline: Option<BTreeSet<SessionKey>>,
    /// An Unknown creation waiting for its reconciled listing to land.
    pub(super) pending_unknown_create: Option<PendingUnknownCreate>,
    pub(super) pending_fork: Option<PendingForkLanding>,
    pub(super) new_editors: BTreeMap<(LocationKey, ServerId), NewEditor>,
    /// Where margarita was launched: the blank new session's home.
    pub(super) home: Option<(LocationKey, ServerId)>,
    pub(super) send_new_draft: Option<InitialPrompt>,
    /// Cached session header: last `(greeting, detail, directory, width)` and lines.
    pub(super) welcome_cache: Option<WelcomeCache>,
    /// Cache for the draw path's slash-command list: the snapshot key it
    /// was built from and the commands themselves.
    pub(super) slash_cache_key: u64,
    pub(super) slash_cache: Vec<String>,
    /// One stable greeting per session for the process lifetime, plus the
    /// recent picks it avoids repeating (`GreetingSelector`).
    pub(super) greetings: BTreeMap<SessionKey, String>,
    pub(super) recent_greetings: Vec<String>,
    /// The greeting for the not-yet-created session shown at launch.
    pub(super) fresh_greeting: String,
    /// Focused agent-list row index (C3-04; replaces the ↓ jobs panel focus).
    /// `Some(i)` rows: 0 = main, 1.. = children in display order.
    pub(super) agent_focus: Option<usize>,
    /// Painted agent-row hit rects (C3-04), rebuilt each frame.
    pub(super) agent_hits: Vec<(Rect, AgentTarget)>,
}

impl Catalog {
    pub(super) fn new() -> Self {
        Self {
            new_choice: NewChoice::default(),
            new_choice_target: None,
            new_choices: BTreeMap::new(),
            new_snapshot: None,
            new_location_reads: BTreeSet::new(),
            new_location_failed_reads: BTreeSet::new(),
            was_choosing_new: false,
            last_new_target: None,
            create_baseline: None,
            pending_unknown_create: None,
            pending_fork: None,
            new_editors: BTreeMap::new(),
            home: None,
            send_new_draft: None,
            welcome_cache: None,
            slash_cache_key: 0,
            slash_cache: Vec::new(),
            greetings: BTreeMap::new(),
            recent_greetings: Vec::new(),
            fresh_greeting: margarita_ui::welcome::greeting(&[]),
            agent_focus: None,
            agent_hits: Vec::new(),
        }
    }

    /// Applies one picker choice to the pending new-session defaults.
    pub(super) fn choose_new(
        &mut self,
        picker: &crate::catalog::CatalogPicker,
    ) -> anyhow::Result<()> {
        use anyhow::Context;

        use crate::catalog::CatalogChoice;

        let snapshot = self
            .new_snapshot
            .as_ref()
            .context("waiting for the server snapshot")?;
        match picker
            .selected_if_current(snapshot, None)
            .context("that choice is unavailable")?
        {
            CatalogChoice::Model(model) => {
                self.new_choice.model = Some(model);
                self.new_choice.model_source = NewModelSource::Picker;
            }
            CatalogChoice::Agent { id, .. } => {
                self.new_choice.agent = Some(id);
                self.new_choice.explicit_agent = true;
            }
        }
        Ok(())
    }

    /// The location and server a blank new session will be created at.
    pub(super) fn new_target(&self, overview: &Overview) -> Option<(LocationKey, ServerId)> {
        overview.project.clone().or_else(|| self.home.clone())
    }

    /// Keeps the blank session's choice and editor cache in step with the
    /// selected target and its server snapshot.
    pub(super) fn sync_new_location(
        &mut self,
        overview: &mut Overview,
        screen: &Screen,
        service: &ClientService,
    ) {
        if !screen.choosing_new() {
            return;
        }
        let target = self.new_target(overview);
        if self.new_choice_target != target {
            if let Some(previous) = self.new_choice_target.take() {
                self.new_choices
                    .insert(previous.clone(), std::mem::take(&mut self.new_choice));
                self.new_editors.insert(
                    previous,
                    NewEditor {
                        editor: std::mem::take(&mut overview.editor),
                        revision: std::mem::take(&mut overview.revision),
                        literal: std::mem::take(&mut overview.literal),
                    },
                );
            }
            if let Some(target) = &target {
                self.new_choice = self.new_choices.remove(target).unwrap_or_default();
                if let Some(draft) = self.new_editors.remove(target) {
                    overview.editor = draft.editor;
                    overview.revision = draft.revision;
                    overview.literal = draft.literal;
                }
            }
            self.new_choice.seeded = false;
            self.new_choice_target = target.clone();
        }
        let Some((location, server)) = target else {
            return;
        };
        let next = service.snapshot(server);
        let epoch = next.as_ref().map(|snapshot| snapshot.epoch);
        if self.new_choice.epoch != epoch {
            self.new_choice.epoch = epoch;
            self.new_choice.seeded = false;
            if matches!(
                self.new_choice.model_source,
                NewModelSource::Inherited | NewModelSource::ServerDefault | NewModelSource::Pin
            ) {
                self.new_choice.model = None;
                self.new_choice.model_source = NewModelSource::ServerDefault;
            }
            if !self.new_choice.explicit_agent {
                self.new_choice.agent = None;
            }
        }
        self.new_snapshot = next;
        self.seed_new_choice(&location);
    }

    /// Seeds the blank session's agent and model from the newest top-level
    /// session at the location, once the server has listed them.
    fn seed_new_choice(&mut self, location: &LocationKey) {
        if self.new_choice.seeded {
            return;
        }
        let Some(snapshot) = self
            .new_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
        else {
            return;
        };
        let Some(catalog) = snapshot.catalog_for_location(location) else {
            return;
        };
        let Some(models) = catalog.models.loaded() else {
            return;
        };
        let agents = catalog.agents.loaded();
        // A harness that advertises no agent catalog will never load one, so
        // waiting for it would keep the model from seeding forever. Wait only
        // when the harness actually offers agents.
        let agents_offered = snapshot
            .capabilities
            .state(harness_api::Feature::Agents)
            .reason()
            .is_none();
        if agents.is_none() && agents_offered {
            return;
        }
        let last = snapshot
            .sessions
            .iter()
            .filter(|item| {
                item.parent.is_none() && !item.archived && item.location == location.as_str()
            })
            .max_by_key(|item| item.updated_ms);
        if !self.new_choice.explicit_agent {
            self.new_choice.agent = last
                .and_then(|item| item.agent.as_ref())
                .filter(|id| {
                    agents.is_some_and(|agents| {
                        agents.iter().any(|agent| {
                            &agent.id == *id && !agent.hidden && agent.mode.selectable()
                        })
                    })
                })
                .cloned();
        }
        if self.new_choice.model_source == NewModelSource::ServerDefault {
            if let Some(model) = last
                .and_then(|item| item.model.as_ref())
                .filter(|model| harness_api::check_model(model, Some(models)).is_ok())
            {
                self.new_choice.model = Some(model.clone());
                self.new_choice.model_source = NewModelSource::Inherited;
            }
        }
        self.new_choice.seeded = true;
    }
    /// Builds the picker for the blank session's model or agent choice.
    pub(super) fn new_picker(
        &self,
        overview: &Overview,
        kind: CatalogKind,
    ) -> Result<CatalogPicker> {
        let (location, server) = self
            .new_target(overview)
            .context("no directory for a new session")?;
        let snapshot = self
            .new_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.server == server)
            .context("waiting for the server snapshot")?;
        let (feature, catalog_feature, label) = match kind {
            CatalogKind::Model => (
                harness_api::Feature::ModelSelection,
                harness_api::Feature::Models,
                "model",
            ),
            CatalogKind::Agent => (
                harness_api::Feature::AgentSelection,
                harness_api::Feature::Agents,
                "agent",
            ),
        };
        if let Some(reason) = snapshot.capabilities.state(feature).reason() {
            anyhow::bail!("the selected harness does not offer {label} selection: {reason}");
        }
        if let Some(reason) = snapshot.capabilities.state(catalog_feature).reason() {
            anyhow::bail!("the selected harness does not offer the {label} catalog: {reason}");
        }
        Ok(CatalogPicker::for_new_session(
            snapshot,
            &location,
            kind,
            self.new_choice.model.as_ref(),
            self.new_choice.agent.as_deref(),
        )?)
    }

    /// Opens the picker for the blank session's model or agent choice.
    pub(super) fn open_new_catalog(
        &mut self,
        screen: &mut Screen,
        overview: &Overview,
        kind: CatalogKind,
    ) -> Result<()> {
        let picker = self.new_picker(overview, kind)?;
        screen.overlay_base = Some(if screen.fresh {
            super::screen::OverlayBase::Blank
        } else {
            super::screen::OverlayBase::Overview
        });
        screen.route = Route::Catalog(Box::new(picker));
        Ok(())
    }

    /// Steps the blank session's agent choice.
    pub(super) fn cycle_new_agent(&mut self, overview: &Overview, delta: isize) -> Result<()> {
        let mut picker = self.new_picker(overview, CatalogKind::Agent)?;
        picker.step(delta);
        self.choose_new(&picker)
    }

    /// Steps the blank session's model variant.
    pub(super) fn cycle_new_effort(&mut self, overview: &Overview, delta: isize) -> Result<()> {
        let mut picker = self.new_picker(overview, CatalogKind::Model)?;
        picker.step_variant(delta);
        self.choose_new(&picker)
    }
    /// The model a new session should be created with, after checking it is
    /// available in the target directory.
    pub(super) fn new_model_for_create(&self, location: &LocationKey) -> Result<Option<ModelRef>> {
        if self.new_choice.model_source == NewModelSource::ServerDefault {
            return Ok(None);
        }
        let Some(model) = &self.new_choice.model else {
            return Ok(None);
        };
        let models = self
            .new_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status == runtime::ConnectionStatus::Ready)
            .and_then(|snapshot| snapshot.catalog_for_location(location))
            .and_then(|catalog| catalog.models.loaded());
        match harness_api::check_model(model, models) {
            Ok(()) => Ok(Some(model.clone())),
            Err(reason)
                if matches!(
                    self.new_choice.model_source,
                    NewModelSource::Cli | NewModelSource::Picker
                ) =>
            {
                anyhow::bail!(
                    "The selected model or variant is unavailable in this directory: {reason}"
                )
            }
            Err(_) => Ok(None),
        }
    }
}
