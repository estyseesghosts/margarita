//! Unix signal handling for terminal teardown and suspend/resume.
//!
//! SIGTERM and SIGHUP restore the terminal the same way `TerminalGuard`
//! does on a normal exit and leave the event loop through its graceful
//! shutdown path. SIGTSTP restores the terminal, stops the process, and
//! SIGCONT sets the terminal up again for a full redraw. Signal handling
//! is compiled only on Unix; other platforms keep no signal code.

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::raw::c_int;

#[cfg(unix)]
use crossterm::event::EnableBracketedPaste;
#[cfg(unix)]
use crossterm::event::EnableMouseCapture;
#[cfg(unix)]
use crossterm::event::KeyboardEnhancementFlags;
#[cfg(unix)]
use crossterm::event::PushKeyboardEnhancementFlags;
#[cfg(unix)]
use crossterm::terminal::EnterAlternateScreen;
#[cfg(unix)]
use tokio::signal::unix::signal;
#[cfg(unix)]
use tokio::signal::unix::Signal;
#[cfg(unix)]
use tokio::signal::unix::SignalKind;

#[cfg(any(target_os = "linux", target_os = "android"))]
const SIGTSTP: c_int = 20;
#[cfg(any(target_os = "linux", target_os = "android"))]
const SIGCONT: c_int = 18;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const SIGTSTP: c_int = 18;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const SIGCONT: c_int = 19;
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
const SIGTSTP: c_int = 20;
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
const SIGCONT: c_int = 18;

/// One signal the event loop reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignalEvent {
    /// SIGTERM: restore the terminal and leave through the normal shutdown path.
    Terminate,
    /// SIGHUP: same as SIGTERM.
    Hangup,
    /// SIGTSTP: restore the terminal, suspend, and set it up again on SIGCONT.
    Suspend,
    /// SIGCONT: set the terminal up again and redraw everything.
    Resume,
}

/// Installed signal streams plus the keyboard-enhancement state needed to
/// restore the terminal exactly as startup configured it.
#[cfg(unix)]
pub(crate) struct TerminalSignals {
    terminate: Signal,
    hangup: Signal,
    tstp: Signal,
    cont: Signal,
    enhanced: bool,
}

#[cfg(not(unix))]
pub(crate) enum TerminalSignals {}

#[cfg(unix)]
impl TerminalSignals {
    /// Registers SIGTERM, SIGHUP, SIGTSTP, and SIGCONT.
    pub(crate) fn install(enhanced: bool) -> io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
            tstp: signal(SignalKind::from_raw(SIGTSTP))?,
            cont: signal(SignalKind::from_raw(SIGCONT))?,
            enhanced,
        })
    }

    /// Whether startup pushed keyboard-enhancement flags.
    #[must_use]
    pub(crate) fn enhanced(&self) -> bool {
        self.enhanced
    }

    /// Waits for the next signal event.
    pub(crate) async fn next(&mut self) -> SignalEvent {
        tokio::select! {
            _ = self.terminate.recv() => SignalEvent::Terminate,
            _ = self.hangup.recv() => SignalEvent::Hangup,
            _ = self.tstp.recv() => SignalEvent::Suspend,
            _ = self.cont.recv() => SignalEvent::Resume,
        }
    }
}

/// Restores the terminal to the state `TerminalGuard` leaves on exit.
#[cfg(unix)]
pub(crate) fn restore_stdout(enhanced: bool) {
    crate::entry::restore_terminal(&mut io::stdout(), enhanced, || {
        // Restoration runs during teardown, where there is no caller to report a failure to.
        drop(ratatui::try_restore());
    });
}

/// Re-enters raw mode and the alternate screen after a suspend, matching
/// the setup `run_terminal` performs at startup.
#[cfg(unix)]
pub(crate) fn setup_stdout(enhanced: bool) -> io::Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = io::stdout();
    crossterm::execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    if enhanced {
        crossterm::execute!(
            stdout,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    Ok(())
}

/// Really suspends this process. SIGSTOP cannot be caught or ignored, so
/// sending it to ourselves is the only way to stop without an unsafe call.
/// Returns once the process runs again. An error means it never stopped, so
/// no SIGCONT will follow and the caller must set the terminal up itself.
#[cfg(unix)]
pub(crate) fn suspend_process() -> io::Result<()> {
    suspend_with("kill")
}

/// Sends SIGSTOP to this process with the `kill` program named by `program`.
#[cfg(unix)]
fn suspend_with(program: &str) -> io::Result<()> {
    let status = std::process::Command::new(program)
        .arg("-s")
        .arg("STOP")
        .arg(std::process::id().to_string())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} failed: {status}")))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::io;
    use std::rc::Rc;

    use crossterm::event::DisableBracketedPaste;
    use crossterm::event::DisableMouseCapture;

    struct SharedWriter(Rc<RefCell<Vec<u8>>>);

    impl io::Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_suspend_is_reported() {
        // `false` accepts the arguments, sends nothing and exits with 1.
        assert!(super::suspend_with("false").is_err());
        assert!(super::suspend_with("/nonexistent/kill").is_err());
    }

    #[test]
    fn the_signal_restore_writes_the_guard_teardown_sequences() {
        let restored = Rc::new(Cell::new(false));
        let flag = restored.clone();
        let written = Rc::new(RefCell::new(Vec::new()));
        crate::entry::restore_terminal(&mut SharedWriter(written.clone()), true, move || {
            flag.set(true)
        });
        let mut expected: Vec<u8> = Vec::new();
        crossterm::execute!(
            expected,
            crossterm::event::PopKeyboardEnhancementFlags,
            DisableMouseCapture,
            DisableBracketedPaste
        )
        .expect("expected sequences encode");
        assert_eq!(*written.borrow(), expected, "teardown sequences in order");
        assert!(restored.get(), "the ratatui restore hook ran");
    }
}
