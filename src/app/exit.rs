//! The double-press exit guard.
//!
//! One idle Ctrl+C arms exit; only the next press quits. Any other key, or
//! the hint retiring on its own, disarms. Keeping the flag and its hint
//! transitions here means they cannot drift apart.

/// Whether an idle Ctrl+C has been pressed once.
pub(crate) struct Exit {
    armed: bool,
}

impl Exit {
    pub(super) fn new() -> Self {
        Self { armed: false }
    }

    /// Arms the first idle press; returns whether this press should exit.
    pub(super) fn press(&mut self) -> bool {
        if self.armed {
            true
        } else {
            self.armed = true;
            false
        }
    }

    /// Disarms and reports whether it was armed.
    pub(super) fn disarm(&mut self) -> bool {
        std::mem::take(&mut self.armed)
    }
}
