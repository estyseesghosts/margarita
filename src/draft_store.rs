//! Portable, revisioned draft records for Margarita's reader scope.
//!
//! Persistence lives in the shared core's redb store. This module only builds
//! the qualified scope and the records the core contracts accept; it keeps no
//! second copy of composer text and never writes to the user's OpenCode state.

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use client_core::attachment::admit_bytes;
use client_core::attachment::AdmissionError;
use client_core::attachment::Admitted;
use client_core::draft_recovery::DraftOrigin;
use client_core::draft_recovery::DraftScope;
use harness_api::PromptFileAttachment;
use harness_api::PromptPolicy;
use identity::SessionKey;
use serde::Deserialize;
use serde::Serialize;
use storage_redb::AttachmentDescriptor;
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
pub(crate) fn draft_record(
    text: &str,
    revision: u64,
    attachments: Vec<AttachmentDescriptor>,
) -> DraftRecord {
    DraftRecord {
        text: text.to_owned(),
        updated_ms: timestamp_ms(),
        revision,
        attachments,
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

/// Total admitted bytes under which one draft's attachments are embedded.
///
/// At or over it the entry keeps only path references, so one huge draft
/// cannot turn the cache into a copy of the composer.
pub(crate) const INLINE_DRAFT_LIMIT: usize = 2 * 1024 * 1024;

/// The attachment cache is evicted down to this total size.
pub(crate) const CACHE_SIZE_CAP: u64 = 64 * 1024 * 1024;

/// Entries older than this are evicted whatever their size.
pub(crate) const CACHE_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

const MANIFEST: &str = "draft.json";

/// The current time in milliseconds since the epoch; zero when the clock is
/// before it, which every age check treats as expired.
pub(crate) fn now_ms() -> i64 {
    timestamp_ms()
}

/// One attachment that passed admission: sniffed, bounded by the harness's
/// reported policy, and ready to be persisted with its draft.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AdmittedAttachment {
    name: String,
    mime: String,
    /// The reference the attachment arrived with.
    uri: String,
    payload: Vec<u8>,
}

#[allow(
    dead_code,
    reason = "no composer key adds attachments yet; admission is exercised by tests"
)]
impl AdmittedAttachment {
    /// Display name, never a local path by itself.
    #[must_use]
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Sniffed MIME type.
    #[must_use]
    pub(crate) fn mime(&self) -> &str {
        &self.mime
    }

    /// Payload length in bytes.
    #[must_use]
    pub(crate) fn bytes(&self) -> u64 {
        u64::try_from(self.payload.len()).unwrap_or(u64::MAX)
    }

    /// The descriptor the draft record keeps.
    fn descriptor(&self) -> AttachmentDescriptor {
        AttachmentDescriptor {
            name: self.name.clone(),
            mime: self.mime.clone(),
            bytes: self.bytes(),
        }
    }
}

/// What one admission accepted, with the kinds it actually saw.
#[allow(
    dead_code,
    reason = "no composer key adds attachments yet; admission is exercised by tests"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AttachmentAdmission {
    attachments: Vec<AdmittedAttachment>,
}

#[allow(
    dead_code,
    reason = "no composer key adds attachments yet; admission is exercised by tests"
)]
impl AttachmentAdmission {
    /// The admitted attachments, in input order.
    #[must_use]
    pub(crate) fn attachments(&self) -> &[AdmittedAttachment] {
        &self.attachments
    }

    /// The admitted MIME kinds, unique and in first-seen order. A kind is
    /// only ever what the sniffer returned, never a guess from a name.
    #[must_use]
    pub(crate) fn kinds(&self) -> Vec<String> {
        let mut kinds: Vec<String> = Vec::new();
        for attachment in &self.attachments {
            if !kinds.contains(&attachment.mime) {
                kinds.push(attachment.mime.clone());
            }
        }
        kinds
    }

    /// One line naming how many were admitted and of which kinds.
    #[must_use]
    pub(crate) fn summary(&self) -> String {
        match self.attachments.len() {
            0 => "no attachments".to_owned(),
            1 => format!("1 file: {}", self.kinds().join(", ")),
            count => format!("{count} files: {}", self.kinds().join(", ")),
        }
    }
}

/// Why a chosen file was refused before it became a draft attachment.
#[allow(
    dead_code,
    reason = "no composer key adds attachments yet; admission is exercised by tests"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AttachmentRefusal {
    /// The payload could not be read from its URI.
    Unreadable {
        /// Display name.
        name: String,
        /// Short explanation safe to show in the composer.
        detail: String,
    },
    /// The payload failed sniffing or the connected harness's policy.
    Refused {
        /// Display name.
        name: String,
        /// The sniffer's own reason, which names the limit when oversize.
        reason: AdmissionError,
    },
}

impl std::fmt::Display for AttachmentRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable { name, detail } => {
                write!(formatter, "{name} could not be read: {detail}")
            }
            Self::Refused { name, reason } => write!(formatter, "{name} was refused: {reason}"),
        }
    }
}

impl std::error::Error for AttachmentRefusal {}

/// Admits chosen files against the connected harness's reported policy.
///
/// Each payload is read from its URI, sniffed, and checked against the byte
/// limit and admitted kinds before anything is kept. The returned summary
/// reports only the kinds the sniffer proved.
///
/// # Errors
///
/// Returns [`AttachmentRefusal::Unreadable`] for a URI this build cannot read
/// and [`AttachmentRefusal::Refused`] for an empty, oversize, mismatched or
/// unadmitted payload. The reason's own text names the limit when oversize.
#[allow(
    dead_code,
    reason = "no composer key adds attachments yet; admission is exercised by tests"
)]
pub(crate) fn admit(
    files: &[PromptFileAttachment],
    policy: PromptPolicy,
) -> Result<AttachmentAdmission, AttachmentRefusal> {
    let mut attachments = Vec::with_capacity(files.len());
    for file in files {
        let (name, payload) = read_attachment(file)?;
        let admitted =
            admit_bytes(&name, &payload, policy).map_err(|reason| AttachmentRefusal::Refused {
                name: name.clone(),
                reason,
            })?;
        let mime = match admitted {
            Admitted::Image(kind) => kind.mime().to_owned(),
            Admitted::File(mime) => mime.to_owned(),
            _ => "unknown".to_owned(),
        };
        attachments.push(AdmittedAttachment {
            name,
            mime,
            uri: file.uri.clone(),
            payload,
        });
    }
    Ok(AttachmentAdmission { attachments })
}

/// Reads one attachment's bytes and display name from its URI.
#[allow(
    dead_code,
    reason = "no composer key adds attachments yet; admission is exercised by tests"
)]
fn read_attachment(file: &PromptFileAttachment) -> Result<(String, Vec<u8>), AttachmentRefusal> {
    if file.uri.starts_with("data:") {
        return match data_uri_payload(&file.uri) {
            Some(bytes) => Ok((attachment_name(file, "attachment"), bytes)),
            None => Err(AttachmentRefusal::Unreadable {
                name: attachment_name(file, "attachment"),
                detail: "the data URI is not base64 this build can decode".to_owned(),
            }),
        };
    }
    let path = local_path(&file.uri);
    let name = attachment_name(file, &path);
    let bytes = fs::read(&path).map_err(|error| AttachmentRefusal::Unreadable {
        name,
        detail: error.to_string(),
    })?;
    Ok((attachment_name(file, &path), bytes))
}

/// Decodes a `data:` URI's base64 payload, or `None` for anything else.
fn data_uri_payload(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.strip_prefix("data:")?;
    let (metadata, payload) = rest.split_once(',')?;
    if !metadata.split(';').any(|part| part == "base64") {
        return None;
    }
    crate::base64::decode(payload)
}

/// The local path a reference names: a `file://` URI or a plain path.
fn local_path(uri: &str) -> String {
    let path = uri.strip_prefix("file://").unwrap_or(uri);
    // `file:///C:/work` keeps its drive letter without the extra slash.
    if path.len() > 2 && path.starts_with('/') && path.as_bytes()[2] == b':' {
        path[1..].to_owned()
    } else {
        path.to_owned()
    }
}

/// A display name: the attachment's own, else the path's last component.
#[allow(
    dead_code,
    reason = "no composer key adds attachments yet; admission is exercised by tests"
)]
fn attachment_name(file: &PromptFileAttachment, fallback: &str) -> String {
    if let Some(name) = file.name.as_ref().filter(|name| !name.is_empty()) {
        return name.clone();
    }
    fallback
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("attachment")
        .to_owned()
}

/// One file in a cache entry.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct CachedFile {
    name: String,
    mime: String,
    bytes: u64,
    /// The reference a restore hands back when the entry is not inline.
    uri: String,
    /// The data URI a restore hands back when the entry is inline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inline: Option<String>,
}

/// One draft's persisted attachments.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct CachedDraft {
    /// The full scope key, re-checked on restore so a filename collision
    /// can never hand one session's attachments to another.
    scope: String,
    revision: u64,
    saved_ms: i64,
    inline: bool,
    total_bytes: u64,
    files: Vec<CachedFile>,
}

/// What one eviction pass removed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Eviction {
    /// Entries removed.
    pub entries: usize,
    /// Their total size in bytes.
    pub bytes: u64,
}

/// The bounded on-disk cache for unsent attachments.
///
/// The draft record itself carries only descriptors. Payloads live here, one
/// entry per draft scope, and every entry is replaceable and evictable: a
/// lost entry costs a re-attachment, never a corrupt draft.
#[derive(Clone, Debug)]
pub(crate) struct AttachmentStore {
    root: PathBuf,
}

impl AttachmentStore {
    /// Uses `root` as the cache directory; it is created on first write.
    #[must_use]
    pub(crate) fn open(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn entry(&self, scope: &DraftScope) -> PathBuf {
        self.root
            .join(format!("{:016x}", fnv1a64(scope.key().as_bytes())))
    }

    /// Persists one draft's admitted attachments and returns the descriptors
    /// its record keeps.
    ///
    /// Under [`INLINE_DRAFT_LIMIT`] the entry embeds the payloads as data URIs.
    /// At or over it the entry keeps only references: the original URI for a
    /// path source, and a sidecar file inside the entry for inline bytes.
    /// An empty set removes the entry.
    ///
    /// # Errors
    ///
    /// Returns the filesystem error when the entry cannot be written. A failed
    /// write leaves no manifest, so the entry is never restored half-written.
    pub(crate) fn persist(
        &self,
        scope: &DraftScope,
        revision: u64,
        admitted: &[AdmittedAttachment],
        saved_ms: i64,
    ) -> io::Result<Vec<AttachmentDescriptor>> {
        let entry = self.entry(scope);
        if admitted.is_empty() {
            match fs::remove_dir_all(&entry) {
                Ok(()) => return Ok(Vec::new()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(error) => return Err(error),
            }
        }
        let total_bytes: u64 = admitted.iter().map(AdmittedAttachment::bytes).sum();
        let inline = total_bytes < u64::try_from(INLINE_DRAFT_LIMIT).unwrap_or(u64::MAX);
        fs::create_dir_all(&entry)?;
        let mut files = Vec::with_capacity(admitted.len());
        for (index, attachment) in admitted.iter().enumerate() {
            let inline_uri = inline.then(|| {
                format!(
                    "data:{};base64,{}",
                    attachment.mime,
                    crate::base64::encode(&attachment.payload)
                )
            });
            let uri = if inline || !attachment.uri.starts_with("data:") {
                attachment.uri.clone()
            } else {
                // Inline bytes with no path of their own: the sidecar is the
                // path reference, and it lives and dies with the entry.
                let sidecar = format!("payload-{index}.bin");
                fs::write(entry.join(&sidecar), &attachment.payload)?;
                entry.join(&sidecar).to_string_lossy().into_owned()
            };
            files.push(CachedFile {
                name: attachment.name.clone(),
                mime: attachment.mime.clone(),
                bytes: attachment.bytes(),
                uri,
                inline: inline_uri,
            });
        }
        let cached = CachedDraft {
            scope: scope.key(),
            revision,
            saved_ms,
            inline,
            total_bytes,
            files,
        };
        let manifest = serde_json::to_vec(&cached).map_err(io::Error::other)?;
        let staging = entry.join(format!("{MANIFEST}.tmp"));
        fs::write(&staging, manifest)?;
        fs::rename(&staging, entry.join(MANIFEST))?;
        Ok(admitted
            .iter()
            .map(AdmittedAttachment::descriptor)
            .collect())
    }

    /// Restores and consumes one draft's attachments, at most once.
    ///
    /// Inline entries come back from their embedded bytes; reference entries
    /// are read back from the path the cache kept. A second restore finds
    /// nothing: the entry is removed only after the whole set is rebuilt, so a
    /// failed read keeps it for the next open.
    ///
    /// # Errors
    ///
    /// Returns the filesystem error when the entry exists but cannot be read,
    /// when a referenced payload is gone, or when the entry cannot be removed.
    /// A missing entry is `Ok(None)`, never an error.
    pub(crate) fn restore(
        &self,
        scope: &DraftScope,
    ) -> io::Result<Option<Vec<AdmittedAttachment>>> {
        let entry = self.entry(scope);
        let manifest = entry.join(MANIFEST);
        let bytes = match fs::read(&manifest) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let cached: CachedDraft = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if cached.scope != scope.key() {
            // A filename collision: leave the other draft's entry alone.
            return Ok(None);
        }
        let mut attachments = Vec::with_capacity(cached.files.len());
        for file in cached.files {
            let payload = match &file.inline {
                Some(inline) => data_uri_payload(inline).ok_or_else(|| {
                    io::Error::other(format!("{} has an undecodable payload", file.name))
                })?,
                None => fs::read(local_path(&file.uri)).map_err(|error| {
                    io::Error::other(format!("{} could not be re-read: {error}", file.name))
                })?,
            };
            attachments.push(AdmittedAttachment {
                name: file.name,
                mime: file.mime,
                uri: file.uri,
                payload,
            });
        }
        fs::remove_dir_all(&entry)?;
        Ok(Some(attachments))
    }

    /// Evicts expired entries, then the oldest entries while the cache is
    /// over [`CACHE_SIZE_CAP`]. A missing root is an empty cache.
    ///
    /// # Errors
    ///
    /// Returns the filesystem error when the root cannot be scanned or an
    /// entry cannot be removed.
    pub(crate) fn evict(&self, now_ms: i64) -> io::Result<Eviction> {
        self.evict_with(now_ms, CACHE_SIZE_CAP)
    }

    /// Eviction with an explicit size cap, so a test can prove the oldest
    /// entries go first without filling the disk.
    fn evict_with(&self, now_ms: i64, size_cap: u64) -> io::Result<Eviction> {
        let mut eviction = Eviction::default();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(eviction),
            Err(error) => return Err(error),
        };
        let mut kept: Vec<(i64, u64, PathBuf)> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let saved_ms = saved_ms(&path);
            let bytes = directory_bytes(&path)?;
            if now_ms.saturating_sub(saved_ms) > CACHE_MAX_AGE_MS {
                fs::remove_dir_all(&path)?;
                eviction.entries += 1;
                eviction.bytes = eviction.bytes.saturating_add(bytes);
            } else {
                kept.push((saved_ms, bytes, path));
            }
        }
        kept.sort_by_key(|(saved_ms, ..)| *saved_ms);
        let mut total: u64 = kept.iter().map(|(_, bytes, _)| *bytes).sum();
        for (_, bytes, path) in kept {
            if total <= size_cap {
                break;
            }
            fs::remove_dir_all(&path)?;
            total = total.saturating_sub(bytes);
            eviction.entries += 1;
            eviction.bytes = eviction.bytes.saturating_add(bytes);
        }
        Ok(eviction)
    }
}

/// The saved time of one entry: its manifest's, or zero when unreadable so a
/// damaged entry ages out instead of living forever.
fn saved_ms(entry: &Path) -> i64 {
    fs::read(entry.join(MANIFEST))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CachedDraft>(&bytes).ok())
        .map_or(0, |cached| cached.saved_ms)
}

/// Total bytes of the files in one entry directory, one level deep.
fn directory_bytes(entry: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for child in fs::read_dir(entry)? {
        let child = child?;
        let metadata = child.metadata()?;
        if metadata.is_dir() {
            total = total.saturating_add(directory_bytes(&child.path())?);
        } else {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
}

/// FNV-1a: a stable filename for a scope key. Collisions are detected by the
/// scope key stored inside the manifest, so this only needs to scatter well.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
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
    use std::fs;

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
        let draft = draft_record("unsent 文字", 42, Vec::new());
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
            draft: Some(draft_record("unsent", 5, Vec::new())),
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

    const PNG: &[u8] =
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x00\x00\x00\x00";

    fn policy(
        max: usize,
        kinds: &'static [harness_api::AttachmentKind],
    ) -> harness_api::PromptPolicy {
        harness_api::PromptPolicy {
            max_attachment_bytes: max,
            admitted_kinds: kinds,
            ..harness_api::PromptPolicy::default()
        }
    }

    fn data_file(name: &str, mime: &str, bytes: &[u8]) -> harness_api::PromptFileAttachment {
        harness_api::PromptFileAttachment {
            uri: format!("data:{mime};base64,{}", crate::base64::encode(bytes)),
            name: Some(name.to_owned()),
            ..harness_api::PromptFileAttachment::default()
        }
    }

    #[test]
    fn admission_names_only_the_kinds_it_sniffed_and_refuses_oversize() {
        use super::admit;
        use super::AttachmentRefusal;
        use harness_api::AttachmentKind;

        let admitted = admit(
            &[data_file("pixel.png", "image/png", PNG)],
            policy(1024, &[AttachmentKind::Png, AttachmentKind::Pdf]),
        )
        .expect("a structurally complete PNG is admitted");
        assert_eq!(admitted.summary(), "1 file: image/png");
        assert_eq!(admitted.kinds(), vec!["image/png".to_owned()]);

        let oversize = admit(
            &[data_file("pixel.png", "image/png", PNG)],
            policy(8, &[AttachmentKind::Png]),
        )
        .expect_err("the harness limit binds before admission");
        assert!(matches!(oversize, AttachmentRefusal::Refused { .. }));
        assert!(
            oversize.to_string().contains("the limit is 8 B"),
            "the refusal names the limit: {oversize}"
        );

        let unadmitted = admit(
            &[data_file("pixel.png", "image/png", PNG)],
            policy(1024, &[AttachmentKind::Pdf]),
        )
        .expect_err("a kind the harness does not take is refused");
        assert!(
            unadmitted.to_string().contains("does not admit image/png"),
            "{unadmitted}"
        );

        let unreadable = admit(
            &[harness_api::PromptFileAttachment {
                uri: "data:image/png;base64,not-base64".to_owned(),
                ..harness_api::PromptFileAttachment::default()
            }],
            policy(1024, &[AttachmentKind::Png]),
        )
        .expect_err("an undecodable payload is never guessed at");
        assert!(matches!(unreadable, AttachmentRefusal::Unreadable { .. }));
    }

    #[test]
    fn a_small_draft_persists_inline_and_restores_exactly_once() {
        use super::admit;
        use super::AttachmentStore;
        use harness_api::AttachmentKind;
        use tempfile::tempdir;

        let root = tempdir().expect("cache directory");
        let store = AttachmentStore::open(root.path());
        let scope = scope(&session("ses_a"));
        let admitted = admit(
            &[data_file("pixel.png", "image/png", PNG)],
            policy(1024, &[AttachmentKind::Png]),
        )
        .expect("admitted");
        let descriptors = store
            .persist(&scope, 7, admitted.attachments(), 1_000)
            .expect("persisted");
        assert_eq!(descriptors.len(), 1);
        assert_eq!(descriptors[0].mime, "image/png");
        assert_eq!(descriptors[0].bytes, PNG.len() as u64);

        let entry = store.entry(&scope);
        let manifest = fs::read_to_string(entry.join(super::MANIFEST)).expect("manifest");
        assert!(manifest.contains("\"inline\":true"), "{manifest}");
        assert!(manifest.contains("data:image/png"), "{manifest}");

        let restored = store.restore(&scope).expect("restored").expect("an entry");
        assert_eq!(restored, admitted.attachments());
        assert!(
            store.restore(&scope).expect("second restore").is_none(),
            "an attachment set is restored exactly once"
        );
    }

    #[test]
    fn a_draft_over_the_inline_limit_persists_only_references() {
        use super::admit;
        use super::AttachmentStore;
        use harness_api::AttachmentKind;
        use tempfile::tempdir;

        let root = tempdir().expect("cache directory");
        let store = AttachmentStore::open(root.path());
        let scope = scope(&session("ses_a"));
        let big = vec![b'a'; super::INLINE_DRAFT_LIMIT];
        let admitted = admit(
            &[data_file("notes.txt", "text/plain", &big)],
            policy(super::INLINE_DRAFT_LIMIT * 2, &[AttachmentKind::Text]),
        )
        .expect("admitted at the larger harness limit");
        let descriptors = store
            .persist(&scope, 9, admitted.attachments(), 2_000)
            .expect("persisted");
        assert_eq!(descriptors[0].bytes, big.len() as u64);

        let entry = store.entry(&scope);
        let manifest = fs::read_to_string(entry.join(super::MANIFEST)).expect("manifest");
        assert!(manifest.contains("\"inline\":false"), "{manifest}");
        assert!(
            !manifest.contains("data:text/plain"),
            "no payload is embedded: {manifest}"
        );
        assert!(manifest.contains("payload-0.bin"), "{manifest}");

        let restored = store.restore(&scope).expect("restored").expect("an entry");
        assert_eq!(restored[0].payload, big, "the reference reads back exactly");
    }

    #[test]
    fn eviction_drops_expired_entries_and_then_the_oldest() {
        use super::admit;
        use super::AttachmentStore;
        use harness_api::AttachmentKind;
        use tempfile::tempdir;

        let root = tempdir().expect("cache directory");
        let store = AttachmentStore::open(root.path());
        let admitted = admit(
            &[data_file("pixel.png", "image/png", PNG)],
            policy(1024, &[AttachmentKind::Png]),
        )
        .expect("admitted");
        let expired = scope(&session("ses_expired"));
        let kept = scope(&session("ses_kept"));
        store
            .persist(&expired, 1, admitted.attachments(), 0)
            .expect("persisted");
        store
            .persist(&kept, 2, admitted.attachments(), super::CACHE_MAX_AGE_MS)
            .expect("persisted");
        let evicted = store.evict(super::CACHE_MAX_AGE_MS + 1).expect("evicted");
        assert_eq!(evicted.entries, 1, "only the expired entry goes");
        assert!(store.restore(&expired).expect("read").is_none());
        assert!(store.restore(&kept).expect("read").is_some());

        let first = scope(&session("ses_first"));
        let second = scope(&session("ses_second"));
        store
            .persist(&first, 3, admitted.attachments(), 10)
            .expect("persisted");
        store
            .persist(&second, 4, admitted.attachments(), 20)
            .expect("persisted");
        let evicted = store.evict_with(30, 1).expect("evicted");
        assert_eq!(evicted.entries, 2, "the size cap evicts down to it");
        assert!(store.restore(&second).expect("read").is_none());
    }
    #[test]
    fn recovery_leaves_composer_untouched_when_it_changed_during_the_read() {
        let session = session("ses_a");
        let empty = String::new();
        let captured = ComposerCapture::new(session.clone(), 1, &empty);
        let typed = String::from("typed while loading");
        let now = ComposerCapture::new(session, 1, &typed);
        let stored = StoredComposer {
            draft: Some(draft_record("unsent", 5, Vec::new())),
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
