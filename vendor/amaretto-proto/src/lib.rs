//! Shared contracts for amaretto.
//!
//! The frame format, message catalogues, event kinds, configuration
//! schema and naming rules defined in `docs/00-INIT.md` Part B are
//! implemented here. `docs/00-INIT.md` is the single source of truth:
//! if code and that document disagree, the code is wrong.

mod version;
pub use version::{PROTOCOL_VERSION, VERSION};

/// Client <-> daemon message catalogue (task I-05).
pub mod client;
/// Length-prefixed JSON frame codec (task I-04).
pub mod codec;
/// Daemon <-> core message catalogue (task I-06).
pub mod core;
/// Error codes (task I-11).
pub mod errors;
/// Event log kinds, payloads and invariants (task I-07).
pub mod events;
/// Live frames and live-state folding (tasks I-05, I-06, D-16).
pub mod live;
/// Filesystem path resolution (task I-03).
pub mod paths;
/// Wire-debug frame redaction (task I-12).
pub mod wire_debug;
