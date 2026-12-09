//! The one dark palette. Every colour role in the app resolves here;
//! `tests/theme_literals.rs` fails if a colour literal appears elsewhere.

use ratatui::style::Color;

/// Body text.
pub(crate) const TEXT: Color = Color::Rgb(0xe6, 0xe6, 0xe6);
/// Bold names and titles.
pub(crate) const TEXT_STRONG: Color = Color::Rgb(0xff, 0xff, 0xff);
/// Secondary text, hints and summaries.
pub(crate) const DIM: Color = Color::Rgb(0x8a, 0x8a, 0x8a);
/// Rules and the composer's border.
pub(crate) const SUBTLE: Color = Color::Rgb(0x59, 0x59, 0x59);
/// Text on a light selection background.
pub(crate) const INVERSE_TEXT: Color = Color::Rgb(0x00, 0x00, 0x00);
/// Throbber glyph and verb, focus marker.
pub(crate) const ACCENT: Color = Color::Rgb(0xe8, 0xa2, 0x5a);
/// Throbber shimmer peak.
pub(crate) const ACCENT_LIGHT: Color = Color::Rgb(0xff, 0xd3, 0xa8);
/// Selected row text, matched text, links.
pub(crate) const SELECTION: Color = Color::Rgb(0x87, 0xaf, 0xff);
/// Overlay rule, dialog titles, inline code.
pub(crate) const PERMISSION: Color = Color::Rgb(0xa3, 0xac, 0xf0);
/// Completed tool dot, success text.
pub(crate) const SUCCESS: Color = Color::Rgb(0x7f, 0xc7, 0x7f);
/// Failed tool dot, error text, stall target.
pub(crate) const ERROR: Color = Color::Rgb(0xff, 0x6b, 0x6b);
/// Caution notes and "needs input".
pub(crate) const WARNING: Color = Color::Rgb(0xe5, 0xc0, 0x7b);
/// Goal indicator.
pub(crate) const GOAL: Color = Color::Rgb(0x5f, 0x9f, 0xef);
/// Counts of running shells and agents.
pub(crate) const BACKGROUND_WORK: Color = Color::Rgb(0x56, 0xb6, 0xc2);
/// Agent name in the footer.
pub(crate) const AGENT: Color = Color::Rgb(0x58, 0xae, 0xe3);
/// User prompt text.
pub(crate) const USER_FG: Color = Color::Rgb(0xff, 0xff, 0xff);
/// User prompt strip.
pub(crate) const USER_BG: Color = Color::Rgb(0x5a, 0x5a, 0x5a);
/// `!` marker of shell entries.
pub(crate) const SHELL: Color = Color::Rgb(0xf0, 0x7a, 0xa8);
/// Background of a `!` command echo.
pub(crate) const SHELL_BG: Color = Color::Rgb(0x3b, 0x35, 0x52);
/// New-content pill text.
pub(crate) const PILL_FG: Color = Color::Rgb(0xff, 0xff, 0xff);
/// New-content pill background.
pub(crate) const PILL_BG: Color = Color::Rgb(0x3a, 0x3a, 0x3a);
/// Added diff row background.
pub(crate) const DIFF_ADDED_BG: Color = Color::Rgb(0x07, 0x30, 0x44);
/// Removed diff row background.
pub(crate) const DIFF_REMOVED_BG: Color = Color::Rgb(0x5a, 0x0a, 0x0a);
/// Changed words in an added row (word-level emphasis, spec role).
#[allow(dead_code)]
pub(crate) const DIFF_ADDED_WORD: Color = Color::Rgb(0x0e, 0x5a, 0x80);
/// Changed words in a removed row (word-level emphasis, spec role).
#[allow(dead_code)]
pub(crate) const DIFF_REMOVED_WORD: Color = Color::Rgb(0x8c, 0x1a, 0x1a);
/// `+` marker and its line number.
pub(crate) const DIFF_ADDED_MARK: Color = Color::Rgb(0x56, 0xb6, 0xc2);
/// `-` marker and its line number.
pub(crate) const DIFF_REMOVED_MARK: Color = Color::Rgb(0xf0, 0x7a, 0xa8);
/// Fenced code text.
pub(crate) const CODE: Color = Color::Rgb(0xff, 0xd3, 0xa8);

/// RGB components of a role colour, for the throbber shimmer blend.
pub(crate) const fn components(color: Color) -> Option<(u8, u8, u8)> {
    match color {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

/// Builds an RGB colour from components (the shimmer blend only).
pub(crate) const fn from_components(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}
