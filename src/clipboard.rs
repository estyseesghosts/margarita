//! Clipboard writes and reads, in the reference order: the desktop
//! clipboard first, then the terminal's OSC 52 channel, which has no
//! acknowledgement and so is never reported as a confirmed copy.
//!
//! On Linux the desktop clipboard content is hosted by the process, so
//! one `arboard::Clipboard` stays alive for the program's lifetime; a
//! dropped instance would take the copied text with it.

use std::io::Write;
use std::path::PathBuf;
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
    let sequence = format!("\x1b]52;c;{}\x07", crate::base64::encode(text.as_bytes()));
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

/// Reads the file list from the desktop clipboard, empty when it names none.
///
/// Desktops publish copied files as `text/uri-list`, which arboard reads on
/// X11 and Wayland. A clipboard that only carries text returns nothing here,
/// and the caller falls back to the text. Image payloads are not readable:
/// this build disables arboard's image support.
#[must_use]
pub(crate) fn files() -> Vec<PathBuf> {
    if !desktop_available_now() {
        return Vec::new();
    }
    let Ok(mut guard) = clipboard().lock() else {
        return Vec::new();
    };
    let Some(instance) = guard.as_mut() else {
        return Vec::new();
    };
    instance.get().file_list().unwrap_or_default()
}

/// The one existing local file a clipboard text line names, if any.
///
/// Some terminals and file managers copy a path as text instead of a file
/// list. Only a single non-empty line that resolves to an existing file
/// counts; anything else is ordinary text and pastes as text.
#[must_use]
pub(crate) fn existing_file(text: &str) -> Option<PathBuf> {
    let line = text.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.contains(['\n', '\r']) {
        return None;
    }
    let path = PathBuf::from(line);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn existing_file_recognizes_one_real_path_line() {
        let directory = tempfile::tempdir().expect("scratch directory");
        let path = directory.path().join("pixel.png");
        std::fs::write(&path, b"png").expect("write the fixture file");
        let shown = path.to_string_lossy().into_owned();
        assert_eq!(existing_file(&shown), Some(path.clone()));
        assert_eq!(existing_file(&format!("{shown}\n")), Some(path));
        assert_eq!(existing_file("not a path"), None);
        assert_eq!(existing_file(""), None);
        assert_eq!(
            existing_file(&format!("{shown}\n{shown}")),
            None,
            "a multi-line paste is text, never a path"
        );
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
