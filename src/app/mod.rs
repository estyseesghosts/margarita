//! The application: state domains, the shell that composes them, and the
//! terminal surfaces they paint.
//!
//! This module root is a table of contents. Each domain owns its state and
//! the methods that keep its invariants; `shell` is the one leaf that wires
//! them into an application, and `draw`/`overlay` are the rendering leaves
//! other modules are allowed to call.

mod activity;
mod catalog;
mod changes;
mod composer;
mod connection;
mod conversation;
mod dispatches;
mod exit;
mod notice;
mod overview;
mod permissions;
mod persistence;
pub(crate) mod screen;
mod shell;

pub(crate) use shell::draw;
pub(crate) use shell::draw::safe_text;
pub(crate) use shell::overlay;
pub(crate) use shell::run::run;
pub(crate) use shell::AgentTarget;
pub(crate) use shell::Draft;
pub(crate) use shell::InitialPrompt;
pub(crate) use shell::NewLocationRead;
pub(crate) use shell::PendingForkLanding;
pub(crate) use shell::PendingUnknownCreate;
pub(crate) use shell::PermissionScreen;
pub(crate) use shell::PolicyView;
pub(crate) use shell::RulesView;
pub(crate) use shell::StatsView;
pub(crate) use shell::UsageLimitView;
pub(crate) use shell::WelcomeCache;
