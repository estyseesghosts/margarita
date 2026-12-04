//! The session header from the reference `WelcomePanel`: the cat, a stable
//! greeting, agent and model, working directory and product version. It sits
//! above a new session's prompt and at the top of every transcript.

use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::theme;

const CAT: [&str; 3] = [" /\\_/\\ ", "( o.o )", " > ^ < "];
const CAT_WIDTH: usize = 7;
const HINT_WIDTH: usize = 34;
const HINTS: [&str; 3] = [
    "← overview",
    "alt+p model",
    "ctrl+o full transcript · f1 binds",
];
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

/// Lays the header out for `width` columns: cat, then text one row lower,
/// then hints only when everything fits unsqueezed. Ends with a blank row.
#[must_use]
pub fn lines(facts: &Facts<'_>, width: usize) -> Vec<Line<'static>> {
    let version = format!("margarita v{}", env!("CARGO_PKG_VERSION"));
    let text_width = facts.detail.width().max(facts.directory.width()).max(16);
    let wide = width >= CAT_WIDTH + 2 + text_width + 2 + HINT_WIDTH;
    let dim = Style::default().fg(theme::DIM);
    let text: [Span<'static>; 4] = [
        Span::styled(
            facts.greeting.to_owned(),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(facts.detail.clone(), dim),
        Span::styled(facts.directory.to_owned(), dim),
        Span::styled(version, dim),
    ];
    let mut out = Vec::with_capacity(5);
    for (row, text) in text.into_iter().enumerate() {
        let cat = row
            .checked_sub(1)
            .and_then(|index| CAT.get(index))
            .copied()
            .unwrap_or("");
        let mut spans = vec![
            Span::styled(
                format!("{cat:<CAT_WIDTH$}  "),
                Style::default().fg(theme::ACCENT),
            ),
            text.clone(),
        ];
        if wide {
            if let Some(hint) = row.checked_sub(1).and_then(|index| HINTS.get(index)) {
                let pad = text_width.saturating_sub(text.content.width()) + 2;
                spans.push(Span::raw(" ".repeat(pad)));
                spans.push(Span::styled(*hint, dim));
            }
        }
        out.push(Line::from(spans));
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
        let narrow: Vec<String> = lines(&facts, 40)
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        assert_eq!(narrow[0], "         hey!");
        assert_eq!(narrow[1], " /\\_/\\   build · anthropic/claude");
        assert_eq!(narrow[2], "( o.o )  C:/work/project");
        assert!(narrow[3].starts_with(" > ^ <   margarita v"));
        assert_eq!(narrow[4], "");
        let wide = lines(&facts, 120);
        assert!(wide[1].to_string().ends_with("← overview"));
        assert!(wide[3]
            .to_string()
            .ends_with("ctrl+o full transcript · f1 binds"));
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
