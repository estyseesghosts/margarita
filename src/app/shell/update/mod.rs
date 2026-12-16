//! The update path, split by the domain a key changes.
//!
//! The router in the shell decides which leaf owns a key; each leaf here
//! holds the handling for one domain and never looks up a completion's
//! target from the current route.

pub(super) mod composer;
pub(super) mod jobs;
pub(super) mod overlay;
pub(super) mod overview;
pub(super) mod permissions;
pub(super) mod session;
