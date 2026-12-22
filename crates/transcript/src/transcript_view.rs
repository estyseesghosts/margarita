//! The `TranscriptView` type and the private helper types it uses, moved verbatim from `lib.rs`.

use super::cache::LayoutCache;
use identity::SessionKey;
use presentation::PresentationId;
use presentation::TranscriptState;
use projection::ItemStatus;
use projection::TranscriptItem;
use projection::TranscriptItemId;
use projection::TranscriptRows;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Line;
use ratatui::text::Span;
use runtime::LiveState;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Anchor {
    pub(super) id: PresentationId,
    pub(super) source: Option<TranscriptItemId>,
    pub(super) byte_offset: usize,
}

#[derive(Clone, Debug)]
pub(super) struct LayoutLine {
    pub(super) spans: Vec<Span<'static>>,
    pub(super) start: usize,
    /// What a click on this painted line discloses, if anything.
    pub(super) hit: Option<Hit>,
    /// A span whose text or colour depends on the clock. Layout leaves it
    /// as a placeholder so the cached line stays time-free; paint fills it.
    pub(super) live: Option<LiveSlot>,
}

/// The clock-dependent part of a laid-out line, filled in at paint.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum LiveSlot {
    /// The status dot, always span 0: colour pulses while the status is
    /// running, or has no status yet.
    Dot(ItemStatus),
    /// The elapsed label, always the last span: its text is the time since
    /// the call was first seen running.
    Elapsed(TranscriptItemId),
}

/// Where the viewport top sits after the reader scrolls away from the
/// tail: the presentation row, the canonical part it came from, and the
/// line offset inside the row.
///
/// Only available with the `test-support` feature, which the replay
/// harness in the margarita package enables. Production builds do not
/// carry it.
#[cfg(feature = "test-support")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScrollPosition {
    /// Presentation row at the viewport top.
    pub row: PresentationId,
    /// Canonical part the row was built from, when it names one.
    pub part: Option<TranscriptItemId>,
    /// Byte offset of the first visible line inside the row.
    pub line_offset: usize,
}

/// Direction of a Ctrl+Up/Down selection move.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FocusStep {
    /// Toward older items.
    Previous,
    /// Toward newer items.
    Next,
}

/// One keyboard-reachable disclosure target and where it is laid out.
#[derive(Clone, Debug)]
pub(super) struct FocusTarget {
    pub(super) hit: Hit,
    pub(super) row: usize,
    pub(super) start: usize,
}

/// A clickable disclosure target recorded per painted line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Hit {
    /// A folded group, keyed by its first call.
    Group(TranscriptItemId),
    /// One call inside a group or a standalone tool block.
    Tool(TranscriptItemId),
    /// A whole presentation row whose expansion core owns (shells).
    Row(PresentationId),
}

/// A hint about a long-running shell is meaningless before it has had time to
/// run; the reference threshold is two seconds (C2-09).
pub(super) const BACKGROUND_HINT_AFTER: Duration = Duration::from_secs(2);
/// Reference compact budget caps a nested-child page at ten calls.
pub(super) const CHILD_PAGE_SIZE: usize = 10;
/// `accentLight` in the reference theme: the shine's peak, paired with the
/// configured accent for the throbber's per-grapheme shimmer.
pub(super) const ACCENT_LIGHT: Color = margarita_ui::theme::ACCENT_LIGHT;

/// Stable prefix of a streaming assistant message, reused across deltas
/// so per-delta work stays flat as the message grows.
#[derive(Debug)]
pub(super) struct StreamPrefix {
    pub(super) id: PresentationId,
    pub(super) width: u16,
    pub(super) detailed: bool,
    pub(super) prefix_len: usize,
    pub(super) prefix_hash: u64,
    /// Byte length of the rendered prefix text the cached lines'
    /// `start` offsets index into. The tail is rebased by this, not by
    /// the source-byte split, so starts stay monotonic when Markdown
    /// rendering expands or shrinks the prefix (table borders, quotes).
    pub(super) rendered_len: usize,
    /// True for a blank-line (paragraph) split; false for the
    /// word-boundary fallback split of a single-paragraph stream.
    /// The two seam shapes render differently, so a cached prefix is
    /// only reused or extended by a split of the same kind.
    pub(super) paragraph: bool,
    pub(super) lines: Arc<[LayoutLine]>,
}

/// Rendered live lines for one `LiveState` Arc at one width. Spinner
/// wakeups repaint frames without a new live state; the cache makes
/// those repaints reuse these lines instead of re-wrapping the stream.
/// `complete` records that the lines hold everything the source had,
/// so a taller viewport may reuse them; an incomplete entry is only
/// reused when it already holds at least the wanted rows.
#[derive(Debug)]
pub(super) struct LiveCache {
    pub(super) state: Arc<LiveState>,
    pub(super) detailed: bool,
    pub(super) width: u16,
    pub(super) complete: bool,
    pub(super) lines: Arc<[Line<'static>]>,
}

pub(super) type StickyCacheKey = (PresentationId, usize, usize, usize, u64);

/// One transcript line the frame paints, with its focus treatment decided.
pub(super) struct PaintedLine {
    pub(super) y: u16,
    pub(super) row_index: usize,
    pub(super) line: LayoutLine,
    pub(super) focused: bool,
}

/// Everything one frame paints. The layout steps build it with `&mut self`
/// and `paint` only reads it.
#[derive(Default)]
pub(super) struct FramePlan {
    pub(super) header: Vec<(u16, Line<'static>)>,
    pub(super) rows: Vec<PaintedLine>,
    pub(super) live: Vec<(u16, Line<'static>)>,
    /// Prompts waiting for the turn, between its output and the throbber.
    pub(super) queued: Vec<(u16, Line<'static>)>,
    pub(super) activity_y: Option<u16>,
    pub(super) sticky: Option<PaintedLine>,
}

/// Semantic transcript state plus a terminal-local reading position.
#[derive(Debug)]
pub struct TranscriptView {
    pub(super) state: TranscriptState,
    pub(super) items: TranscriptRows,
    /// Canonical items keyed by stable identity, rebuilt with each snapshot so
    /// hit testing and styling are bounded lookups, not a reverse scan of all
    /// loaded history for every visible row on every frame.
    pub(super) source_index: HashMap<TranscriptItemId, Arc<TranscriptItem>>,
    pub(super) session: Option<SessionKey>,
    pub(super) anchor: Option<Anchor>,
    pub(super) follow_tail: bool,
    /// The session header painted above the first row (`WelcomePanel`).
    pub(super) header: Arc<[Line<'static>]>,
    /// Message-row total maintained in apply, so the new-message pill is
    /// an O(1) read instead of a full-history scan on every frame.
    pub(super) message_total: usize,
    /// Bumped on every applied snapshot; part of the sticky-prompt cache key.
    pub(super) snapshot_rev: u64,
    /// Cached sticky-prompt row keyed by anchor identity, reading position
    /// and snapshot revision.
    pub(super) sticky_cache: Option<(StickyCacheKey, Option<usize>)>,
    /// How many header lines are scrolled into view above row 0.
    pub(super) header_shown: usize,
    /// Message-row count when the reader left the live tail.
    pub(super) messages_when_left: Option<usize>,
    /// Where the `↓ N new` pill was painted, for clicks.
    pub(super) pill: Option<Rect>,
    pub(super) detailed: bool,
    pub(super) older_available: bool,
    /// Screen row to presentation row, recorded during the last paint so a
    /// click can disclose exactly the group the user sees.
    pub(super) line_hits: Vec<(u16, Hit)>,
    /// The keyboard-selected disclosure target (`focusedGroup`).
    pub(super) focused: Option<Hit>,
    /// Groups opened by the user, keyed by their first call (`group:<id>`).
    pub(super) expanded_groups: BTreeSet<TranscriptItemId>,
    /// Calls opened by the user (`tool:<id>`).
    pub(super) expanded_tools: BTreeSet<TranscriptItemId>,
    /// Start of the current live shell call. Marginalia about backgrounding is
    /// meaningless before the call has had time to run (TS uses ten seconds).
    pub(super) running_since: Option<(PresentationId, Instant)>,
    /// First-seen Running time per tool child (C2-09 shell tails).
    pub(super) running_seen: HashMap<TranscriptItemId, Instant>,
    /// Retained shell sizes by shell id, for the shell entry status line.
    pub(super) shell_sizes: HashMap<String, u64>,
    /// Selected nested-child page per folded group, keyed by the group's
    /// first call so each group pages independently of its row-mates.
    /// Entries for groups that shrink or vanish are not pruned
    /// incrementally: `blocks::displayed_child_page` clamps the selection
    /// to the current page count both when painting and when paging, so a
    /// stale entry can land on the last page but never out of range, and
    /// the map is cleared whole on session change and reset.
    pub(super) child_pages: BTreeMap<TranscriptItemId, usize>,
    /// Running-turn label owned by the live turn and painted as a transcript
    /// row. It is never a notice and never reserves composer space.
    pub(super) activity: Option<margarita_ui::throbber::Facts>,
    /// Ephemeral live state of the in-flight turn, painted after the
    /// canonical tail. Never transcript rows: cleared when the turn ends.
    pub(super) live: Option<Arc<LiveState>>,
    /// Prompts waiting for the turn, painted after everything it has said.
    /// Never transcript rows: they are not part of the conversation yet.
    pub(super) queued: Vec<Line<'static>>,
    pub(super) live_cache: Option<LiveCache>,
    pub(super) reduced_motion: bool,
    pub(super) layout_cache: LayoutCache,
    pub(super) stream_prefix: Option<StreamPrefix>,
}

impl Default for TranscriptView {
    fn default() -> Self {
        Self::new()
    }
}

/// Display facts for a background-agent completion notice, read from the
/// typed `item.background` payload only. The prose body is never scanned
/// for a name or an outcome.
pub(super) struct BackgroundNotice<'a> {
    pub(super) name: Option<&'a str>,
    pub(super) outcome: NoticeOutcome,
}

/// How a notice paints. `Unclassified` covers an outcome the adapter could
/// not place and a marked row without a typed payload; it paints as a dim
/// finished notice, never as a success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeOutcome {
    Succeeded,
    Failed,
    Running,
    Unclassified,
}

impl NoticeOutcome {
    /// Failed notices paint a red bullet and white prose.
    pub(super) fn is_failed(self) -> bool {
        self == Self::Failed
    }

    /// Running is a progress report, so it is not finished.
    pub(super) fn is_finished(self) -> bool {
        self != Self::Running
    }
}

impl TranscriptView {}
