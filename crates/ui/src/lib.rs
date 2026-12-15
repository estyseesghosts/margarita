//! Reusable terminal renderers and the one dark palette.
//!
//! These modules paint from plain values: no application state, no service,
//! no event loop. Margarita's TUI and the transcript renderer both depend on
//! this crate instead of reaching into each other.

pub mod diff_view;
pub mod theme;
pub mod throbber;
pub mod ui;
pub mod usage;
pub mod welcome;
