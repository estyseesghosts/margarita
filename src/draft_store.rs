//! Portable, revisioned draft records for Margarita's reader scope.
//!
//! Persistence lives in the shared core's redb store. This module only builds
//! the qualified scope and the records the core contracts accept; it keeps no
//! second copy of composer text and never writes to the user's OpenCode state.

use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use client_core::draft_recovery::DraftOrigin;
use client_core::draft_recovery::DraftScope;
use identity::SessionKey;
use storage_redb::DraftRecord;
use storage_redb::SubmissionRecord;

/// This reader's stable name. Core length-prefixes it into the storage key,
/// so one client cannot clear or overwrite another client's draft of the
/// same session, whatever characters the names carry.
const READER: &str = "margarita";

/// The storage scope of one session for this reader.
#[must_use]
pub(crate) fn scope(session: &SessionKey) -> DraftScope {
    DraftScope::new(
        session.clone(),
        DraftOrigin::reader(READER).expect("static reader name is valid"),
    )
}

fn timestamp_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// An unsent draft. The revision comes from the storage worker at edit time,
/// never from the clock, so a delayed older write is rejected as stale.
#[must_use]
pub(crate) fn draft_record(text: &str, revision: u64) -> DraftRecord {
    DraftRecord {
        text: text.to_owned(),
        updated_ms: timestamp_ms(),
        revision,
        attachments: Vec::new(),
        agents: Vec::new(),
        removed: false,
        recalled_files: Vec::new(),
    }
}

/// A prompt handed to the server whose outcome is not yet settled. The
/// operation comes from the prepared core command and is unique within a run;
/// the revision is unique across restarts.
#[must_use]
pub(crate) fn submission_record(text: &str, revision: u64, operation: u64) -> SubmissionRecord {
    SubmissionRecord {
        revision,
        operation,
        text: text.to_owned(),
        updated_ms: timestamp_ms(),
        attachments: Vec::new(),
        agents: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use client_core::draft_recovery::decide_recovery;
    use client_core::draft_recovery::ComposerCapture;
    use client_core::draft_recovery::DraftOrigin;
    use client_core::draft_recovery::Recovery;
    use client_core::draft_recovery::StoredComposer;
    use client_core::ComposerContent;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    use super::draft_record;
    use super::scope;
    use super::submission_record;

    fn session(name: &str) -> SessionKey {
        SessionKey::new(
            ServerId::new(),
            SessionId::try_new(name).expect("valid session id"),
        )
    }

    #[test]
    fn reader_scope_is_qualified_and_distinct_from_desktop() {
        let session = session("ses_a");
        let scope = scope(&session);
        assert!(
            scope.key().contains("margarita") && scope.key().ends_with("ses_a"),
            "the reader name qualifies the storage key: {:?}",
            scope.key()
        );
        assert_eq!(scope.session().session().as_str(), "ses_a");
        let desktop = client_core::draft_recovery::DraftScope::new(session, DraftOrigin::Desktop);
        assert_ne!(
            scope.key(),
            desktop.key(),
            "reader drafts must not collide with desktop drafts of the same session"
        );
    }

    #[test]
    fn records_keep_revision_identity_without_storing_attachment_bytes() {
        let draft = draft_record("unsent 文字", 42);
        assert_eq!(draft.text, "unsent 文字");
        assert_eq!(draft.revision, 42);
        assert!(draft.attachments.is_empty());
        assert!(!draft.removed);
        let sent = submission_record("sent once", 7, 9);
        assert_eq!(sent.text, "sent once");
        assert_eq!(sent.revision, 7);
        assert_eq!(sent.operation, 9);
        assert!(sent.attachments.is_empty());
    }

    #[test]
    fn recovery_restores_unsent_text_but_never_resends_an_unconfirmed_prompt() {
        let session = session("ses_a");
        let empty = String::new();
        let captured = ComposerCapture::new(session.clone(), 1, &empty);
        let now = ComposerCapture::new(session.clone(), 1, &empty);
        let stored = StoredComposer {
            draft: Some(draft_record("unsent", 5)),
            submissions: vec![],
        };
        let recovery =
            decide_recovery(stored, &captured, &now, ComposerContent::Empty, &[], |_| {
                false
            });
        match recovery {
            Recovery::Restore(record) => {
                assert_eq!(record.text, "unsent");
                assert_eq!(record.revision, 5);
            }
            other => panic!("expected an unsent draft to be restored, got {other:?}"),
        }

        let orphan = StoredComposer {
            draft: None,
            submissions: vec![submission_record("sent once", 7, 9)],
        };
        let review = decide_recovery(
            orphan.clone(),
            &captured,
            &now,
            ComposerContent::Empty,
            &[],
            |_| false,
        );
        match review {
            Recovery::RequiresReview(record) => {
                assert_eq!(record.text, "sent once");
                assert_eq!(record.operation, 9);
            }
            other => {
                panic!("an unconfirmed send must come back for review, not be resent: {other:?}")
            }
        }
        let confirmed = decide_recovery(
            orphan.clone(),
            &captured,
            &now,
            ComposerContent::Empty,
            &[],
            |_| true,
        );
        assert!(
            matches!(confirmed, Recovery::AlreadyConfirmed(_)),
            "a send already in the transcript must be settled, not restored"
        );
        let awaiting = decide_recovery(
            orphan,
            &captured,
            &now,
            ComposerContent::Empty,
            &[7],
            |_| false,
        );
        assert_eq!(
            awaiting,
            Recovery::Nothing,
            "a send still running in this process is not an orphan"
        );
    }

    #[test]
    fn recovery_leaves_composer_untouched_when_it_changed_during_the_read() {
        let session = session("ses_a");
        let empty = String::new();
        let captured = ComposerCapture::new(session.clone(), 1, &empty);
        let typed = String::from("typed while loading");
        let now = ComposerCapture::new(session, 1, &typed);
        let stored = StoredComposer {
            draft: Some(draft_record("unsent", 5)),
            submissions: vec![],
        };
        let recovery = decide_recovery(
            stored,
            &captured,
            &now,
            ComposerContent::HasText,
            &[],
            |_| false,
        );
        assert_eq!(
            recovery,
            Recovery::KeepCurrent,
            "edits made while the storage read ran must never be overwritten"
        );
    }
}
