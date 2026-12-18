//! Pure throbber model ported from the reference client.
//!
//! `src/domain/throbber.ts`, `src/i18n/en_us/throbber.ts`,
//! `src/domain/variations.ts` and `docs/21-throbber.md` define one inline
//! indicator per live turn: a four-frame orbit, a slowly rotating verb, dim
//! metadata and a shimmer across the verb's graphemes. Everything here is
//! derived from `(facts, now, width)`; nothing paints, allocates a timer, or
//! guesses a figure the server did not report.

use std::time::SystemTime;

use std::time::UNIX_EPOCH;

use unicode_segmentation::UnicodeSegmentation;

/// Current wall clock in epoch milliseconds, used only to derive frames from
/// facts; no timer or mutable clock state lives in this module.
///
/// With the `test-clock` feature the harness can pin the value through
/// `set_now_ms`, so a golden snapshot never depends on when it ran.
#[must_use]
pub fn now_ms() -> u128 {
    #[cfg(feature = "test-clock")]
    {
        let pinned = NOW_MS.load(std::sync::atomic::Ordering::Relaxed);
        if pinned != NO_PIN {
            return u128::from(pinned);
        }
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

/// Sentinel meaning "read the real clock".
#[cfg(feature = "test-clock")]
const NO_PIN: u64 = u64::MAX;

/// Pinned clock value in epoch milliseconds, or [`NO_PIN`].
#[cfg(feature = "test-clock")]
static NOW_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NO_PIN);

/// Pins [`now_ms`] to `now`, or restores the real clock with `None`.
///
/// Only available with the `test-clock` feature, which no production
/// build enables.
#[cfg(feature = "test-clock")]
pub fn set_now_ms(now: Option<u128>) {
    let value = now
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(NO_PIN);
    NOW_MS.store(value, std::sync::atomic::Ordering::Relaxed);
}

/// `orbitFrames` in `src/domain/throbber.ts`.
const ORBIT_FRAMES: [&str; 4] = ["◜", "◝", "◞", "◟"];
/// `asciiFrames` in the same file.
const ASCII_FRAMES: [&str; 4] = ["-", "\\", "|", "/"];
const FRAME_INTERVAL_MS: u128 = 150;
const SHIMMER_PERIOD_MS: u128 = 1800;
/// `variationPeriodMs` in `src/domain/variations.ts`.
const VERB_PERIOD_MS: u128 = 180_000;
const FALLBACK_VERB: &str = "thinking";

/// Lifecycle of the one indicator attached to a turn. The terminal mounts the
/// indicator only while the server reports work; frozen phases paint the done
/// line that replaces it when the turn ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Running,
    Completed,
    Interrupted,
    Failed,
}

/// Real activity state, never inferred from the wording of an error or output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activity {
    Read,
    Search,
    Edit,
    Shell,
    Code,
    Web,
    Delegate,
    Other,
}

impl Activity {
    /// Equivalent wordings for one state only, from `throbberEnUs.activity`.
    /// The first wording is the canonical, most literal description.
    #[must_use]
    pub fn verbs(self) -> &'static [&'static str] {
        match self {
            Self::Read => &[
                "reading",
                "parsing",
                "absorbing",
                "perusing",
                "scanning",
                "looking through",
            ],
            Self::Search => &[
                "searching",
                "hunting",
                "digging",
                "rummaging",
                "looking for",
            ],
            Self::Edit => &[
                "vim-ing",
                "editing",
                "patching",
                "tweaking",
                "zedding",
                "emacs-ing",
                "nanoing",
            ],
            Self::Shell => &["running", "executing", "shelling", "crunching"],
            Self::Code => &["scripting", "computing", "evaluating"],
            Self::Web => &["internetting", "fetching", "browsing"],
            Self::Delegate => &["delegating", "dispatching", "handing off"],
            Self::Other => &["producing", "working", "figuring"],
        }
    }
}

/// `throbberEnUs.decorativeVerbs`, kept verbatim so a turn with no reported
/// tool category still has the original personality.
const DECORATIVE_VERBS: [&str; 19] = [
    "thinking",
    "combobulating",
    "composing",
    "ideating",
    "dashing",
    "snooping",
    "tinkering",
    "wondering",
    "sketching",
    "shivering",
    "crawling",
    "jorkin' it",
    "pawing",
    "meowing",
    "purring",
    "loafing",
    "rolling",
    "smoking",
    "chasing",
];

/// Which colour the indicator paints in. `Accent` is the normal turn. A server
/// error paints `Error` (red) and a compaction paints `Compaction` (blue); each
/// replaces the accent shimmer with one solid colour.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Tone {
    #[default]
    Accent,
    Error,
    Compaction,
}

impl Tone {
    /// The solid colour this tone paints, or `None` for the accent shimmer.
    /// Compaction uses the theme's goal blue: the theme has no other blue.
    #[must_use]
    pub fn solid(self) -> Option<ratatui::style::Color> {
        match self {
            Self::Accent => None,
            Self::Error => Some(crate::theme::ERROR),
            Self::Compaction => Some(crate::theme::GOAL),
        }
    }
}

/// What the indicator needs; every figure is supplied by the caller.
#[derive(Clone, Debug)]
pub struct Facts {
    pub phase: Phase,
    /// Start of the observed turn, in epoch milliseconds; also the verb seed.
    pub started_at_ms: u128,
    /// Formatted completion time, only when the source supplied one.
    pub completed_label: Option<String>,
    /// Reported output tokens only. `None` when the server has not reported
    /// usage for this turn; never inferred from prose length.
    pub output_tokens: Option<u64>,
    /// The newest real tool category, when the server reported one.
    pub activity: Option<Activity>,
    /// Stable per-turn seed for slow verb rotation.
    pub seed: u64,
    pub reduced_motion: bool,
    pub ascii: bool,
    /// Explicit label override (C3-04 waiting line); when set, it replaces
    /// the rotating verb. `…` is appended by the caller text itself if wanted.
    pub label_override: Option<String>,
    /// Colour family; `Accent` unless a server error or compaction owns the row.
    pub tone: Tone,
    /// Stall weight in thousandths (0..=1000): 0 while progress is fresh,
    /// rising to full as the glyph and verb fade toward ERROR.
    pub stall: u64,
}

/// Resolved text and animation weights for one painted row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Line {
    pub glyph: &'static str,
    pub label: String,
    pub meta: String,
    /// Whether the label is presently animated. A reduced-motion turn keeps
    /// its glyph and text but the caller paints both dim and static.
    pub animated: bool,
    /// One weight per grapheme of `label`, in thousandths of full intensity.
    pub shimmer: Vec<u64>,
}

/// Which glyph set the throbber orbit uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyphs {
    Ascii,
    Unicode,
}

/// `frameAt`: `Math.max(0, elapsed) / 150 % frames.len()`.
#[must_use]
pub fn frame_at(elapsed_ms: u128, ascii: Glyphs) -> &'static str {
    let ascii = ascii == Glyphs::Ascii;
    let frames = if ascii { ASCII_FRAMES } else { ORBIT_FRAMES };
    let index = (elapsed_ms / FRAME_INTERVAL_MS) as usize % frames.len();
    frames[index]
}

/// `formatElapsed`: `42s`, `3m 12s`, `1h 4m`.
#[must_use]
pub fn format_elapsed(ms: u128) -> String {
    let total = ms / 1000;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

/// `compactTokens`: one decimal for thousands, millions and billions.
#[must_use]
pub fn compact_tokens(count: u64) -> String {
    if count < 1000 {
        return count.to_string();
    }
    if count < 1_000_000 {
        let thousands = count as f64 / 1000.0;
        // 999.95k rounds to 1000.0k at one decimal; promote to 1M
        // instead of showing the meaningless 1000k.
        if format!("{thousands:.1}") == "1000.0" {
            return "1M".to_owned();
        }
        return format!("{}k", trim_zero(thousands));
    }
    if count < 1_000_000_000 {
        let millions = count as f64 / 1_000_000.0;
        // Same rounding boundary as the k branch: 999.95M and up
        // rounds to 1000.0M at one decimal; promote to billions.
        if format!("{millions:.1}") == "1000.0" {
            return "1B".to_owned();
        }
        return format!("{}M", trim_zero(millions));
    }
    let billions = count as f64 / 1_000_000_000.0;
    if format!("{billions:.1}") == "1000.0" {
        return "1T".to_owned();
    }
    format!("{}B", trim_zero(billions))
}

fn trim_zero(value: f64) -> String {
    let rendered = format!("{value:.1}");
    rendered.strip_suffix(".0").unwrap_or(&rendered).to_owned()
}

/// `shimmerWeights`. The highlight head starts three characters before the
/// first grapheme and travels past the last over one 1.8-second period.
#[must_use]
pub fn shimmer_weights(length: usize, now_ms: u128) -> Vec<u64> {
    if length == 0 {
        return Vec::new();
    }
    let span = (length + 6) as f64;
    let head = (now_ms % SHIMMER_PERIOD_MS) as f64 / SHIMMER_PERIOD_MS as f64 * span - 3.0;
    (0..length)
        .map(|index| {
            let intensity = 1.0 - ((index as f64) - head).abs() / 3.0;
            (intensity.max(0.0) * 1000.0).round() as u64
        })
        .collect()
}

/// `resolveVariation`: one wording per three-minute period, spread by seed.
fn resolve_variation<'a>(pool: &'a [&'a str], now_ms: u128, seed: u64) -> Option<&'a str> {
    if pool.is_empty() {
        return None;
    }
    let step = (now_ms / VERB_PERIOD_MS) as u64;
    let index = seed.wrapping_add(step) as usize % pool.len();
    pool.get(index).copied()
}

/// `verbAt` plus the state-pool override from `describeThrobber`.
fn label_text(facts: &Facts, now_ms: u128, elapsed_ms: u128) -> String {
    if let Some(label) = &facts.label_override {
        return label.clone();
    }
    let wording = match facts.activity {
        Some(category) => resolve_variation(category.verbs(), now_ms, facts.seed),
        None => resolve_variation(
            &DECORATIVE_VERBS,
            elapsed_ms,
            facts.seed ^ (facts.started_at_ms as u64),
        ),
    };
    let wording = wording.unwrap_or(FALLBACK_VERB);
    // Capitalise the first grapheme (C2-07); the word lists stay lowercase.
    let mut graphemes = wording.graphemes(true);
    let first = graphemes.next().unwrap_or_default();
    let mut label = first.to_uppercase();
    label.push_str(graphemes.as_str());
    label.push('…');
    label
}

/// Whether the stall shimmer is suppressed for reduced motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallMotion {
    Reduced,
    Animated,
}

/// Stall weight in thousandths for a gap since the last server progress:
/// 0 for the first 3 s, then linear to 1000 over the next 2 s. Reduced
/// motion jumps straight to full at 3 s.
#[must_use]
pub fn stall_weight(since_ms: u128, reduced_motion: StallMotion) -> u64 {
    let reduced_motion = reduced_motion == StallMotion::Reduced;
    if since_ms <= 3_000 {
        return 0;
    }
    if reduced_motion {
        return 1000;
    }
    ((since_ms - 3_000) * 1000 / 2_000).min(1000) as u64
}

/// Time-based smoothing: the classic 10%-per-step approach, but the
/// step count scales with `elapsed_ms` at a
/// 150 ms frame cadence, so the fade runs at the same speed however
/// often frames actually paint. Zero elapsed never moves the weight.
#[must_use]
pub fn smooth_stall_elapsed(previous: u64, target: u64, elapsed_ms: u128) -> u64 {
    if elapsed_ms == 0 || previous == target {
        return previous.clamp(0, 1000);
    }
    let steps = elapsed_ms as f64 / 150.0;
    let fraction = 1.0 - 0.9_f64.powf(steps);
    let delta = (target as f64 - previous as f64) * fraction;
    let moved = (previous as f64 + delta).round();
    (moved as i64).clamp(0, 1000) as u64
}

/// Local 12-hour clock, e.g. `2:40 PM` (the `[hour repr:12 padding:none]:
/// [minute] [period]` description, spelled out so no extra `time` features
/// are needed).
fn done_clock(now: time::OffsetDateTime) -> String {
    let hour24 = now.hour();
    let (hour12, period) = if hour24 == 0 {
        (12, "AM")
    } else if hour24 < 12 {
        (hour24, "AM")
    } else if hour24 == 12 {
        (12, "PM")
    } else {
        (hour24 - 12, "PM")
    };
    format!("{hour12}:{:02} {period}", now.minute())
}

/// The done-line label for a finished turn: `Done in {elapsed} · {clock}`
/// with the local time as `2:40 PM`, or the interrupted/failed wording.
#[must_use]
pub fn done_label(phase: Phase, elapsed_ms: u128, now: Option<time::OffsetDateTime>) -> String {
    let elapsed = format_elapsed(elapsed_ms);
    match phase {
        Phase::Interrupted => format!("Interrupted after {elapsed}"),
        Phase::Failed => format!("Failed after {elapsed}"),
        _ => match now {
            Some(now) => format!("Done in {elapsed} · {}", done_clock(now)),
            None => format!("Done in {elapsed}"),
        },
    }
}

/// `fit`: drop metadata first, then leave only the glyph when even that will
/// not fit. Widths are display cells, not UTF-8 bytes.
fn fit(label: &str, meta: &str, width: usize, shorter: &str) -> String {
    let label_width = unicode_width::UnicodeWidthStr::width(label);
    let meta_width = unicode_width::UnicodeWidthStr::width(meta);
    if 2 + label_width + 1 + meta_width <= width {
        return meta.to_owned();
    }
    let shorter_width = unicode_width::UnicodeWidthStr::width(shorter);
    if 2 + label_width + 1 + shorter_width <= width {
        return shorter.to_owned();
    }
    String::new()
}

/// Resolves the reference text for one row. `now_ms` is supplied by the caller
/// so the same facts and clock always produce the same row.
#[must_use]
pub fn describe(facts: &Facts, now_ms: u128, width: usize) -> Line {
    let tokens = facts
        .output_tokens
        .map(|count| format!("↓ {} tokens", compact_tokens(count)));
    match facts.phase {
        Phase::Running => {
            let elapsed_ms = now_ms.saturating_sub(facts.started_at_ms);
            let glyph = if !facts.reduced_motion {
                frame_at(
                    elapsed_ms,
                    if facts.ascii {
                        Glyphs::Ascii
                    } else {
                        Glyphs::Unicode
                    },
                )
            } else if facts.ascii {
                "*"
            } else {
                "◜"
            };
            let mut label = label_text(facts, now_ms, elapsed_ms);
            let elapsed = format_elapsed(elapsed_ms);
            let parts = match &tokens {
                Some(tokens) => format!("{elapsed} · {tokens}"),
                None => elapsed.clone(),
            };
            let meta = fit(
                &label,
                &format!("({parts})"),
                width,
                &format!("({elapsed})"),
            );
            // The reference drops metadata first. A terminal must also never
            // overflow its row, so drop the verb next and keep the glyph.
            if 2 + unicode_width::UnicodeWidthStr::width(label.as_str()) > width {
                label.clear();
            }
            let shimmer = if facts.reduced_motion {
                Vec::new()
            } else {
                shimmer_weights(label.graphemes(true).count(), now_ms)
            };
            Line {
                glyph,
                label,
                meta,
                animated: true,
                shimmer,
            }
        }
        _ => {
            let status = match facts.phase {
                Phase::Completed => facts
                    .completed_label
                    .clone()
                    .unwrap_or_else(|| "done".to_owned()),
                Phase::Interrupted => "interrupted - what should we do next?".to_owned(),
                Phase::Failed => "failed!".to_owned(),
                Phase::Running => unreachable!("handled above"),
            };
            let full = match &tokens {
                Some(tokens) => format!("{status} · {tokens}"),
                None => status.clone(),
            };
            Line {
                glyph: "◌",
                label: String::new(),
                meta: fit("", &full, width, &status),
                animated: false,
                shimmer: Vec::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use unicode_segmentation::UnicodeSegmentation;

    use super::compact_tokens;
    use super::describe;
    use super::format_elapsed;
    use super::frame_at;
    use super::shimmer_weights;
    use super::Activity;
    use super::Facts;
    use super::Phase;

    const NOW: u128 = 13 * 60_000 + 3_000;

    fn running() -> Facts {
        Facts {
            phase: Phase::Running,
            started_at_ms: 0,
            completed_label: None,
            output_tokens: None,
            activity: Some(Activity::Shell),
            seed: 3,
            reduced_motion: false,
            ascii: false,
            label_override: None,
            tone: super::Tone::Accent,
            stall: 0,
        }
    }

    #[test]
    fn orbit_frames_and_ascii_fallback_follow_the_reference() {
        assert_eq!(frame_at(0, super::Glyphs::Unicode), "◜");
        assert_eq!(frame_at(150, super::Glyphs::Unicode), "◝");
        assert_eq!(frame_at(300, super::Glyphs::Unicode), "◞");
        assert_eq!(frame_at(450, super::Glyphs::Unicode), "◟");
        assert_eq!(frame_at(600, super::Glyphs::Unicode), "◜");
        assert_eq!(frame_at(150, super::Glyphs::Ascii), "\\");
    }

    #[test]
    fn elapsed_tokens_and_wording_follow_the_reference() {
        assert_eq!(format_elapsed(42_000), "42s");
        assert_eq!(format_elapsed(3 * 60_000 + 12_000), "3m 12s");
        assert_eq!(format_elapsed(3_600_000 + 4 * 60_000), "1h 4m");
        assert_eq!(compact_tokens(950), "950");
        assert_eq!(compact_tokens(63_600), "63.6k");
        assert_eq!(compact_tokens(1_200_000), "1.2M");
        assert_eq!(compact_tokens(999_949), "999.9k");
        assert_eq!(
            compact_tokens(999_950),
            "1M",
            "rounded-up thousands promote to millions"
        );
        assert_eq!(compact_tokens(999_999), "1M");
        assert_eq!(compact_tokens(999_949_999), "999.9M");
        assert_eq!(
            compact_tokens(999_950_000),
            "1B",
            "rounded-up millions promote to billions"
        );
        assert_eq!(compact_tokens(999_999_999), "1B");
        assert_eq!(compact_tokens(1_200_000_000), "1.2B");

        let first = describe(&running(), NOW, 80);
        let second = describe(&running(), NOW, 80);
        assert_eq!(
            first, second,
            "same facts and clock must produce the same row"
        );
        // C2-07: the verb is capitalised; the pool stays lowercase.
        let wording = first.label.trim_end_matches('…');
        assert!(
            Activity::Shell
                .verbs()
                .iter()
                .any(|verb| verb.eq_ignore_ascii_case(wording)),
            "capitalised wording {wording:?} must come from the pool"
        );
        assert!(wording.chars().next().is_some_and(|c| c.is_uppercase()));
        assert!(first.meta.contains("13m 3s"), "meta: {}", first.meta);
        assert_eq!(first.shimmer.len(), first.label.graphemes(true).count());
        assert!(first.animated);

        let mut with_tokens = running();
        with_tokens.output_tokens = Some(63_600);
        let line = describe(&with_tokens, NOW, 80);
        assert!(line.meta.contains("↓ 63.6k tokens"), "meta: {}", line.meta);
    }

    #[test]
    fn decorative_verb_uses_the_full_reference_pool() {
        let mut facts = running();
        facts.activity = None;
        facts.seed = 0;
        let label = describe(&facts, NOW, 80).label;
        let wording = label.trim_end_matches('…');
        assert!(
            super::DECORATIVE_VERBS
                .iter()
                .any(|verb| verb.eq_ignore_ascii_case(wording)),
            "`{wording}` is not in the reference verb pool"
        );
    }

    #[test]
    fn reduced_motion_and_narrow_widths_degrade_without_losing_the_glyph() {
        let mut facts = running();
        facts.reduced_motion = true;
        let reduced = describe(&facts, NOW, 40);
        assert_eq!(reduced.glyph, "◜");
        assert!(reduced.shimmer.is_empty(), "no shimmer when motion is off");
        let narrow = describe(&facts, NOW, 3);
        assert!(!narrow.glyph.is_empty(), "the glyph survives every width");
        assert!(
            narrow.label.is_empty(),
            "the label is dropped before the glyph"
        );
        assert!(narrow.meta.is_empty(), "metadata is dropped first");
    }

    #[test]
    fn finished_phases_freeze_the_indicator() {
        for (phase, word) in [
            (Phase::Completed, "done"),
            (Phase::Interrupted, "interrupted - what should we do next?"),
            (Phase::Failed, "failed!"),
        ] {
            let mut facts = running();
            facts.phase = phase;
            let line = describe(&facts, NOW, 60);
            assert_eq!(line.glyph, "◌");
            assert!(line.label.is_empty(), "no animated verb after the turn");
            assert!(line.meta.contains(word), "phase {phase:?}: {}", line.meta);
            assert!(line.shimmer.is_empty());
            assert!(!line.animated);
        }
    }

    #[test]
    fn shimmer_head_travels_from_before_the_first_grapheme() {
        let weights = shimmer_weights(8, 0);
        assert_eq!(weights.len(), 8);
        assert_eq!(weights[0], 0, "the head starts three cells before index 0");
        assert!(weights.iter().all(|weight| *weight <= 1000));
        assert!(shimmer_weights(0, 900).is_empty());
    }
    #[test]
    fn stall_weights_follow_the_three_second_rule() {
        assert_eq!(super::stall_weight(2_000, super::StallMotion::Animated), 0);
        assert_eq!(super::stall_weight(3_000, super::StallMotion::Animated), 0);
        assert_eq!(
            super::stall_weight(4_000, super::StallMotion::Animated),
            500
        );
        assert_eq!(
            super::stall_weight(5_000, super::StallMotion::Animated),
            1000
        );
        assert_eq!(
            super::stall_weight(6_000, super::StallMotion::Animated),
            1000
        );
        assert_eq!(
            super::stall_weight(4_000, super::StallMotion::Reduced),
            1000,
            "reduced motion jumps"
        );
        assert_eq!(super::smooth_stall_elapsed(0, 1000, 150), 100);
        assert_eq!(super::smooth_stall_elapsed(1000, 0, 150), 900);
    }

    #[test]
    fn stall_smoothing_scales_with_elapsed_time() {
        // Zero elapsed never moves the weight, however large the target.
        assert_eq!(super::smooth_stall_elapsed(0, 1000, 0), 0);
        assert_eq!(super::smooth_stall_elapsed(1000, 0, 0), 1000);
        // One 150 ms frame matches the per-frame step (within rounding).
        let stepped = super::smooth_stall_elapsed(0, 1000, 150);
        assert!((100..=101).contains(&stepped), "one frame: {stepped}");
        // Ten frames of elapsed time move most of the way in one step,
        // and long gaps land on the target instead of crawling.
        let ten = super::smooth_stall_elapsed(0, 1000, 1500);
        assert!((600..=700).contains(&ten), "ten frames: {ten}");
        assert_eq!(super::smooth_stall_elapsed(0, 1000, 60_000), 1000);
        assert_eq!(super::smooth_stall_elapsed(1000, 0, 60_000), 0);
        // Splitting the same elapsed time into steps converges too.
        let mut value = 0;
        for _ in 0..10 {
            value = super::smooth_stall_elapsed(value, 1000, 150);
        }
        assert!((600..=700).contains(&value), "stepped value: {value}");
    }

    #[test]
    fn tokens_present_and_absent() {
        let mut facts = running();
        facts.output_tokens = None;
        assert!(
            !describe(&facts, NOW, 80).meta.contains("tokens"),
            "unknown shows nothing"
        );
        facts.output_tokens = Some(950);
        assert!(describe(&facts, NOW, 80).meta.contains("↓ 950 tokens"));
    }

    #[test]
    fn done_label_formats() {
        let dt = time::OffsetDateTime::from_unix_timestamp(0).expect("epoch");
        // 2026-01-01 14:40 UTC via unix timestamp arithmetic is fragile across
        // offsets; assert the shapes instead of a wall-clock value.
        let done = super::done_label(Phase::Completed, 65_000, Some(dt));
        assert_eq!(
            super::done_label(Phase::Completed, 65_000, None),
            "Done in 1m 5s"
        );
        assert!(done.starts_with("Done in 1m 5s · "), "{done}");
        assert!(done.contains("AM") || done.contains("PM"), "{done}");
        assert_eq!(
            super::done_label(Phase::Interrupted, 65_000, Some(dt)),
            "Interrupted after 1m 5s"
        );
        assert_eq!(
            super::done_label(Phase::Failed, 65_000, Some(dt)),
            "Failed after 1m 5s"
        );
    }
}

#[cfg(test)]
mod tone_tests {
    use super::Tone;

    #[test]
    fn only_error_and_compaction_replace_the_accent() {
        assert_eq!(Tone::Accent.solid(), None);
        assert_eq!(Tone::Error.solid(), Some(crate::theme::ERROR));
        assert_eq!(Tone::Compaction.solid(), Some(crate::theme::GOAL));
        assert_eq!(Tone::default(), Tone::Accent);
    }
}
