//! Timing helpers: when the next spinner frame or notice expiry is
//! due, and whether an activity redraw is warranted at all.

use super::super::activity;

use super::super::screen::Route;

use std::time::Duration;

use super::App;

impl App {
    /// The sooner of the next spinner frame and the current notice's expiry.
    /// Visual only: draft-save deadlines live in `next_draft_deadline` so
    /// storage work never forces a repaint.
    pub(in crate::app::shell) fn next_wakeup(&self) -> Option<Duration> {
        let wakeups = [
            self.activity_redraw(),
            self.notice.remaining(),
            self.waiting_redraw(),
        ];
        wakeups.into_iter().flatten().min()
    }

    /// When the age of a waiting request next changes on screen.
    fn waiting_redraw(&self) -> Option<Duration> {
        let session = self.waiting_session().filter(|_| self.connection.focused)?;
        let requests = &self.permissions.requests;
        requests.next_age_change(session, std::time::Instant::now())
    }

    /// Current stall target and smoothed painted value (C2-07). The
    /// smoothing step scales with the time since the last stall paint,
    /// so a stalled frame rate cannot stall the fade itself.
    pub(in crate::app::shell) fn activity_redraw(&self) -> Option<Duration> {
        if !matches!(self.screen.route, Route::Conversation)
            || !self.connection.focused
            || self.connection.changes_covering
            || self.permission().is_some()
            || self.form().is_some()
        {
            return None;
        }
        let elapsed = self.activity.started?.elapsed().as_millis();
        let step = if self.activity.reduced_motion {
            1000
        } else {
            u128::from(activity::SPINNER_FRAME_MS)
        };
        let until_next = step - elapsed % step;
        Some(Duration::from_millis(until_next as u64))
    }
}
