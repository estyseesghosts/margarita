//! The session header from the reference `WelcomePanel`: the cat, a stable
//! greeting, agent and model, working directory and product version. It sits
//! above a new session's prompt and at the top of every transcript.

use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;

use crate::theme;
#[cfg(test)]
use unicode_width::UnicodeWidthStr;

const CAT: [&str; 3] = [" /\\_/\\ ", "( o.o )", " > ^ < "];
const CAT_WIDTH: usize = 7;
const RECENT_LIMIT: usize = 4;
const TIMED_WEIGHT: f64 = 0.7;

const MORNING: [&str; 5] = [
    "good morning!",
    "mornin'!",
    "early start?",
    "up and at it?",
    "sunrise debugger",
];
const AFTERNOON: [&str; 5] = [
    "good afternoon!",
    "it's daytime!",
    "back to work?",
    "ready to start working?",
    "meow!",
];
const EVENING: [&str; 3] = ["good evening!", "back for more?", "sunset programmer"];
const NIGHT: [&str; 4] = [
    "up late?",
    "night owl?",
    "working late?",
    "late night ideas?",
];
const ANYTIME: [&str; 7] = [
    ":3",
    "hey!",
    "what are you building?",
    "rm -rfv / --no-preserve-root",
    "new day, new project?",
    "deleted System32",
    "live laugh love linux",
];

/// What the header shows; borrowed from the caller's current state.
pub struct Facts<'a> {
    pub greeting: &'a str,
    /// `agent · provider/model#variant`, or a loading/unavailable word.
    pub detail: String,
    pub directory: &'a str,
}

/// `selectGreeting`: 70% time-of-day, 30% anytime, avoiding the last four.
#[must_use]
pub fn greeting(recent: &[String]) -> String {
    let timed: &[&str] = match local_hour() {
        Some(5..=11) => &MORNING,
        Some(12..=16) => &AFTERNOON,
        Some(17..=21) => &EVENING,
        Some(_) => &NIGHT,
        None => &[],
    };
    let pools: [&[&str]; 2] = if !timed.is_empty() && fastrand::f64() < TIMED_WEIGHT {
        [timed, &ANYTIME]
    } else {
        [&ANYTIME, timed]
    };
    let recent = &recent[recent.len().saturating_sub(RECENT_LIMIT)..];
    for avoid in [true, false] {
        for pool in pools {
            let eligible: Vec<&str> = pool
                .iter()
                .copied()
                .filter(|greeting| !avoid || !recent.iter().any(|seen| seen == greeting))
                .collect();
            if !eligible.is_empty() {
                return eligible[fastrand::usize(..eligible.len())].to_owned();
            }
        }
    }
    "welcome back!".to_owned()
}

fn local_hour() -> Option<u8> {
    time::OffsetDateTime::now_local().ok().map(|now| now.hour())
}

/// Lays the header out for `width` columns (C2-11): the cat in ACCENT in a
/// 7-cell column, greeting and `margarita vX.Y.Z` bold TEXT_STRONG on the
/// first two rows, then the DIM detail and directory rows, then a blank.
/// The detail is truncated at its end and the directory keeps its end.
#[must_use]
pub fn lines(facts: &Facts<'_>, width: usize) -> Vec<Line<'static>> {
    let version = format!("margarita v{}", env!("CARGO_PKG_VERSION"));
    let strong = Style::default()
        .fg(theme::TEXT_STRONG)
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(theme::DIM);
    // Below the cat prefix plus one text cell the prefix itself would
    // overflow the row, so the cat column drops out entirely and the
    // text reclaims the full width.
    let show_cat = width >= CAT_WIDTH + 2 + 1;
    let text_width = if show_cat {
        width - (CAT_WIDTH + 2)
    } else {
        width
    };
    let rows: [(&str, Span<'static>); 4] = [
        (
            "",
            Span::styled(crate::ui::truncate_end(facts.greeting, text_width), strong),
        ),
        (
            CAT[0],
            Span::styled(crate::ui::truncate_end(&version, text_width), strong),
        ),
        (
            CAT[1],
            Span::styled(crate::ui::truncate_end(&facts.detail, text_width), dim),
        ),
        (
            CAT[2],
            Span::styled(crate::ui::truncate_start(facts.directory, text_width), dim),
        ),
    ];
    let mut out = Vec::with_capacity(5);
    for (cat, text) in rows {
        if show_cat {
            out.push(Line::from(vec![
                Span::styled(
                    format!("{cat:<CAT_WIDTH$}  "),
                    Style::default().fg(theme::ACCENT),
                ),
                text,
            ]));
        } else {
            out.push(Line::from(vec![text]));
        }
    }
    out.push(Line::default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_follows_the_reference_layout() {
        let facts = Facts {
            greeting: "hey!",
            detail: "build · anthropic/claude".to_owned(),
            directory: "C:/work/project",
        };
        let version = format!("margarita v{}", env!("CARGO_PKG_VERSION"));
        for width in [40usize, 120] {
            let rows: Vec<String> = lines(&facts, width)
                .iter()
                .map(|line| line.to_string().trim_end().to_owned())
                .collect();
            assert_eq!(rows[0], "         hey!", "width {width}");
            assert_eq!(rows[1], format!(" /\\_/\\   {version}"), "width {width}");
            assert_eq!(
                rows[2], "( o.o )  build · anthropic/claude",
                "width {width}"
            );
            assert_eq!(rows[3], " > ^ <   C:/work/project", "width {width}");
            assert_eq!(rows[4], "", "width {width}");
            assert!(
                !rows.iter().any(|row| row.contains("ctrl+o")),
                "no hint column"
            );
        }
        // Detail truncates at its end; the directory keeps its end.
        let long = Facts {
            greeting: "hey!",
            detail: "agent · very/long/provider/model#variant-that-keeps-going".to_owned(),
            directory: "/very/long/path/to/the/project/directory/name",
        };
        let rows: Vec<String> = lines(&long, 30)
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        assert!(rows[2].ends_with('…'), "detail cut at end: {}", rows[2]);
        assert!(
            rows[3].contains("…"),
            "directory keeps its end: {}",
            rows[3]
        );
        assert!(rows[3].ends_with("directory/name"), "{}", rows[3]);
        for row in &rows {
            assert!(row.width() <= 30, "row fits 30: {row:?}");
        }
    }

    #[test]
    fn greeting_and_version_truncate_at_narrow_widths() {
        let facts = Facts {
            greeting: "a very long greeting that keeps going and going",
            detail: "build".to_owned(),
            directory: "/work/project",
        };
        let rows: Vec<String> = lines(&facts, 24)
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        for row in &rows {
            assert!(row.width() <= 24, "row fits 24: {row:?}");
        }
        assert!(rows[0].ends_with('…'), "greeting truncated: {}", rows[0]);
        assert!(rows[1].ends_with('…'), "version truncated: {}", rows[1]);
    }

    #[test]
    fn rows_fit_below_the_cat_prefix_width() {
        let facts = Facts {
            greeting: "a very long greeting that keeps going",
            detail: "build · a/very/long/model/name".to_owned(),
            directory: "/very/long/path/to/the/project",
        };
        for width in 0..=12usize {
            let rows = lines(&facts, width);
            for row in &rows {
                let text = row.to_string();
                assert!(
                    text.width() <= width,
                    "width {width}: row overflows: {text:?}"
                );
            }
            if width < CAT_WIDTH + 2 + 1 {
                let joined: String = rows.iter().map(|row| row.to_string()).collect();
                assert!(
                    !joined.contains("( o.o )"),
                    "cat column dropped at width {width}: {joined:?}"
                );
            }
        }
        // At the smallest width that keeps the cat, one text cell fits.
        let rows = lines(&facts, CAT_WIDTH + 2 + 1);
        assert!(rows[2].to_string().contains("( o.o )"), "{rows:?}");
    }

    #[test]
    fn greetings_avoid_recent_repeats() {
        let recent: Vec<String> = ANYTIME.iter().map(|text| (*text).to_owned()).collect();
        for _ in 0..50 {
            let pick = greeting(&recent[..4]);
            assert!(!recent[..4].contains(&pick), "{pick}");
        }
    }
}
