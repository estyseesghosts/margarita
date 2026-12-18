//! The reference `goalBadge` for the native `opencode.goal` plugin state.

use harness_api::GoalState;
use harness_api::GoalStatus;
use harness_api::NativeGoalAction;
use harness_api::NativeGoalStatus;
use runtime::NativeGoalState;

/// One parsed `/goal` invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GoalCommand {
    /// `/goal` alone: show the current state, change nothing.
    Show,
    /// An explicit user-selected native change.
    Change(NativeGoalAction),
}

/// Parses `/goal [pause|resume|clear|objective]`.
///
/// `None` means the text is not a `/goal` invocation at all. `Some(Err(..))`
/// means it is one this client refuses before dispatching anything.
#[must_use]
pub(crate) fn parse_command(text: &str) -> Option<Result<GoalCommand, String>> {
    let rest = text.trim_start().strip_prefix("/goal")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    if rest.is_empty() {
        return Some(Ok(GoalCommand::Show));
    }
    if rest.eq_ignore_ascii_case("pause") {
        return Some(Ok(GoalCommand::Change(NativeGoalAction::Pause)));
    }
    if rest.eq_ignore_ascii_case("resume") {
        return Some(Ok(GoalCommand::Change(NativeGoalAction::Resume)));
    }
    if rest.eq_ignore_ascii_case("clear") {
        return Some(Ok(GoalCommand::Change(NativeGoalAction::Clear)));
    }
    if rest.split_whitespace().next().is_some_and(|verb| {
        ["pause", "resume", "clear"]
            .iter()
            .any(|v| verb.eq_ignore_ascii_case(v))
    }) {
        return Some(Err(
            "/goal accepts only the whole objective, pause, resume or clear".to_owned(),
        ));
    }
    Some(Ok(GoalCommand::Change(NativeGoalAction::Set {
        objective: rest.to_owned(),
        token_budget: None,
    })))
}

/// One line describing the current native goal, for `/goal` and status.
#[must_use]
pub(crate) fn status_text(state: &NativeGoalState) -> String {
    match state {
        NativeGoalState::Unknown => "Goal state unknown".to_owned(),
        NativeGoalState::Loading => "Loading goal…".to_owned(),
        NativeGoalState::None => "No goal is set.".to_owned(),
        NativeGoalState::Verified(goal) => format!(
            "Goal {}: {} ({}/{})",
            status_word(goal.status),
            goal.objective,
            goal.rounds,
            goal.max_rounds
        ),
        NativeGoalState::VerifiedTokenGoal(goal) => native_goal_text(goal),
        NativeGoalState::TokenGoalUnavailable {
            last_verified,
            reason,
        } => format!("{} (stale · {reason})", native_goal_text(last_verified)),
        NativeGoalState::Unavailable {
            last_verified: Some(goal),
            reason,
        } => format!(
            "Goal {} (stale · {reason}): {}",
            status_word(goal.status),
            goal.objective
        ),
        NativeGoalState::Unavailable { .. } => "Goal state unavailable".to_owned(),
        _ => "Goal state unknown".to_owned(),
    }
}

fn native_goal_text(goal: &harness_api::NativeGoal) -> String {
    match goal {
        harness_api::NativeGoal::Rounds(goal) => format!(
            "Goal {}: {} ({}/{})",
            status_word(goal.status),
            goal.objective,
            goal.rounds,
            goal.max_rounds
        ),
        harness_api::NativeGoal::Tokens {
            objective,
            status,
            token_budget,
            tokens_used,
            ..
        } => format!(
            "Goal {}: {} ({} tokens used of {})",
            native_status_word(*status),
            objective,
            tokens_used,
            token_budget.map_or_else(|| "no budget".to_owned(), |budget| budget.to_string())
        ),
        _ => "Goal state unknown".to_owned(),
    }
}

const fn status_word(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "active",
        GoalStatus::Paused => "paused",
        GoalStatus::Complete => "complete",
        GoalStatus::Unknown => "unknown",
    }
}

const fn native_status_word(status: NativeGoalStatus) -> &'static str {
    match status {
        NativeGoalStatus::Active => "active",
        NativeGoalStatus::Paused => "paused",
        NativeGoalStatus::Blocked => "blocked",
        NativeGoalStatus::UsageLimited => "usage limited",
        NativeGoalStatus::BudgetLimited => "budget limited",
        NativeGoalStatus::Complete => "complete",
        NativeGoalStatus::Unknown => "unknown",
        _ => "unknown",
    }
}

/// Whether the server advertises the goal feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Advertised {
    Advertised,
    Hidden,
}

/// Whether the goal's server is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Connection {
    Connected,
    Disconnected,
}

/// The badge text for the open session. Sessions without an advertised goal
/// command only show a badge when the server has reported a goal.
#[must_use]
pub(crate) fn badge(
    state: &NativeGoalState,
    advertised: Advertised,
    connected: Connection,
) -> Option<String> {
    let connected = connected == Connection::Connected;
    let advertised = advertised == Advertised::Advertised;
    match state {
        NativeGoalState::Verified(goal) if !connected => Some(stale(goal)),
        NativeGoalState::Verified(goal) => Some(current(goal)),
        NativeGoalState::VerifiedTokenGoal(goal) => Some(token_goal_badge(goal, connected)),
        NativeGoalState::Unavailable {
            last_verified: Some(goal),
            ..
        } => Some(stale(goal)),
        _ if !advertised => None,
        _ if !connected => Some("Goal state unavailable · offline".to_owned()),
        NativeGoalState::Unknown => Some("Goal state unknown".to_owned()),
        NativeGoalState::Loading => Some("Loading goal…".to_owned()),
        NativeGoalState::Unavailable { .. } => Some("Goal state unavailable".to_owned()),
        _ => None,
    }
}

/// Whether a badge's goal is active (painted in GOAL; others DIM, C3-03).
#[must_use]
pub(crate) const fn badge_active(state: &NativeGoalState) -> bool {
    match state {
        NativeGoalState::Verified(goal) => matches!(goal.status, GoalStatus::Active),
        NativeGoalState::VerifiedTokenGoal(goal) => match goal {
            harness_api::NativeGoal::Rounds(goal) => matches!(goal.status, GoalStatus::Active),
            harness_api::NativeGoal::Tokens { status, .. } => {
                matches!(status, NativeGoalStatus::Active)
            }
            _ => false,
        },
        _ => false,
    }
}

/// The badge for a verified token-accounted goal, worded like a Verified one.
/// A rounds goal reuses the Verified wording. A token goal has no round count,
/// so it shows its status only.
fn token_goal_badge(goal: &harness_api::NativeGoal, connected: bool) -> String {
    let status = match goal {
        harness_api::NativeGoal::Rounds(goal) if connected => return current(goal),
        harness_api::NativeGoal::Rounds(goal) => return stale(goal),
        harness_api::NativeGoal::Tokens { status, .. } => match status {
            NativeGoalStatus::Active => GoalStatus::Active,
            NativeGoalStatus::Paused => GoalStatus::Paused,
            NativeGoalStatus::Complete => GoalStatus::Complete,
            _ => GoalStatus::Unknown,
        },
        _ => GoalStatus::Unknown,
    };
    let glyph = glyph(status);
    if !connected {
        return format!("{glyph} goal · stale");
    }
    match status {
        GoalStatus::Paused => format!("{glyph} goal paused"),
        GoalStatus::Complete => format!("{glyph} goal complete"),
        _ => format!("{glyph} goal"),
    }
}

fn stale(goal: &GoalState) -> String {
    format!("{} goal · stale", glyph(goal.status))
}

fn current(goal: &GoalState) -> String {
    let glyph = glyph(goal.status);
    match goal.status {
        GoalStatus::Active => format!("{glyph} goal · round {}", goal.rounds),
        GoalStatus::Paused => format!("{glyph} goal paused"),
        GoalStatus::Complete => format!("{glyph} goal complete"),
        _ => format!("{glyph} goal"),
    }
}

const fn glyph(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Paused => "◌",
        GoalStatus::Complete => "●",
        _ => "◎",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(status: GoalStatus, rounds: u64) -> GoalState {
        serde_json::from_value(serde_json::json!({
            "id": "g",
            "objective": "ship it",
            "status": status,
            "rounds": rounds,
            "maxRounds": 50,
        }))
        .expect("goal")
    }

    #[test]
    fn a_verified_token_goal_gets_the_verified_badge() {
        let rounds = harness_api::NativeGoal::Rounds(goal(GoalStatus::Active, 3));
        assert_eq!(
            super::badge(
                &NativeGoalState::VerifiedTokenGoal(rounds.clone()),
                Advertised::Advertised,
                Connection::Connected
            )
            .as_deref(),
            Some("◎ goal · round 3")
        );
        assert_eq!(
            super::badge(
                &NativeGoalState::VerifiedTokenGoal(rounds),
                Advertised::Advertised,
                Connection::Disconnected
            )
            .as_deref(),
            Some("◎ goal · stale")
        );

        let tokens = harness_api::NativeGoal::Tokens {
            objective: "ship it".to_owned(),
            status: NativeGoalStatus::Paused,
            token_budget: None,
            tokens_used: 5,
            time_used_seconds: 0,
            created_at: 0,
            updated_at: 0,
        };
        assert_eq!(
            super::badge(
                &NativeGoalState::VerifiedTokenGoal(tokens),
                Advertised::Advertised,
                Connection::Connected
            )
            .as_deref(),
            Some("◌ goal paused"),
            "a token goal shows its status; it has no round count"
        );
    }

    #[test]
    fn badges_follow_the_reference_wording() {
        let badge = |state: &NativeGoalState| {
            super::badge(state, Advertised::Advertised, Connection::Connected)
        };
        assert_eq!(badge(&NativeGoalState::None), None);
        assert_eq!(
            badge(&NativeGoalState::Verified(goal(GoalStatus::Active, 3))).as_deref(),
            Some("◎ goal · round 3")
        );
        assert_eq!(
            badge(&NativeGoalState::Verified(goal(GoalStatus::Paused, 3))).as_deref(),
            Some("◌ goal paused")
        );
        assert_eq!(
            badge(&NativeGoalState::Verified(goal(GoalStatus::Complete, 9))).as_deref(),
            Some("● goal complete")
        );
        assert_eq!(
            badge(&NativeGoalState::Unavailable {
                last_verified: Some(goal(GoalStatus::Active, 1)),
                reason: String::new(),
            })
            .as_deref(),
            Some("◎ goal · stale")
        );
    }

    #[test]
    fn advertised_goal_reads_distinguish_loading_unavailable_and_stale() {
        assert_eq!(
            badge(
                &NativeGoalState::Unknown,
                Advertised::Hidden,
                Connection::Connected
            ),
            None
        );
        assert_eq!(
            badge(
                &NativeGoalState::Unknown,
                Advertised::Advertised,
                Connection::Connected
            )
            .as_deref(),
            Some("Goal state unknown")
        );
        assert_eq!(
            badge(
                &NativeGoalState::Loading,
                Advertised::Advertised,
                Connection::Connected
            )
            .as_deref(),
            Some("Loading goal…")
        );
        let unavailable = NativeGoalState::Unavailable {
            last_verified: None,
            reason: String::new(),
        };
        assert_eq!(
            badge(&unavailable, Advertised::Advertised, Connection::Connected).as_deref(),
            Some("Goal state unavailable")
        );
        let verified = NativeGoalState::Verified(goal(GoalStatus::Active, 3));
        assert_eq!(
            badge(&verified, Advertised::Hidden, Connection::Disconnected).as_deref(),
            Some("◎ goal · stale")
        );
    }

    #[test]
    fn badge_active_only_for_active_goals() {
        assert!(super::badge_active(&NativeGoalState::Verified(goal(
            GoalStatus::Active,
            1
        ))));
        assert!(!super::badge_active(&NativeGoalState::Verified(goal(
            GoalStatus::Paused,
            1
        ))));
        assert!(!super::badge_active(&NativeGoalState::Verified(goal(
            GoalStatus::Complete,
            1
        ))));
        assert!(!super::badge_active(&NativeGoalState::Unknown));
    }

    #[test]
    fn goal_commands_parse_to_native_actions_and_refuse_ambiguous_arguments() {
        assert_eq!(
            super::parse_command("/goal"),
            Some(Ok(super::GoalCommand::Show))
        );
        assert_eq!(
            super::parse_command("/goal pause"),
            Some(Ok(super::GoalCommand::Change(
                harness_api::NativeGoalAction::Pause
            )))
        );
        assert_eq!(
            super::parse_command("/goal RESUME"),
            Some(Ok(super::GoalCommand::Change(
                harness_api::NativeGoalAction::Resume
            )))
        );
        assert_eq!(
            super::parse_command("/goal clear"),
            Some(Ok(super::GoalCommand::Change(
                harness_api::NativeGoalAction::Clear
            )))
        );
        assert_eq!(
            super::parse_command("/goal ship  it\n日本語"),
            Some(Ok(super::GoalCommand::Change(
                harness_api::NativeGoalAction::Set {
                    objective: "ship  it\n日本語".to_owned(),
                    token_budget: None,
                }
            )))
        );
        assert!(matches!(
            super::parse_command("/goal pause now"),
            Some(Err(_))
        ));
        assert_eq!(super::parse_command("/goals"), None);
        assert_eq!(super::parse_command("/compact"), None);
        assert_eq!(super::parse_command("please /goal"), None);
        assert_eq!(
            super::parse_command("  /goal pause"),
            Some(Ok(super::GoalCommand::Change(
                harness_api::NativeGoalAction::Pause
            ))),
            "leading whitespace does not turn a command into prose"
        );
    }

    #[test]
    fn goal_status_text_is_precise_about_absence_and_staleness() {
        assert_eq!(
            super::status_text(&NativeGoalState::None),
            "No goal is set."
        );
        assert_eq!(
            super::status_text(&NativeGoalState::Verified(goal(GoalStatus::Active, 2))),
            "Goal active: ship it (2/50)"
        );
        assert_eq!(
            super::status_text(&NativeGoalState::Unknown),
            "Goal state unknown"
        );
        let stale = NativeGoalState::Unavailable {
            last_verified: Some(goal(GoalStatus::Paused, 2)),
            reason: "offline".to_owned(),
        };
        let text = super::status_text(&stale);
        assert!(text.contains("stale"), "{text}");
        assert!(text.contains("paused"), "{text}");
    }
}
