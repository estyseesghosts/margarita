//! The one dark palette. Every colour role in the app resolves here;
//! `tests/theme_literals.rs` fails if a colour literal appears elsewhere.

use ratatui::style::Color;

/// Body text.
pub const TEXT: Color = Color::Rgb(0xe6, 0xe6, 0xe6);
/// Bold names and titles.
pub const TEXT_STRONG: Color = Color::Rgb(0xff, 0xff, 0xff);
/// Secondary text, hints and summaries.
pub const DIM: Color = Color::Rgb(0x8a, 0x8a, 0x8a);
/// Rules and the composer's border.
pub const SUBTLE: Color = Color::Rgb(0x59, 0x59, 0x59);
/// Text on a light selection background.
#[allow(dead_code)] // spec role; C3 restyles consume it
pub const INVERSE_TEXT: Color = Color::Rgb(0x00, 0x00, 0x00);
/// The default accent: throbber glyph and verb, focus marker, welcome cat.
pub const DEFAULT_ACCENT: Color = Color::Rgb(0xe4, 0x67, 0x7e);
/// Throbber shimmer peak.
pub const ACCENT_LIGHT: Color = Color::Rgb(0xff, 0xd3, 0xa8);
/// Selected row text, matched text, links.
pub const SELECTION: Color = Color::Rgb(0x87, 0xaf, 0xff);
/// Overlay rule, dialog titles, inline code.
pub const PERMISSION: Color = Color::Rgb(0xa3, 0xac, 0xf0);
/// Completed tool dot, success text.
pub const SUCCESS: Color = Color::Rgb(0x7f, 0xc7, 0x7f);
/// Failed tool dot, error text, stall target.
pub const ERROR: Color = Color::Rgb(0xff, 0x6b, 0x6b);
/// Caution notes and "needs input".
pub const WARNING: Color = Color::Rgb(0xe5, 0xc0, 0x7b);
/// Goal indicator.
pub const GOAL: Color = Color::Rgb(0x5f, 0x9f, 0xef);
/// Counts of running shells and agents.
pub const BACKGROUND_WORK: Color = Color::Rgb(0x56, 0xb6, 0xc2);
/// Agent name in the footer.
pub const AGENT: Color = Color::Rgb(0x58, 0xae, 0xe3);
/// User prompt text.
pub const USER_FG: Color = Color::Rgb(0xff, 0xff, 0xff);
/// User prompt strip.
pub const USER_BG: Color = Color::Rgb(0x5a, 0x5a, 0x5a);
/// `!` marker of shell entries.
pub const SHELL: Color = Color::Rgb(0xf0, 0x7a, 0xa8);
/// Background of a `!` command echo.
pub const SHELL_BG: Color = Color::Rgb(0x3b, 0x35, 0x52);
/// New-content pill text.
pub const PILL_FG: Color = Color::Rgb(0xff, 0xff, 0xff);
/// New-content pill background.
pub const PILL_BG: Color = Color::Rgb(0x3a, 0x3a, 0x3a);
/// Added diff row background.
pub const DIFF_ADDED_BG: Color = Color::Rgb(0x07, 0x30, 0x44);
/// Removed diff row background.
pub const DIFF_REMOVED_BG: Color = Color::Rgb(0x5a, 0x0a, 0x0a);
/// Changed words in an added row (word-level emphasis, spec role).
#[allow(dead_code)]
pub const DIFF_ADDED_WORD: Color = Color::Rgb(0x0e, 0x5a, 0x80);
/// Changed words in a removed row (word-level emphasis, spec role).
#[allow(dead_code)]
pub const DIFF_REMOVED_WORD: Color = Color::Rgb(0x8c, 0x1a, 0x1a);
/// `+` marker and its line number.
pub const DIFF_ADDED_MARK: Color = Color::Rgb(0x56, 0xb6, 0xc2);
/// `-` marker and its line number.
pub const DIFF_REMOVED_MARK: Color = Color::Rgb(0xf0, 0x7a, 0xa8);
/// Fenced code text.
pub const CODE: Color = Color::Rgb(0xff, 0xd3, 0xa8);

static ACCENT: std::sync::OnceLock<Color> = std::sync::OnceLock::new();

/// The accent colour for this process: the configured one once [`set_accent`]
/// has run, otherwise [`DEFAULT_ACCENT`].
#[must_use]
pub fn accent() -> Color {
    ACCENT.get().copied().unwrap_or(DEFAULT_ACCENT)
}

/// Sets the accent for this process. Only the first call takes effect.
pub fn set_accent(color: Color) {
    let _ = ACCENT.set(color);
}

/// Parses an accent written as `#RRGGBB` (either letter case).
#[must_use]
pub fn parse_accent(text: &str) -> Option<Color> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(Color::Rgb(
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    ))
}

/// RGB components of a role colour, for the throbber shimmer blend.
pub const fn components(color: Color) -> Option<(u8, u8, u8)> {
    match color {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

/// Builds an RGB colour from components (the shimmer blend only).
pub const fn from_components(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

/// How much colour the terminal can show, decided once at startup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorMode {
    /// Truecolour (RGB) output.
    Rgb,
    /// xterm-256 output; RGB roles are downsampled once per frame.
    Indexed256,
    /// No colours (`NO_COLOR`); every colour maps to `Color::Reset`.
    Reset,
}

static COLOR_MODE: std::sync::OnceLock<ColorMode> = std::sync::OnceLock::new();

/// The colour mode decided from the process environment, exactly once.
#[must_use]
pub fn color_mode() -> ColorMode {
    *COLOR_MODE.get_or_init(|| {
        let env: std::collections::HashMap<String, String> = std::env::vars().collect();
        detect_color_mode(&env)
    })
}

/// Pure environment decision, so the matrix is testable without mutating
/// the process environment.
///
/// Rules, in order: non-empty `NO_COLOR` wins (no colours). Inside tmux
/// (`TMUX` set) the mode is 256 unless `MARGARITA_TRUECOLOR=1`. Otherwise
/// truecolour when `COLORTERM` is `truecolor`/`24bit`, `WT_SESSION` is set,
/// or `TERM_PROGRAM` is WezTerm/iTerm.app/vscode; anything else is 256.
#[must_use]
pub fn detect_color_mode(env: &std::collections::HashMap<String, String>) -> ColorMode {
    let nonempty = |key: &str| env.get(key).is_some_and(|value| !value.is_empty());
    if nonempty("NO_COLOR") {
        return ColorMode::Reset;
    }
    let truecolor_hint = matches!(
        env.get("COLORTERM").map(String::as_str),
        Some("truecolor" | "24bit")
    ) || env.contains_key("WT_SESSION")
        || matches!(
            env.get("TERM_PROGRAM").map(String::as_str),
            Some("WezTerm" | "iTerm.app" | "vscode")
        );
    if env.contains_key("TMUX") && env.get("MARGARITA_TRUECOLOR").map(String::as_str) != Some("1") {
        return ColorMode::Indexed256;
    }
    if truecolor_hint {
        ColorMode::Rgb
    } else {
        ColorMode::Indexed256
    }
}

thread_local! {
    // Memoised `downsample` results: the frame loop downsamples every
    // cell, and the palette is small, so each distinct colour pays the
    // nearest-index search once per thread.
    static DOWNSAMPLE_CACHE: std::cell::RefCell<std::collections::HashMap<Color, Color>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Maps one colour for the active mode: RGB roles stay as they are in
/// truecolour, become the nearest xterm-256 index in 256 mode (cube vs
/// grey ramp by squared distance), and become `Color::Reset` under
/// `NO_COLOR`. Non-RGB colours (including `Color::Reset`) are untouched
/// except in `Reset` mode, where every colour becomes `Color::Reset`
/// (modifiers are kept by the caller, on the cell).
#[must_use]
pub fn downsample(color: Color) -> Color {
    DOWNSAMPLE_CACHE.with(|cache| {
        if let Some(mapped) = cache.borrow().get(&color) {
            return *mapped;
        }
        let mapped = match color_mode() {
            ColorMode::Rgb => color,
            ColorMode::Reset => Color::Reset,
            ColorMode::Indexed256 => nearest_256(color),
        };
        let mut cache = cache.borrow_mut();
        // Bounded memo: the palette is small, so a cache this large
        // means colours are coming from content; clear rather than
        // grow without limit for the process lifetime.
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(color, mapped);
        mapped
    })
}

/// The nearest xterm-256 index for an RGB colour; other colours pass
/// through unchanged (so the spec's known values hold in tests regardless
/// of the process environment).
#[must_use]
pub fn nearest_256(color: Color) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let mut best_index = 16u8;
    let mut best_distance = u32::MAX;
    let sq = |x: u8, y: u8, z: u8| -> u32 {
        let dr = i32::from(r) - i32::from(x);
        let dg = i32::from(g) - i32::from(y);
        let db = i32::from(b) - i32::from(z);
        (dr * dr + dg * dg + db * db) as u32
    };
    for ri in 0..6u8 {
        for gi in 0..6u8 {
            for bi in 0..6u8 {
                let d = sq(
                    LEVELS[usize::from(ri)],
                    LEVELS[usize::from(gi)],
                    LEVELS[usize::from(bi)],
                );
                if d < best_distance {
                    best_distance = d;
                    best_index = 16 + ri * 36 + gi * 6 + bi;
                }
            }
        }
    }
    for step in 0..24u8 {
        let level = 8 + 10 * step;
        let d = sq(level, level, level);
        if d < best_distance {
            best_distance = d;
            best_index = 232 + step;
        }
    }
    Color::Indexed(best_index)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::detect_color_mode;
    use super::downsample;
    use super::nearest_256;
    use super::Color;
    use super::ColorMode;
    use super::DOWNSAMPLE_CACHE;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn known_colours_map_to_their_xterm_indices() {
        assert_eq!(nearest_256(Color::Rgb(0, 0, 0)), Color::Indexed(16));
        assert_eq!(nearest_256(Color::Rgb(255, 255, 255)), Color::Indexed(231));
        assert_eq!(nearest_256(Color::Rgb(128, 128, 128)), Color::Indexed(244));
        assert_eq!(nearest_256(Color::Reset), Color::Reset);
        assert_eq!(nearest_256(Color::Indexed(59)), Color::Indexed(59));
    }

    #[test]
    fn downsample_memoises_per_colour() {
        let colour = Color::Rgb(12, 34, 56);
        let first = downsample(colour);
        let cached = DOWNSAMPLE_CACHE.with(|cache| cache.borrow().get(&colour).copied());
        assert_eq!(cached, Some(first), "the first call populates the cache");
        let size = DOWNSAMPLE_CACHE.with(|cache| cache.borrow().len());
        assert_eq!(downsample(colour), first);
        assert_eq!(
            DOWNSAMPLE_CACHE.with(|cache| cache.borrow().len()),
            size,
            "the second call is served from the cache"
        );
    }

    #[test]
    fn environment_matrix_follows_the_spec() {
        // NO_COLOR (non-empty) beats every other hint.
        assert_eq!(
            detect_color_mode(&env(&[("NO_COLOR", "1"), ("COLORTERM", "truecolor")])),
            ColorMode::Reset
        );
        assert_eq!(
            detect_color_mode(&env(&[("NO_COLOR", "")])),
            ColorMode::Indexed256
        );
        // Truecolour hints.
        for pairs in [
            vec![("COLORTERM", "truecolor")],
            vec![("COLORTERM", "24bit")],
            vec![("TERM_PROGRAM", "WezTerm")],
            vec![("TERM_PROGRAM", "iTerm.app")],
            vec![("TERM_PROGRAM", "vscode")],
        ] {
            assert_eq!(detect_color_mode(&env(&pairs)), ColorMode::Rgb, "{pairs:?}");
        }
        // WT_SESSION present (even empty) is a hint.
        let mut wt = HashMap::new();
        wt.insert("WT_SESSION".to_owned(), String::new());
        assert_eq!(detect_color_mode(&wt), ColorMode::Rgb);
        // No hints -> 256.
        assert_eq!(detect_color_mode(&env(&[])), ColorMode::Indexed256);
        assert_eq!(
            detect_color_mode(&env(&[("COLORTERM", "yes")])),
            ColorMode::Indexed256
        );
        // tmux clamps to 256 unless MARGARITA_TRUECOLOR=1.
        assert_eq!(
            detect_color_mode(&env(&[("TMUX", "/tmp/tmux"), ("COLORTERM", "truecolor")])),
            ColorMode::Indexed256
        );
        assert_eq!(
            detect_color_mode(&env(&[
                ("TMUX", "/tmp/tmux"),
                ("COLORTERM", "truecolor"),
                ("MARGARITA_TRUECOLOR", "1")
            ])),
            ColorMode::Rgb
        );
        assert_eq!(
            detect_color_mode(&env(&[("TMUX", "/tmp/tmux"), ("MARGARITA_TRUECOLOR", "1")])),
            ColorMode::Indexed256,
            "the opt-in alone is not a truecolour hint"
        );
    }
}

#[cfg(test)]
mod accent_tests {
    use super::{accent, parse_accent, DEFAULT_ACCENT};
    use ratatui::style::Color;

    #[test]
    fn default_accent_is_e4677e() {
        assert_eq!(DEFAULT_ACCENT, Color::Rgb(0xe4, 0x67, 0x7e));
        assert_eq!(accent(), DEFAULT_ACCENT, "unconfigured process");
    }

    #[test]
    fn configured_accent_parses() {
        assert_eq!(parse_accent("#00FF7f"), Some(Color::Rgb(0x00, 0xff, 0x7f)));
        assert_eq!(parse_accent("#e4677e"), Some(DEFAULT_ACCENT));
    }

    #[test]
    fn invalid_accent_is_rejected() {
        for bad in [
            "E4677E",
            "#E4677",
            "#E4677EFF",
            "#GG0000",
            "orange",
            "",
            "#e4677e;",
        ] {
            assert_eq!(parse_accent(bad), None, "{bad:?}");
        }
    }
}
