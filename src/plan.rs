//! The bounded local criteria/plan inspector.
//!
//! This is a device-local document. It is never the server's native goal and
//! never changes a task without an explicit user action.

use client_core::GoalPlan;
use client_core::TaskStatus;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::Clear;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

/// What the window knows about one session's saved document.
#[derive(Clone, Debug)]
pub enum PlanState {
    /// A read is in flight or has not started.
    Loading,
    /// The document is saved and readable.
    Loaded(GoalPlan),
    /// The stored document could not be read; it was not overwritten.
    Unreadable(String),
    /// No document is saved for this session yet.
    Missing,
}

/// The bounded plan inspector for one session.
pub struct PlanView {
    state: PlanState,
    title: String,
}

impl PlanView {
    /// Wraps the latest state with the session's display title.
    #[must_use]
    pub fn new(state: PlanState, title: String) -> Self {
        Self { state, title }
    }

    /// Replaces the shown state, e.g. after an asynchronous save.
    pub fn set_state(&mut self, state: PlanState) {
        self.state = state;
    }

    /// Paints a centered, bounded document without covering the conversation.
    pub fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.width < 8 || area.height < 4 {
            return;
        }
        let width = area.width.min(72);
        let height = area.height.min(18);
        let modal = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, modal);
        let block = Block::new()
            .borders(Borders::ALL)
            .title(format!(" Plan · {} ", self.title))
            .border_style(Color::LightCyan);
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
        if inner.is_empty() {
            return;
        }
        let mut lines = lines(&self.state);
        lines.push(
            Line::from(" Esc Close   This device only · /criteria and /plan edit it")
                .fg(Color::DarkGray),
        );
        let lines = lines
            .into_iter()
            .take(usize::from(inner.height))
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

/// Formats the inspector's document lines.
#[must_use]
pub fn lines(state: &PlanState) -> Vec<Line<'static>> {
    match state {
        PlanState::Loading => vec![Line::from("Reading the saved plan…")],
        PlanState::Missing => vec![Line::from(
            "No criteria or plan is saved for this session. Use /criteria or /plan.",
        )],
        PlanState::Unreadable(reason) => {
            vec![Line::from(format!("The saved plan was not read: {reason}"))]
        }
        PlanState::Loaded(plan) => {
            let mut lines = Vec::new();
            lines.push(Line::from("Criteria"));
            if plan.criteria.is_empty() {
                lines.push(Line::from("  none yet").fg(Color::DarkGray));
            } else {
                for (index, criterion) in plan.criteria.iter().enumerate() {
                    lines.push(Line::from(format!("  {}. {criterion}", index + 1)));
                }
            }
            lines.push(Line::from("Plan"));
            if plan.tasks.is_empty() {
                lines.push(Line::from("  none yet").fg(Color::DarkGray));
            } else {
                for task in &plan.tasks {
                    let mark = match task.status {
                        TaskStatus::Todo => " ",
                        TaskStatus::InProgress => "~",
                        TaskStatus::Blocked => "!",
                        TaskStatus::Done => "x",
                        TaskStatus::Cancelled => "-",
                    };
                    lines.push(Line::from(format!("  [{mark}] {}", task.title)));
                }
            }
            if let Some(proposal) = &plan.proposal {
                lines.push(Line::from("Proposal · /plan accept or /plan reject"));
                for task in proposal {
                    lines.push(Line::from(format!("  · {}", task.title)));
                }
            }
            lines
        }
    }
}

#[cfg(test)]
mod tests {
    use client_core::GoalPlan;
    use client_core::PlanEdit;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    use super::lines;
    use super::PlanState;

    fn owner() -> SessionKey {
        SessionKey::new(
            ServerId::new(),
            SessionId::try_new("ses_plan").expect("session"),
        )
    }

    fn plain(state: &PlanState) -> Vec<String> {
        lines(state).iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_tiny_terminal_keeps_the_escape_hint_without_underflowing() {
        let view = super::PlanView::new(PlanState::Missing, "fixture".to_owned());
        for (width, height) in [(24, 8), (12, 5), (8, 4), (7, 3), (1, 1)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                    .expect("plan backend");
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("render bounded plan");
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).expect("backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("render plan");
        let text: String = (0..8)
            .map(|row| {
                (0..24)
                    .filter_map(|column| terminal.backend().buffer().cell((column, row)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Esc"), "escape hint survives: {text}");
    }

    #[test]
    fn an_unreadable_or_missing_document_is_named_not_fabricated() {
        assert_eq!(
            plain(&PlanState::Missing)[0],
            "No criteria or plan is saved for this session. Use /criteria or /plan."
        );
        assert!(plain(&PlanState::Unreadable("bad json".into()))[0].contains("bad json"));
    }

    #[test]
    fn saved_criteria_tasks_and_a_proposal_are_all_shown() {
        let mut plan = GoalPlan::new(&owner(), "prj");
        plan.apply(&PlanEdit::SetCriteria(vec!["works".into()]))
            .expect("criteria");
        plan.apply(&PlanEdit::SetPlan(vec!["one".into(), "two".into()]))
            .expect("plan");
        plan.apply(&PlanEdit::Propose(vec!["three".into()]))
            .expect("proposal");
        let text = plain(&PlanState::Loaded(plan));
        assert!(text.contains(&"  1. works".to_owned()));
        assert!(text.contains(&"  [ ] one".to_owned()));
        assert!(text
            .iter()
            .any(|line| line == "Proposal · /plan accept or /plan reject"));
        assert!(text.contains(&"  · three".to_owned()));
    }
}
