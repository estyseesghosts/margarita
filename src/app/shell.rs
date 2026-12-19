#[cfg(test)]
mod amaretto_defer_tests;
#[cfg(test)]
mod codex_tests;
mod compaction;
pub(crate) mod draw;
mod effects;
mod input;
pub(super) mod layout;
#[cfg(test)]
mod live_tests;
mod mcp;
mod open;
mod operations;
pub(crate) mod overlay;
mod persist;
mod queue;
#[cfg(test)]
mod replay_referee_tests;
mod skills;

use super::activity;
use super::catalog;
use super::catalog::NewModelSource;
use super::changes;
use super::composer;
use super::connection;
use super::conversation;
use super::dispatches;
use super::dispatches::Settling;
use super::dispatches::SettlingKind;
use super::exit;
use super::notice;
use super::notice::Tone;
use super::overview;
use super::permissions;
use super::persistence;
use super::screen;
use super::screen::OverlayBase;
use super::screen::Route;

use run::exit_flush_grace;
#[cfg(test)]
use run::run_loop;
#[cfg(test)]
use run::service_stopped_error;

use crate::app::shell::effects::Effects;

use notice::Notice;

mod app;
use app::create_baseline_from;
use app::draw;
use app::event_needs_draw;
use app::expand_pastes;
use app::paste_placeholder;
#[cfg(test)]
use app::permission_choices;
use app::select_launch_server;
#[cfg(test)]
use app::settle_child_watch_disable;
#[cfg(test)]
use app::snapshot_painted_changed;
#[cfg(test)]
use app::transcript_inputs_changed;
#[cfg(test)]
use app::wheel_rows;
pub(crate) use app::AgentTarget;
pub(crate) use app::App;
use app::Completion;
pub(crate) use app::CreateFollow;
pub(crate) use app::CreatePurpose;
use app::CtrlC;
pub(crate) use app::Draft;
pub(crate) use app::InitialPrompt;
use app::NewDraft;
use app::NewLocationDefaults;
pub(crate) use app::NewLocationRead;
pub(crate) use app::PendingForkLanding;
pub(crate) use app::PendingUnknownCreate;
pub(crate) use app::PermissionScreen;
pub(crate) use app::PolicyView;
use app::RevertStep;
pub(crate) use app::RulesView;
pub(crate) use app::StatsView;
pub(crate) use app::UsageLimitView;
pub(crate) use app::WelcomeCache;
use app::PASTE_COLLAPSE_CHARS;
use app::TURN_IDLE_GRACE;
#[cfg(test)]
use client_core::draft_recovery::ComposerCapture;
#[cfg(test)]
use client_core::draft_recovery::StoredComposer;
pub(super) mod run;
#[cfg(test)]
mod tests;
mod timing;
mod update;
