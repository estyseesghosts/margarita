//! Client-side echoes of successful `/goal` set and clear commands (M6).
//!
//! The server confirms a goal change but does not persist a transcript row
//! for it, and a snapshot apply rebuilds every row from the server. Each echo
//! is therefore kept here, outside the server store, and merged back into the
//! conversation after every apply. Only a change the server confirmed is ever
//! recorded, so a failed `/goal` leaves nothing behind.

use std::sync::Arc;

use harness_api::NativeGoalAction;
use identity::SessionKey;
use projection::TranscriptItem;
use projection::TranscriptRows;
use runtime::NativeGoalState;

/// Most echoes kept at once. The oldest falls away first, so a long session
/// cannot grow this list without bound.
const MAX_ECHOES: usize = 32;

/// The transcript text for a confirmed change, or `None` when the change
/// does not echo. A clear names the objective it removed, so it needs the
/// goal the snapshot held before the change; without one there is no text.
#[must_use]
pub(crate) fn echo_text(action: &NativeGoalAction, previous: &NativeGoalState) -> Option<String> {
    match action {
        NativeGoalAction::Set { objective, .. } => Some(format!("Goal set: {objective}")),
        NativeGoalAction::Clear => match previous {
            NativeGoalState::Verified(goal) => Some(format!("Goal cleared: {}", goal.objective)),
            _ => None,
        },
        // Pause and resume change the goal's status, not its presence, so
        // they echo nothing (the M6 spec names set and clear only).
        _ => None,
    }
}

#[derive(Debug)]
struct Echo {
    session: SessionKey,
    /// Id of the server row the echo followed when it was recorded, if any.
    after: Option<String>,
    item: Arc<TranscriptItem>,
}

/// The echoes of one app, in recording order.
#[derive(Debug, Default)]
pub(crate) struct GoalEchoes {
    next: u64,
    echoes: Vec<Echo>,
}

impl GoalEchoes {
    /// Records one confirmed change's text for `session`, placed after the
    /// server row named by `after`. An identity the item model refuses is
    /// dropped rather than shown with a guessed identity.
    pub(crate) fn record(&mut self, session: &SessionKey, text: &str, after: Option<String>) {
        let key = format!("goal-echo-{}", self.next);
        self.next = self.next.wrapping_add(1);
        let Ok(item) = TranscriptItem::local_user_text(session, &key, text) else {
            return;
        };
        self.echoes.push(Echo {
            session: session.clone(),
            after,
            item: Arc::new(item),
        });
        if self.echoes.len() > MAX_ECHOES {
            self.echoes.remove(0);
        }
    }

    /// Returns `items` with this session's echoes placed back in order, or
    /// `None` when the rows need no change.
    ///
    /// Each echo sits right after its anchor row, after any echoes already
    /// placed there. An echo whose anchor is absent from a complete history is
    /// hidden: a revert or clear removed the row it belonged to. It is kept,
    /// because the row can come back when the session loads again or a revert
    /// is undone. While older history can still be paged in, an absent anchor
    /// may simply not be loaded yet, so the echo is shown at the end. A "Goal
    /// set" echo is hidden while the session carries the server's own goal row.
    #[must_use]
    pub(crate) fn merge(
        &self,
        session: &SessionKey,
        items: &TranscriptRows,
        history_complete: bool,
    ) -> Option<TranscriptRows> {
        if !self.echoes.iter().any(|echo| &echo.session == session) {
            return None;
        }
        let server_goal_row = items.iter().any(|row| is_server_goal_row(row));
        let mut rows = items.to_vec();
        let mut merged = false;
        for echo in self.echoes.iter().filter(|echo| &echo.session == session) {
            if echo.item.body.starts_with("Goal set: ") && server_goal_row {
                continue;
            }
            let anchor = echo.after.as_deref().and_then(|after| {
                rows.iter()
                    .position(|row| row.id.as_str() == after && !self.is_echo(row))
            });
            if anchor.is_none() && echo.after.is_some() && history_complete {
                continue;
            }
            let mut at = anchor.map_or(rows.len(), |index| index + 1);
            while rows.get(at).is_some_and(|row| self.is_echo(row)) {
                at += 1;
            }
            rows.insert(at, Arc::clone(&echo.item));
            merged = true;
        }
        merged.then(|| TranscriptRows::from_items(&rows))
    }

    fn is_echo(&self, row: &Arc<TranscriptItem>) -> bool {
        self.echoes.iter().any(|echo| Arc::ptr_eq(&echo.item, row))
    }
}

/// Whether a server row is the goal notice a harness persists for `/goal set`.
fn is_server_goal_row(row: &TranscriptItem) -> bool {
    row.kind == projection::ItemKind::System
        && row
            .body
            .starts_with("A goal is now active for this session.")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_api::NativeGoalAction;
    use identity::SessionId;
    use identity::SessionKey;
    use projection::TranscriptItem;
    use projection::TranscriptRows;
    use runtime::NativeGoalState;

    use super::echo_text;
    use super::GoalEchoes;

    fn session() -> SessionKey {
        SessionKey::new(
            identity::ServerId::new(),
            SessionId::try_new("ses_echo").expect("session id"),
        )
    }

    fn server_row(session: &SessionKey, key: &str) -> Arc<TranscriptItem> {
        Arc::new(TranscriptItem::local_user_text(session, key, key).expect("row"))
    }

    fn goal_named(objective: &str) -> harness_api::GoalState {
        serde_json::from_value(serde_json::json!({
            "id": "g",
            "objective": objective,
            "status": "active",
            "rounds": 1,
            "maxRounds": 50,
        }))
        .expect("goal")
    }

    fn ids(rows: &TranscriptRows) -> Vec<String> {
        rows.iter().map(|row| row.body.clone()).collect()
    }

    #[test]
    fn set_and_clear_echo_their_contents_and_pause_or_resume_do_not() {
        let set = NativeGoalAction::Set {
            objective: "ship it".to_owned(),
            token_budget: None,
        };
        assert_eq!(
            echo_text(&set, &NativeGoalState::None).as_deref(),
            Some("Goal set: ship it")
        );
        assert_eq!(
            echo_text(&NativeGoalAction::Pause, &NativeGoalState::None),
            None
        );
        assert_eq!(
            echo_text(&NativeGoalAction::Resume, &NativeGoalState::None),
            None
        );
        let cleared = NativeGoalState::Verified(goal_named("old goal"));
        assert_eq!(
            echo_text(&NativeGoalAction::Clear, &cleared).as_deref(),
            Some("Goal cleared: old goal")
        );
        assert_eq!(
            echo_text(&NativeGoalAction::Clear, &NativeGoalState::None),
            None,
            "a clear with no known goal has no contents to name"
        );
    }

    #[test]
    fn an_echo_follows_its_anchor_and_survives_every_apply() {
        let session = session();
        let server =
            TranscriptRows::from_items(&[server_row(&session, "one"), server_row(&session, "two")]);
        let mut echoes = GoalEchoes::default();
        echoes.record(
            &session,
            "Goal set: ship it",
            Some("@local/two-anchor".to_owned()),
        );
        // The anchor is not listed, so the echo goes to the end.
        let merged = echoes.merge(&session, &server, false).expect("one echo");
        assert_eq!(ids(&merged), ["one", "two", "Goal set: ship it"]);

        // A later apply rebuilds the server rows; the echo is merged back.
        let rebuilt = TranscriptRows::from_items(&[
            server_row(&session, "one"),
            server_row(&session, "two"),
            server_row(&session, "three"),
        ]);
        let again = echoes
            .merge(&session, &rebuilt, false)
            .expect("still echoed");
        assert_eq!(ids(&again), ["one", "two", "three", "Goal set: ship it"]);
    }

    #[test]
    fn an_echo_sits_after_its_anchor_row() {
        let session = session();
        let one = server_row(&session, "one");
        let anchor = one.id.as_str().to_owned();
        let server = TranscriptRows::from_items(&[one, server_row(&session, "two")]);
        let mut echoes = GoalEchoes::default();
        echoes.record(&session, "Goal cleared: old", Some(anchor));
        let merged = echoes.merge(&session, &server, true).expect("one echo");
        assert_eq!(ids(&merged), ["one", "Goal cleared: old", "two"]);
    }

    #[test]
    fn no_echo_means_no_change_to_the_rows() {
        let session = session();
        let server = TranscriptRows::from_items(&[server_row(&session, "one")]);
        assert!(GoalEchoes::default()
            .merge(&session, &server, true)
            .is_none());
    }

    #[test]
    fn an_echo_is_scoped_to_its_session() {
        let session = session();
        let other = SessionKey::new(
            identity::ServerId::new(),
            SessionId::try_new("ses_other").expect("session id"),
        );
        let server = TranscriptRows::from_items(&[server_row(&other, "one")]);
        let mut echoes = GoalEchoes::default();
        echoes.record(&session, "Goal set: ship it", None);
        assert!(echoes.merge(&other, &server, true).is_none());
    }

    #[test]
    fn a_server_goal_row_suppresses_the_set_echo_but_not_a_clear_echo() {
        let session = session();
        let mut goal_row = server_row(&session, "kickoff");
        {
            let row = Arc::make_mut(&mut goal_row);
            row.kind = projection::ItemKind::System;
            row.body = "A goal is now active for this session.\n\nWork toward it.".to_owned();
        }
        let server = TranscriptRows::from_items(&[goal_row]);
        let mut echoes = GoalEchoes::default();
        echoes.record(&session, "Goal set: ship it", None);
        assert!(
            echoes.merge(&session, &server, true).is_none(),
            "the server's own goal row is the only one shown"
        );
        assert!(
            echoes.merge(&session, &server, true).is_none(),
            "the suppressed echo stays hidden"
        );

        let mut clearing = GoalEchoes::default();
        clearing.record(&session, "Goal cleared: ship it", None);
        let merged = clearing
            .merge(&session, &server, true)
            .expect("a clear still echoes");
        assert_eq!(
            ids(&merged),
            [
                "A goal is now active for this session.\n\nWork toward it.",
                "Goal cleared: ship it"
            ]
        );

        let plain = TranscriptRows::from_items(&[server_row(&session, "one")]);
        let mut amaretto = GoalEchoes::default();
        amaretto.record(&session, "Goal set: ship it", None);
        let merged = amaretto
            .merge(&session, &plain, true)
            .expect("without a server goal row the echo stays");
        assert_eq!(ids(&merged), ["one", "Goal set: ship it"]);
    }

    #[test]
    fn an_echo_hides_while_its_anchor_is_gone_but_survives_paged_history() {
        let session = session();
        let anchor_row = server_row(&session, "two");
        let anchor = anchor_row.id.as_str().to_owned();
        let full = TranscriptRows::from_items(&[server_row(&session, "one"), anchor_row]);
        let mut echoes = GoalEchoes::default();
        echoes.record(&session, "Goal set: ship it", Some(anchor));

        // While older history is still paged in, the missing anchor is not
        // proof the row is gone: the echo must survive.
        let paged = TranscriptRows::from_items(&[server_row(&session, "three")]);
        let kept = echoes
            .merge(&session, &paged, false)
            .expect("echo survives an incomplete history");
        assert_eq!(ids(&kept), ["three", "Goal set: ship it"]);

        // Once the anchor is present again it sits after its row.
        let placed = echoes.merge(&session, &full, true).expect("anchored echo");
        assert_eq!(ids(&placed), ["one", "two", "Goal set: ship it"]);

        // A revert removes the anchor row; a complete history hides the echo.
        let reverted = TranscriptRows::from_items(&[server_row(&session, "one")]);
        assert!(echoes.merge(&session, &reverted, true).is_none());
        let restored = echoes
            .merge(&session, &full, true)
            .expect("the row is back, and so is its echo");
        assert_eq!(ids(&restored), ["one", "two", "Goal set: ship it"]);
    }
}
