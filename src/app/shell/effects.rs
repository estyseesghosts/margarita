//! The effects path: the one handle for background work, the dispatcher,
//! and one completion leaf per family.
//!
//! A completion carries the exact target it was dispatched with. The family
//! that receives it is decided from the completion itself, so settling a
//! reply never consults the current route.

mod command;
mod complete;
pub(super) mod handle;
mod interaction;
mod prompt;
mod queue;
mod session;

pub(in crate::app::shell) use handle::Effects;
