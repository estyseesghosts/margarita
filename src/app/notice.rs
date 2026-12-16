//! The status notice: text, tone, and when it should retire.
//!
//! A notice is shown for a fixed lifetime from the moment its text first
//! appeared (errors linger longer). Keeping the clock with the text means a
//! replacement notice always restarts the schedule, and a notice that has
//! not changed never does.

use std::time::Duration;
use std::time::Instant;

/// `showNotice` lifetimes from the reference controller.
const NOTICE_LIFETIME: Duration = Duration::from_millis(3500);
const ERROR_NOTICE_LIFETIME: Duration = Duration::from_secs(8);

/// Notice tone: errors paint red and linger; everything else is dim.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Tone {
    #[default]
    Info,
    Error,
}

/// A status notice: text plus explicit tone (never keyword-matched).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Notice {
    pub(crate) text: String,
    pub(crate) tone: Tone,
    /// The notice text being shown and when it appeared, so it can retire
    /// on the reference schedule instead of sitting on screen forever.
    pub(super) shown: Option<(String, Instant)>,
}

impl Notice {
    pub(crate) fn info(text: String) -> Self {
        Self {
            text,
            tone: Tone::Info,
            shown: None,
        }
    }

    pub(crate) fn error(text: String) -> Self {
        Self {
            text,
            tone: Tone::Error,
            shown: None,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.tone = Tone::Info;
    }

    /// Time left before the notice retires, if it is being shown.
    pub(super) fn remaining(&self) -> Option<Duration> {
        let (_text, since) = self.shown.as_ref()?;
        let lifetime = if self.tone == Tone::Error {
            ERROR_NOTICE_LIFETIME
        } else {
            NOTICE_LIFETIME
        };
        Some(lifetime.saturating_sub(since.elapsed()))
    }

    /// Starts the retirement clock for a fresh notice text and retires an
    /// expired one. Returns whether the notice retired.
    pub(super) fn retire(&mut self, now: Instant) -> bool {
        if self.is_empty() {
            self.shown = None;
            return false;
        }
        let fresh = self
            .shown
            .as_ref()
            .is_none_or(|(text, _)| text != &self.text);
        if fresh {
            self.shown = Some((self.text.clone(), now));
            return false;
        }
        if self.remaining().is_some_and(|left| left.is_zero()) {
            self.clear();
            self.shown = None;
            return true;
        }
        false
    }
}

impl Notice {
    /// Replaces the notice with an informational one.
    pub(super) fn set_info(&mut self, text: impl Into<String>) {
        *self = Self::info(text.into());
    }

    /// Replaces the notice with an error one (red, longer-lived).
    pub(super) fn set_error(&mut self, text: impl Into<String>) {
        *self = Self::error(text.into());
    }
}
