//! The Margarita terminal client: argument parsing, server startup, and the
//! terminal loop shared by the marg and margarita executables.

mod app;
mod base64;
mod catalog;
mod changes;
mod cli;
mod clipboard;
mod completion;
mod config;
mod draft_store;
mod editor;
mod export;
mod footer;
mod goal;
mod goal_echo;
mod help;
mod history;
mod jobs;
mod local_extension;
mod log;
mod model_defaults;
mod plan;
mod print;
mod question;
mod queues;
mod requests;
mod review;
mod rewind;
mod selection;
mod service;
mod session_overview;
mod signals;
mod startup;

mod entry;
#[cfg(test)]
use entry::combine_run_and_shutdown;
#[cfg(test)]
use entry::credential_from_password;
#[cfg(test)]
use entry::primary_is_remote;
#[cfg(test)]
use entry::push_keyboard_enhancement;
pub use entry::run;
pub(crate) use entry::state_directory;
#[cfg(test)]
use entry::TerminalGuard;
#[cfg(test)]
use entry::PRINT_UNSUPPORTED_MESSAGE;
#[cfg(test)]
mod tests {
    use super::combine_run_and_shutdown;
    use super::credential_from_password;
    use super::primary_is_remote;
    use super::push_keyboard_enhancement;
    use super::TerminalGuard;
    use super::PRINT_UNSUPPORTED_MESSAGE;
    use client_core::ServerLocality;
    use crossterm::event::DisableBracketedPaste;
    use crossterm::event::DisableMouseCapture;
    use profiles::Credential;
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::io;
    use std::rc::Rc;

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
    fn the_terminal_guard_restores_the_terminal_on_drop() {
        let restored = Rc::new(Cell::new(false));
        let flag = restored.clone();
        let written = Rc::new(RefCell::new(Vec::new()));
        let guard = TerminalGuard {
            writer: SharedWriter(written.clone()),
            enhanced: true,
            restore: Some(Box::new(move || flag.set(true))),
        };
        drop(guard);
        let mut expected: Vec<u8> = Vec::new();
        crossterm::execute!(
            expected,
            crossterm::event::PopKeyboardEnhancementFlags,
            DisableMouseCapture,
            DisableBracketedPaste
        )
        .expect("expected sequences encode");
        assert_eq!(*written.borrow(), expected, "teardown sequences in order");
        assert!(restored.get(), "the restore hook ran on drop");
    }

    struct FailingFlushWriter(Rc<RefCell<Vec<u8>>>);

    impl io::Write for FailingFlushWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush refused"))
        }
    }

    #[test]
    fn a_failed_keyboard_push_flush_still_pops_on_drop() {
        let written = Rc::new(RefCell::new(Vec::new()));
        let mut guard = TerminalGuard {
            writer: FailingFlushWriter(written.clone()),
            enhanced: false,
            restore: None,
        };
        let result = push_keyboard_enhancement(&mut guard);
        assert!(result.is_err(), "the flush failure propagates");
        assert!(guard.enhanced, "the attempt is recorded before writing");
        drop(guard);
        let mut expected: Vec<u8> = Vec::new();
        crossterm::execute!(
            expected,
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
            ),
            crossterm::event::PopKeyboardEnhancementFlags,
            DisableMouseCapture,
            DisableBracketedPaste
        )
        .expect("expected sequences encode");
        assert_eq!(
            *written.borrow(),
            expected,
            "drop pops the flags the failed push may have landed"
        );
    }

    #[test]
    fn a_shutdown_error_survives_an_already_failed_run() {
        let (result, shutdown_error) = combine_run_and_shutdown::<Vec<String>>(
            Err(anyhow::anyhow!("run failed")),
            Err(anyhow::anyhow!("shutdown failed")),
        );
        assert_eq!(
            result.expect_err("the run error stays primary").to_string(),
            "run failed"
        );
        assert_eq!(
            shutdown_error
                .expect("the shutdown error is kept")
                .to_string(),
            "shutdown failed"
        );
        let (result, shutdown_error) = combine_run_and_shutdown::<Vec<String>>(
            Ok(()),
            Err(anyhow::anyhow!("shutdown failed")),
        );
        assert_eq!(
            result
                .expect_err("a lone shutdown failure is the result")
                .to_string(),
            "shutdown failed"
        );
        assert!(shutdown_error.is_none());
        let (result, shutdown_error) =
            combine_run_and_shutdown::<Vec<String>>(Ok(()), Ok(Vec::new()));
        assert!(result.is_ok());
        assert!(shutdown_error.is_none());
    }

    #[test]
    fn env_credential_shape_applies_to_extras() {
        assert_eq!(credential_from_password(None, None), None);
        let credential = credential_from_password(Some("secret".to_owned()), None)
            .expect("a password names a credential");
        match credential {
            Credential::Basic { username, password } => {
                assert_eq!(username, "opencode");
                assert_eq!(password.expose(), "secret");
            }
            other => panic!("expected basic credential, got {other:?}"),
        }
        let named = credential_from_password(Some("secret".to_owned()), Some("alice".to_owned()))
            .expect("a password names a credential");
        match named {
            Credential::Basic { username, .. } => assert_eq!(username, "alice"),
            other => panic!("expected basic credential, got {other:?}"),
        }
    }

    #[test]
    fn print_refusal_names_the_omitted_flag() {
        assert!(PRINT_UNSUPPORTED_MESSAGE.contains("not supported"));
        assert!(PRINT_UNSUPPORTED_MESSAGE.contains("omit --print"));
    }

    #[test]
    fn only_a_remote_primary_forces_remote_semantics() {
        assert!(primary_is_remote(ServerLocality::Remote));
        assert!(!primary_is_remote(ServerLocality::Local));
    }
}
