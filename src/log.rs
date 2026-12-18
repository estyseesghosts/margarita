//! Append-only Margarita diagnostic log (`margarita.log` in the state
//! directory), capped at 1 MiB with one rotated generation.
//!
//! Logging must never fail the app: every I/O error is ignored. Callers
//! must not pass prompt text, draft text, file contents, credentials or
//! tokens — operation kinds, session ids and error messages only.
//!
//! Rotation is serialized by an in-process lock and by an exclusive
//! file lock on `margarita.log.lock` beside the log, so concurrent
//! appends from this process's threads and from other Margarita
//! processes cannot interleave a check, a rename and a write. If the
//! lock file cannot be taken, logging proceeds under the in-process
//! lock alone rather than failing. The first I/O failure in a
//! process is reported once on stderr; later failures stay silent so
//! a broken log directory cannot flood the terminal either.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// Rotate once the log grows past this size.
const MAX_LOG_BYTES: u64 = 1_000_000;

/// Appends one timestamped line to `<state dir>/margarita.log`.
pub(crate) fn append(line: &str) {
    let Ok(directory) = crate::state_directory() else {
        return;
    };
    append_to(&directory, line);
}

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// True once a log failure has been reported on stderr in this
/// process, so only the first one speaks.
static LOG_FAILURE_REPORTED: AtomicBool = AtomicBool::new(false);

fn note_log_failure(operation: &str, error: &std::io::Error) {
    if !LOG_FAILURE_REPORTED.swap(true, Ordering::Relaxed) {
        eprintln!("margarita: logging failed during {operation}: {error}");
    }
}

/// Takes the cross-process lock beside the log, when the lock file
/// can be opened and locked. Logging proceeds without it otherwise:
/// the in-process lock still serializes this process, and a
/// diagnostic line is worth more than a refused write.
fn acquire_cross_process_lock(directory: &Path) -> Option<std::fs::File> {
    use fs2::FileExt;

    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(directory.join("margarita.log.lock"))
        .ok()?;
    file.lock_exclusive().ok()?;
    Some(file)
}

/// Replaces the rotated generation with the oversized log.
fn rotate_log(path: &Path, rotated: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(rotated) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    std::fs::rename(path, rotated)
}

/// Appends `line`, returning whether it reached the log file.
fn append_to(directory: &Path, line: &str) -> bool {
    // A poisoned lock means a previous logging thread panicked
    // mid-write; logging must continue regardless, hence the recovery.
    let _guard = LOG_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _cross_process = acquire_cross_process_lock(directory);
    let path = directory.join("margarita.log");
    if let Ok(metadata) = std::fs::metadata(&path) {
        if metadata.len() > MAX_LOG_BYTES {
            let rotated = directory.join("margarita.log.1");
            if let Err(error) = rotate_log(&path, &rotated) {
                note_log_failure("rotation", &error);
            }
        }
    }
    let mut file = match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(file) => file,
        Err(error) => {
            note_log_failure("open", &error);
            return false;
        }
    };
    match writeln!(file, "[{}] {line}", timestamp()) {
        Ok(()) => true,
        Err(error) => {
            note_log_failure("write", &error);
            false
        }
    }
}

/// UTC `YYYY-MM-DD HH:MM:SS` from the wall clock (no clock dependency).
fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let days = (secs / 86_400) as i64;
    let within_day = secs % 86_400;
    // Civil-from-days algorithm (Howard Hinnant).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    if month <= 2 {
        year += 1;
    }
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        within_day / 3600,
        within_day % 3600 / 60,
        within_day % 60,
    )
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::append_to;

    #[test]
    fn append_writes_a_timestamped_line() {
        let directory = tempfile::tempdir().expect("temp state");
        append_to(directory.path(), "operation task failed: boom");
        let text =
            std::fs::read_to_string(directory.path().join("margarita.log")).expect("log file");
        assert!(text.contains("operation task failed: boom"), "{text}");
        assert!(text.starts_with('['), "timestamp precedes the line: {text}");
    }

    #[test]
    fn concurrent_appends_from_threads_do_not_lose_lines() {
        let directory = tempfile::tempdir().expect("temp state");
        let path = directory.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|thread| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for index in 0..20 {
                        append_to(&path, &format!("marker-{thread}-{index}"));
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("logging thread");
        }
        let text = std::fs::read_to_string(path.join("margarita.log")).expect("log file");
        for thread in 0..8 {
            for index in 0..20 {
                assert!(text.contains(&format!("marker-{thread}-{index}")), "{text}");
            }
        }
    }
    #[test]
    fn an_unwritable_log_directory_is_reported_not_silently_dropped() {
        let directory = tempfile::tempdir().expect("temp state");
        let not_a_directory = directory.path().join("plain-file");
        std::fs::write(&not_a_directory, b"x").expect("seed file");
        assert!(!append_to(&not_a_directory, "lost line"));
        assert!(
            super::LOG_FAILURE_REPORTED.load(std::sync::atomic::Ordering::Relaxed),
            "the first failure is reported on stderr instead of vanishing"
        );
    }

    #[test]
    fn append_waits_for_the_cross_process_lock() {
        use fs2::FileExt as _;

        let directory = tempfile::tempdir().expect("temp state");
        let path = directory.path().to_path_buf();
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path.join("margarita.log.lock"))
            .expect("lock file");
        lock_file.lock_exclusive().expect("take the lock");
        let (sender, receiver) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let written = append_to(&path, "behind the lock");
            let _ = sender.send(written);
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "append waits while another holder has the file lock"
        );
        drop(lock_file);
        assert!(receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("append finished after the lock released"));
        writer.join().expect("writer thread");
    }

    #[test]
    fn a_blocked_rotation_still_writes_the_line() {
        let directory = tempfile::tempdir().expect("temp state");
        let path = directory.path().join("margarita.log");
        {
            let mut file = std::fs::File::create(&path).expect("seed log");
            file.write_all(&vec![b'x'; 1_000_001]).expect("seed bytes");
        }
        let rotated = directory.path().join("margarita.log.1");
        std::fs::create_dir(&rotated).expect("rotated directory");
        std::fs::write(rotated.join("child"), b"x").expect("seed child");
        assert!(append_to(directory.path(), "still written"));
        let text = std::fs::read_to_string(&path).expect("log file");
        assert!(text.contains("still written"), "{text}");
    }

    #[test]
    fn append_rotates_an_oversized_log() {
        let directory = tempfile::tempdir().expect("temp state");
        let path = directory.path().join("margarita.log");
        {
            let mut file = std::fs::File::create(&path).expect("seed log");
            file.write_all(&vec![b'x'; 1_000_001]).expect("seed bytes");
        }
        append_to(directory.path(), "fresh line");
        let rotated =
            std::fs::read_to_string(directory.path().join("margarita.log.1")).expect("rotated");
        assert_eq!(rotated.len(), 1_000_001);
        let fresh = std::fs::read_to_string(&path).expect("new log");
        assert!(fresh.contains("fresh line"), "{fresh}");
        assert!(!fresh.contains("xxxxx"), "{fresh}");
    }
}
