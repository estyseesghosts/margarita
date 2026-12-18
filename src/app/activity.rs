//! The activity indicator's state: when the turn started, what the
//! throbber is currently showing, and how the stall weight is smoothed.
//!
//! Everything here is display state derived from a session snapshot. It is
//! kept together because the throbber, the done line and the stall fade are
//! one continuous story: a turn starts, an activity is held steady, progress
//! resets the stall, and the turn ends with a done line.

use margarita_ui::throbber::StallMotion;
use std::time::Duration;
use std::time::Instant;

/// Frame cadence of the inline activity spinner.
pub(super) const SPINNER_FRAME_MS: u64 = 150;
/// The throbber keeps a named activity at least this long, so a burst of
/// short calls reads as one steady status instead of flickering wording.
pub(super) const ACTIVITY_HOLD: Duration = Duration::from_secs(4);

use margarita_ui::throbber;
use margarita_ui::throbber::Facts;

/// One named activity and when it was first shown, so a brief gap between
/// agent steps cannot flicker the label.
pub(super) struct HeldActivity {
    pub(super) activity: Option<throbber::Activity>,
    pub(super) since: Instant,
}

/// Counters used only by the performance tests to assert that a path did
/// not do more work than it claims.
#[cfg(test)]
#[derive(Debug, Default)]
pub(super) struct RuntimeCounters {
    pub(super) refreshes: u64,
    pub(super) renders: u64,
    pub(super) welcome_rebuilds: u64,
}

/// The live turn's clock, held activity and smoothed stall weight.
pub(crate) struct Activity {
    pub(super) started: Option<Instant>,
    /// Done-line facts kept after the turn ends until the next prompt/session.
    pub(super) done_line: Option<Facts>,
    /// Last server progress (changed snapshot or usage change); drives the
    /// stall fade.
    pub(super) last_progress: Option<Instant>,
    /// Last painted stall weight, smoothed toward the target over time.
    pub(super) painted_stall: u64,
    /// When the stall weight was last painted, so smoothing is time-based
    /// rather than per-frame.
    pub(super) last_stall_paint: Option<Instant>,
    /// `(server_now_ms, local Instant)` captured on every refresh, for
    /// busy_ms elapsed.
    pub(super) server_clock: Option<(i64, Instant)>,
    /// When the session last stopped reporting busy. A short idle gap
    /// between agent steps is still the same turn.
    pub(super) idle_since: Option<Instant>,
    /// The activity the throbber is showing and since when.
    pub(super) held: Option<HeldActivity>,
    /// The turn's start on the wall clock, fixed once per turn: it seeds
    /// the verb, so recomputing it each frame re-picked the word.
    pub(super) clock: Option<(Instant, u128)>,
    pub(super) reduced_motion: bool,
    #[cfg(test)]
    pub(super) counters: RuntimeCounters,
}

impl Activity {
    pub(super) fn new() -> Self {
        Self {
            started: None,
            done_line: None,
            last_progress: None,
            painted_stall: 0,
            last_stall_paint: None,
            server_clock: None,
            idle_since: None,
            held: None,
            clock: None,
            reduced_motion: std::env::var_os("MARGARITA_REDUCED_MOTION").is_some(),
            #[cfg(test)]
            counters: RuntimeCounters::default(),
        }
    }

    /// Steadies the observed activity: a newly named activity shows at once,
    /// but whatever is shown stays for at least [`ACTIVITY_HOLD`].
    pub(super) fn steady_activity(
        &mut self,
        observed: Option<throbber::Activity>,
    ) -> Option<throbber::Activity> {
        let now = Instant::now();
        let held = self.held.get_or_insert(HeldActivity {
            activity: observed,
            since: now,
        });
        // A real activity is only ever replaced by another real one, and
        // only after it has been shown for a while; it never falls back to
        // a filler verb mid-turn.
        let switch = observed.is_some()
            && held.activity != observed
            && (held.activity.is_none() || held.since.elapsed() >= ACTIVITY_HOLD);
        if switch {
            *held = HeldActivity {
                activity: observed,
                since: now,
            };
        }
        held.activity
    }

    /// Current stall target and smoothed painted value (C2-07). The
    /// smoothing step scales with the time since the last stall paint,
    /// so a stalled frame rate cannot stall the fade itself.
    pub(super) fn stall_now(&mut self) -> u64 {
        let target = self.last_progress.map_or(0, |since| {
            throbber::stall_weight(
                since.elapsed().as_millis(),
                if self.reduced_motion {
                    StallMotion::Reduced
                } else {
                    StallMotion::Animated
                },
            )
        });
        let now = Instant::now();
        let elapsed_ms = self
            .last_stall_paint
            .map_or(u128::from(SPINNER_FRAME_MS), |paint| {
                now.duration_since(paint).as_millis()
            });
        self.last_stall_paint = Some(now);
        self.painted_stall = throbber::smooth_stall_elapsed(self.painted_stall, target, elapsed_ms);
        self.painted_stall
    }
}
