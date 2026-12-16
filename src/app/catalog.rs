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

use super::AgentTarget;
use super::InitialPrompt;
use super::NewEditor;
use super::NewLocationRead;
use super::PendingForkLanding;
use super::PendingUnknownCreate;
use super::WelcomeCache;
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
}
