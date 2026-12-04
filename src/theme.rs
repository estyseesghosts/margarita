//! The reference dark palette (`margarita/src/ui/theme.ts`, `dark`).
//!
//! Every transcript colour comes from here so one role has one appearance.

use ratatui::style::Color;

/// Body text.
pub(crate) const TEXT: Color = Color::Rgb(0xe6, 0xe6, 0xe6);
/// Secondary text: summaries, gutters, hints.
pub(crate) const DIM: Color = Color::Rgb(0x8a, 0x8a, 0x8a);
/// Focus, running work and diff hunk headers.
pub(crate) const ACCENT: Color = Color::Rgb(0xe4, 0x67, 0x7e);
/// Failures and removed diff lines.
pub(crate) const ERROR: Color = Color::Rgb(0xff, 0x6b, 0x6b);
/// Truncation and caution notes.
pub(crate) const WARN: Color = Color::Rgb(0xe5, 0xc0, 0x7b);
/// Completed work and added diff lines.
pub(crate) const SUCCESS: Color = Color::Rgb(0x7f, 0xc7, 0x7f);
/// User prompt text.
pub(crate) const USER: Color = Color::Rgb(0xf2, 0xf2, 0xf2);
/// User prompt background.
pub(crate) const USER_BG: Color = Color::Rgb(0x3a, 0x3a, 0x3a);
/// Background of an added line in a full diff.
pub(crate) const ADDED_BG: Color = Color::Rgb(0x1f, 0x3a, 0x26);
/// Background of a removed line in a full diff.
pub(crate) const REMOVED_BG: Color = Color::Rgb(0x46, 0x23, 0x2a);
