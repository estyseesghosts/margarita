//! Clipboard writes and reads, in the reference order: the desktop
//! clipboard first, then the terminal's OSC 52 channel, which has no
//! acknowledgement and so is never reported as a confirmed copy.

use std::io::Write;

/// What a copy actually achieved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CopyOutcome {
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
    pub fn notice(&self, label: &str) -> String {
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

/// Copies `text`, falling back to OSC 52 when the desktop clipboard fails.
#[must_use]
pub fn copy(text: &str) -> CopyOutcome {
    if arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_owned()))
        .is_ok()
    {
        return CopyOutcome::Written;
    }
    let sequence = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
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
pub fn paste() -> Option<String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.get_text())
        .ok()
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
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("ünï".as_bytes()), "w7xuw68=");
    }
}
