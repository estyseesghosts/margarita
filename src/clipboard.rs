//! Clipboard writes and reads, in the reference order: the desktop
//! clipboard first, then the terminal's OSC 52 channel, which has no
//! acknowledgement and so is never reported as a confirmed copy.
//!
//! On Linux the desktop clipboard content is hosted by the process, so
//! one `arboard::Clipboard` stays alive for the program's lifetime; a
//! dropped instance would take the copied text with it.

use std::io::Write;
use std::sync::Mutex;
use std::sync::OnceLock;

/// What a copy actually achieved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CopyOutcome {
    /// The desktop clipboard accepted the text.
    Written,
    /// Only the OSC 52 sequence could be sent.
    Unconfirmed,
    /// Nothing was copied.
    Unavailable(String),
}

impl CopyOutcome {
    /// The reference notice for copying `label`.
    #[must_use]
    pub(crate) fn notice(&self, label: &str) -> String {
        match self {
            Self::Written => format!("copied {label} to the clipboard."),
            Self::Unconfirmed => {
                format!("clipboard sequence emitted for {label} (no terminal acknowledgement).")
            }
            Self::Unavailable(detail) => {
                format!("clipboard unavailable for {label}: {detail}. nothing was copied.")
            }
        }
    }
}

/// The long-lived clipboard, created on first use. `None` remembers a
/// creation failure so later copies go straight to OSC 52.
static CLIPBOARD: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();

fn clipboard() -> &'static Mutex<Option<arboard::Clipboard>> {
    CLIPBOARD.get_or_init(|| Mutex::new(arboard::Clipboard::new().ok()))
}

/// Whether a desktop clipboard is reachable at all. On Linux with
/// neither `DISPLAY` nor `WAYLAND_DISPLAY` set (an SSH session), arboard
/// cannot work and OSC 52 is used directly.
fn desktop_available(display: Option<&str>, wayland: Option<&str>) -> bool {
    if cfg!(target_os = "linux") {
        display.is_some_and(|value| !value.is_empty())
            || wayland.is_some_and(|value| !value.is_empty())
    } else {
        true
    }
}

fn desktop_available_now() -> bool {
    desktop_available(
        std::env::var("DISPLAY").ok().as_deref(),
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
    )
}

/// Wraps an OSC 52 sequence in tmux passthrough when inside tmux:
/// `\x1bPtmux;\x1b<sequence with ESC doubled>\x1b\\`.
fn osc52_sequence(text: &str, in_tmux: bool) -> String {
    let sequence = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
    if in_tmux {
        let doubled = sequence.replace('\x1b', "\x1b\x1b");
        format!("\x1bPtmux;{doubled}\x1b\\")
    } else {
        sequence
    }
}

/// Copies `text`, falling back to OSC 52 when the desktop clipboard fails.
#[must_use]
pub(crate) fn copy(text: &str) -> CopyOutcome {
    if desktop_available_now() {
        if let Ok(mut guard) = clipboard().lock() {
            if let Some(instance) = guard.as_mut() {
                if instance.set_text(text.to_owned()).is_ok() {
                    return CopyOutcome::Written;
                }
            }
        }
    }
    let sequence = osc52_sequence(text, std::env::var_os("TMUX").is_some());
    let mut stdout = std::io::stdout();
    match stdout
        .write_all(sequence.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => CopyOutcome::Unconfirmed,
        Err(error) => CopyOutcome::Unavailable(error.to_string()),
    }
}

/// Reads text from the desktop clipboard; there is no portable terminal read.
#[must_use]
pub(crate) fn paste() -> Option<String> {
    if !desktop_available_now() {
        return None;
    }
    let mut guard = clipboard().lock().ok()?;
    guard.as_mut()?.get_text().ok()
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, byte)| {
            acc | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(TABLE[(value >> (18 - 6 * index)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("ünï".as_bytes()), "w7xuw68=");
    }

    #[test]
    fn tmux_wrapping_doubles_escapes_and_wraps_the_sequence() {
        let plain = osc52_sequence("foo", false);
        assert!(plain.starts_with("\x1b]52;c;"), "{plain:?}");
        let wrapped = osc52_sequence("foo", true);
        assert!(
            wrapped.starts_with("\x1bPtmux;\x1b\x1b]52;c;"),
            "{wrapped:?}"
        );
        assert!(wrapped.ends_with("\x1b\\"), "{wrapped:?}");
    }

    #[test]
    fn an_ssh_session_without_a_display_skips_the_desktop_clipboard() {
        if cfg!(target_os = "linux") {
            assert!(!desktop_available(None, None));
            assert!(!desktop_available(Some(""), Some("")));
            assert!(desktop_available(Some(":0"), None));
            assert!(desktop_available(None, Some("wayland-1")));
        } else {
            assert!(desktop_available(None, None));
        }
    }
}
