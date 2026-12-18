//! Terminal rendering for Sandcat's semantic transcript rows.

mod blocks;
mod markdown;
#[cfg(test)]
mod test_support;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use identity::SessionKey;
use presentation::ListPlan;
use presentation::PresentationId;
use presentation::PresentationKind;
use presentation::PresentationRow;
use presentation::TranscriptState;
use projection::ItemKind;
use projection::ItemStatus;
use projection::ToolCategory;
use projection::TranscriptItem;
use projection::TranscriptItemId;
use projection::TranscriptRows;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::Frame;
use runtime::ActiveConversation;
use runtime::LiveBlockKind;
use runtime::LiveState;
use runtime::ShellOutputView;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, PartialEq)]
struct Anchor {
    id: PresentationId,
    source: Option<TranscriptItemId>,
    byte_offset: usize,
}

#[derive(Clone, Debug)]
struct LayoutLine {
    spans: Vec<Span<'static>>,
    start: usize,
    /// What a click on this painted line discloses, if anything.
    hit: Option<Hit>,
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
struct FocusTarget {
    hit: Hit,
    row: usize,
    start: usize,
}

/// A clickable disclosure target recorded per painted line.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Hit {
    /// A folded group, keyed by its first call.
    Group(TranscriptItemId),
    /// One call inside a group or a standalone tool block.
    Tool(TranscriptItemId),
    /// A whole presentation row whose expansion core owns (shells).
    Row(PresentationId),
}

// Keep idle and animation redraws from wrapping the same visible rows again.
const LAYOUT_CACHE_ROWS: usize = 128;
/// Total laid-out span bytes the layout cache may hold. Rows past the
/// old per-row gate are cached too, up to this total, so a long
/// finished reply is not re-sanitized and re-wrapped on every repaint.
const MAX_LAYOUT_CACHE_BYTES: usize = 2 * 1024 * 1024;
/// A hint about a long-running shell is meaningless before it has had time to
/// run; the reference threshold is two seconds (C2-09).
const BACKGROUND_HINT_AFTER: Duration = Duration::from_secs(2);
/// Reference compact budget caps a nested-child page at ten calls.
const CHILD_PAGE_SIZE: usize = 10;
/// Reference accent pair used by the throbber's per-grapheme shimmer.
const ACCENT: Color = margarita_ui::theme::ACCENT;
/// `accentLight` in the reference theme: the shine's peak.
const ACCENT_LIGHT: Color = margarita_ui::theme::ACCENT_LIGHT;

fn blend(from: Color, to: Color, weight: u64) -> Color {
    fn channel(from: u8, to: u8, weight: u64) -> u8 {
        let bounded = weight.min(1000) as i32;
        let value = (i32::from(from) * 1000 + (i32::from(to) - i32::from(from)) * bounded) / 1000;
        value.clamp(0, 255) as u8
    }
    match (
        margarita_ui::theme::components(from),
        margarita_ui::theme::components(to),
    ) {
        (Some((fr, fg, fb)), Some((tr, tg, tb))) => margarita_ui::theme::from_components(
            channel(fr, tr, weight),
            channel(fg, tg, weight),
            channel(fb, tb, weight),
        ),
        _ => from,
    }
}

fn blend_accent(weight: u64) -> Color {
    blend(ACCENT, ACCENT_LIGHT, weight)
}

/// Stable prefix of a streaming assistant message, reused across deltas
/// so per-delta work stays flat as the message grows.
#[derive(Debug)]
struct StreamPrefix {
    id: PresentationId,
    width: u16,
    detailed: bool,
    prefix_len: usize,
    prefix_hash: u64,
    /// Byte length of the rendered prefix text the cached lines'
    /// `start` offsets index into. The tail is rebased by this, not by
    /// the source-byte split, so starts stay monotonic when Markdown
    /// rendering expands or shrinks the prefix (table borders, quotes).
    rendered_len: usize,
    /// True for a blank-line (paragraph) split; false for the
    /// word-boundary fallback split of a single-paragraph stream.
    /// The two seam shapes render differently, so a cached prefix is
    /// only reused or extended by a split of the same kind.
    paragraph: bool,
    lines: Arc<[LayoutLine]>,
}

/// Rendered live lines for one `LiveState` Arc at one width. Spinner
/// wakeups repaint frames without a new live state; the cache makes
/// those repaints reuse these lines instead of re-wrapping the stream.
/// `complete` records that the lines hold everything the source had,
/// so a taller viewport may reuse them; an incomplete entry is only
/// reused when it already holds at least the wanted rows.
#[derive(Debug)]
struct LiveCache {
    state: Arc<LiveState>,
    width: u16,
    complete: bool,
    lines: Arc<[Line<'static>]>,
}

type StickyCacheKey = (PresentationId, usize, usize, usize, u64);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LayoutCacheKey {
    id: PresentationId,
    revision: u64,
    width: u16,
    detailed: bool,
    child_pages: Vec<(TranscriptItemId, Option<usize>)>,
    shell_size: Option<u64>,
    background_hint: bool,
    reduced_motion: bool,
}

/// A least-recently-used cache of laid-out rows. `map` holds each entry with
/// the tick of its last use; `recency` indexes the same keys by tick, so a hit
/// re-keys its entry and eviction pops the oldest tick, both in O(log n)
/// instead of a scan over every entry.
#[derive(Debug, Default)]
struct LayoutCache {
    map: HashMap<LayoutCacheKey, (Arc<[LayoutLine]>, u64)>,
    recency: BTreeMap<u64, LayoutCacheKey>,
    tick: u64,
    bytes: usize,
}

fn layout_lines_bytes(lines: &[LayoutLine]) -> usize {
    lines
        .iter()
        .flat_map(|line| &line.spans)
        .map(|span| span.content.len())
        .sum()
}

impl LayoutCache {
    fn clear(&mut self) {
        self.map.clear();
        self.recency.clear();
        self.tick = 0;
        self.bytes = 0;
    }

    fn get(&mut self, key: &LayoutCacheKey) -> Option<Arc<[LayoutLine]>> {
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        let (lines, last_used) = self.map.get_mut(key)?;
        let previous = std::mem::replace(last_used, tick);
        let lines = Arc::clone(lines);
        if let Some(moved) = self.recency.remove(&previous) {
            self.recency.insert(tick, moved);
        }
        Some(lines)
    }

    fn insert(&mut self, key: LayoutCacheKey, lines: Arc<[LayoutLine]>) {
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        let entry_bytes = layout_lines_bytes(&lines);
        if let Some((existing, last_used)) = self.map.remove(&key) {
            self.bytes = self.bytes.saturating_sub(layout_lines_bytes(&existing));
            self.recency.remove(&last_used);
        }
        if entry_bytes > MAX_LAYOUT_CACHE_BYTES {
            return;
        }
        while !self.map.is_empty()
            && (self.map.len() >= LAYOUT_CACHE_ROWS
                || self.bytes + entry_bytes > MAX_LAYOUT_CACHE_BYTES)
        {
            let Some((_, oldest_key)) = self.recency.pop_first() else {
                break;
            };
            if let Some((oldest_lines, _)) = self.map.remove(&oldest_key) {
                self.bytes = self.bytes.saturating_sub(layout_lines_bytes(&oldest_lines));
            }
        }
        self.bytes += entry_bytes;
        self.recency.insert(tick, key.clone());
        self.map.insert(key, (lines, tick));
    }
}

/// Semantic transcript state plus a terminal-local reading position.
#[derive(Debug)]
pub struct TranscriptView {
    state: TranscriptState,
    items: TranscriptRows,
    /// Canonical items keyed by stable identity, rebuilt with each snapshot so
    /// hit testing and styling are bounded lookups, not a reverse scan of all
    /// loaded history for every visible row on every frame.
    source_index: HashMap<TranscriptItemId, Arc<TranscriptItem>>,
    session: Option<SessionKey>,
    anchor: Option<Anchor>,
    follow_tail: bool,
    /// The session header painted above the first row (`WelcomePanel`).
    header: Arc<[Line<'static>]>,
    /// Message-row total maintained in apply, so the new-message pill is
    /// an O(1) read instead of a full-history scan on every frame.
    message_total: usize,
    /// Bumped on every applied snapshot; part of the sticky-prompt cache key.
    snapshot_rev: u64,
    /// Cached sticky-prompt row keyed by anchor identity, reading position
    /// and snapshot revision.
    sticky_cache: RefCell<Option<(StickyCacheKey, Option<usize>)>>,
    /// How many header lines are scrolled into view above row 0.
    header_shown: usize,
    /// Message-row count when the reader left the live tail.
    messages_when_left: Option<usize>,
    /// Where the `↓ N new` pill was painted, for clicks.
    pill: Option<Rect>,
    detailed: bool,
    older_available: bool,
    /// Screen row to presentation row, recorded during the last paint so a
    /// click can disclose exactly the group the user sees.
    line_hits: Vec<(u16, Hit)>,
    /// The keyboard-selected disclosure target (`focusedGroup`).
    focused: Option<Hit>,
    /// Groups opened by the user, keyed by their first call (`group:<id>`).
    expanded_groups: BTreeSet<TranscriptItemId>,
    /// Calls opened by the user (`tool:<id>`).
    expanded_tools: BTreeSet<TranscriptItemId>,
    /// Start of the current live shell call. Marginalia about backgrounding is
    /// meaningless before the call has had time to run (TS uses ten seconds).
    running_since: Option<(PresentationId, Instant)>,
    /// First-seen Running time per tool child (C2-09 shell tails).
    running_seen: HashMap<TranscriptItemId, Instant>,
    /// Retained shell sizes by shell id, for the shell entry status line.
    shell_sizes: HashMap<String, u64>,
    /// Selected nested-child page per folded group, keyed by the group's
    /// first call so each group pages independently of its row-mates.
    /// Entries for groups that shrink or vanish are not pruned
    /// incrementally: `blocks::displayed_child_page` clamps the selection
    /// to the current page count both when painting and when paging, so a
    /// stale entry can land on the last page but never out of range, and
    /// the map is cleared whole on session change and reset.
    child_pages: BTreeMap<TranscriptItemId, usize>,
    /// Running-turn label owned by the live turn and painted as a transcript
    /// row. It is never a notice and never reserves composer space.
    activity: Option<margarita_ui::throbber::Facts>,
    /// Ephemeral live state of the in-flight turn, painted after the
    /// canonical tail. Never transcript rows: cleared when the turn ends.
    live: Option<Arc<LiveState>>,
    live_cache: Option<LiveCache>,
    reduced_motion: bool,
    layout_cache: RefCell<LayoutCache>,
    stream_prefix: RefCell<Option<StreamPrefix>>,
}

impl Default for TranscriptView {
    fn default() -> Self {
        Self::new()
    }
}

/// Display facts for a background-agent completion notice, read from the
/// typed `item.background` payload only. The prose body is never scanned
/// for a name or an outcome.
struct BackgroundNotice<'a> {
    name: Option<&'a str>,
    outcome: NoticeOutcome,
}

/// How a notice paints. `Unclassified` covers an outcome the adapter could
/// not place and a marked row without a typed payload; it paints as a dim
/// finished notice, never as a success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeOutcome {
    Succeeded,
    Failed,
    Running,
    Unclassified,
}

impl NoticeOutcome {
    /// Failed notices paint a red bullet and white prose.
    fn is_failed(self) -> bool {
        self == Self::Failed
    }

    /// Running is a progress report, so it is not finished.
    fn is_finished(self) -> bool {
        self != Self::Running
    }
}

fn background_notice(item: &TranscriptItem) -> Option<BackgroundNotice<'_>> {
    if item.marker != Some(projection::MarkerKind::BackgroundResult) {
        return None;
    }
    let Some(result) = item.background.as_ref() else {
        return Some(BackgroundNotice {
            name: None,
            outcome: NoticeOutcome::Unclassified,
        });
    };
    let outcome = match result.outcome {
        harness_api::BackgroundOutcome::Succeeded => NoticeOutcome::Succeeded,
        harness_api::BackgroundOutcome::Failed | harness_api::BackgroundOutcome::Cancelled => {
            NoticeOutcome::Failed
        }
        harness_api::BackgroundOutcome::Running => NoticeOutcome::Running,
        harness_api::BackgroundOutcome::Unknown(_) => NoticeOutcome::Unclassified,
    };
    Some(BackgroundNotice {
        name: Some(result.agent.as_str()).filter(|agent| !agent.is_empty()),
        outcome,
    })
}

impl TranscriptView {
    /// Creates an empty transcript view that initially follows the tail.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: TranscriptState::new(),
            items: TranscriptRows::new(),
            source_index: HashMap::new(),
            session: None,
            anchor: None,
            follow_tail: true,
            header: Arc::from(Vec::new()),
            message_total: 0,
            snapshot_rev: 0,
            sticky_cache: RefCell::new(None),
            header_shown: 0,
            messages_when_left: None,
            pill: None,
            detailed: false,
            older_available: false,
            line_hits: Vec::new(),
            focused: None,
            expanded_groups: BTreeSet::new(),
            expanded_tools: BTreeSet::new(),
            running_since: None,
            running_seen: HashMap::new(),
            shell_sizes: HashMap::new(),
            child_pages: BTreeMap::new(),
            activity: None,
            live: None,
            live_cache: None,
            reduced_motion: std::env::var_os("MARGARITA_REDUCED_MOTION").is_some(),
            layout_cache: RefCell::new(LayoutCache::default()),
            stream_prefix: RefCell::new(None),
        }
    }

    /// Applies a canonical conversation snapshot and returns its row update plan.
    pub fn apply(
        &mut self,
        active: Option<&ActiveConversation>,
        detailed: bool,
        shell_outputs: &[ShellOutputView],
    ) -> ListPlan {
        // A transient snapshot without the selected conversation must not
        // discard the reader's position. Navigation resets explicitly.
        if let Some(current) = &self.session {
            if active.is_none_or(|conversation| &conversation.key != current) {
                return ListPlan::None;
            }
        }
        let old_session = self.session.clone();
        let old_anchor = self.anchor.clone();
        let old_items = self.items.clone();
        if self.detailed != detailed {
            self.layout_cache.get_mut().clear();
        }
        self.detailed = detailed;
        self.older_available = active.is_some_and(|conversation| conversation.older_available);
        for view in shell_outputs {
            self.shell_sizes.insert(view.shell_id.clone(), view.size);
        }
        let plan = self.state.apply(active, detailed, shell_outputs);
        self.prune_running_seen();
        self.items = active.map_or_else(TranscriptRows::new, |conversation| {
            conversation.items.clone()
        });
        self.reindex();
        self.snapshot_rev = self.snapshot_rev.wrapping_add(1);
        self.message_total = self.compute_message_total();
        self.track_live_shell();
        self.session = active.map(|conversation| conversation.key.clone());

        if old_session != self.session {
            *self.stream_prefix.get_mut() = None;
            self.child_pages.clear();
            self.layout_cache.get_mut().clear();
            self.anchor = None;
            self.set_follow_tail(true);
        } else if let Some(anchor) = old_anchor {
            self.restore_anchor(anchor, &old_items);
        }

        plan
    }

    /// Sets the session header for the current width. It only appears once
    /// the oldest history is loaded, scrolling away with the conversation.
    pub fn set_header(&mut self, header: Arc<[Line<'static>]>) {
        self.header_shown = self.header_shown.min(header.len());
        self.header = header;
    }

    fn header_available(&self) -> bool {
        !self.older_available && !self.header.is_empty()
    }

    /// Clears reading state when the application navigates to another session.
    pub fn reset(&mut self) {
        let detailed = self.detailed;
        let _ = self.state.apply(None, detailed, &[]);
        self.items = TranscriptRows::new();
        self.message_total = 0;
        self.snapshot_rev = self.snapshot_rev.wrapping_add(1);
        *self.sticky_cache.get_mut() = None;
        self.source_index.clear();
        self.session = None;
        self.anchor = None;
        self.set_follow_tail(true);
        self.older_available = false;
        self.line_hits.clear();
        self.live = None;
        self.live_cache = None;
        self.child_pages.clear();
        *self.stream_prefix.get_mut() = None;
        self.layout_cache.get_mut().clear();
    }

    /// Whether the reader is at the oldest loaded row with more server history.
    #[must_use]
    pub fn at_oldest(&self) -> bool {
        !self.follow_tail
            && self.older_available
            && self
                .anchor
                .as_ref()
                .and_then(|anchor| self.row_index(&anchor.id))
                == Some(0)
    }

    /// The scroll position at the top of the viewport, when the reader has
    /// scrolled away from the tail.
    ///
    /// Only available with the `test-support` feature; see
    /// [`ScrollPosition`].
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn scroll_position(&self) -> Option<ScrollPosition> {
        self.anchor.as_ref().map(|anchor| ScrollPosition {
            row: anchor.id.clone(),
            part: anchor.source.clone(),
            line_offset: anchor.byte_offset,
        })
    }

    /// Scrolls by visual rows. Positive values move toward older content.
    pub fn scroll(&mut self, rows: i64, width: u16, height: u16) {
        if rows == 0 || self.state.ids().is_empty() {
            return;
        }

        let Some(anchor) = self.current_anchor(width, height) else {
            return;
        };
        if self.follow_tail && rows < 0 {
            return;
        }
        self.set_follow_tail(false);

        let Some(mut row_index) = self.row_index(&anchor.id) else {
            return;
        };
        let mut lines = self.row_lines(row_index, width);
        let mut line_index = line_index_at(&lines, anchor.byte_offset);
        let direction = rows.signum();
        for _ in 0..rows.unsigned_abs() {
            if direction > 0 {
                if line_index > 0 {
                    line_index -= 1;
                } else if row_index > 0 {
                    row_index -= 1;
                    lines = self.row_lines(row_index, width);
                    line_index = lines.len().saturating_sub(1);
                } else if self.header_available() && self.header_shown < self.header.len() {
                    self.header_shown += 1;
                }
            } else if self.header_shown > 0 {
                self.header_shown -= 1;
            } else if line_index + 1 < lines.len() {
                line_index += 1;
            } else if row_index + 1 < self.state.ids().len() {
                row_index += 1;
                lines = self.row_lines(row_index, width);
                line_index = 0;
            } else {
                self.set_follow_tail(true);
                self.anchor = None;
                return;
            }
        }
        if self.header_shown > 0 {
            row_index = 0;
            line_index = 0;
            lines = self.row_lines(0, width);
        }

        // Once the rest of the transcript fits below the anchor, the reader
        // has reached the end: follow the live tail instead of leaving the
        // bottom of the viewport empty.
        if direction < 0
            && self.header_shown == 0
            && self.fits_below(row_index, line_index, width, height)
        {
            self.set_follow_tail(true);
            self.anchor = None;
            return;
        }
        let Some(id) = self.state.ids().get(row_index).cloned() else {
            return;
        };
        self.anchor = Some(Anchor {
            id,
            source: self.state.canonical_for_row(row_index),
            byte_offset: lines.get(line_index).map_or(0, |line| line.start),
        });
    }

    /// Whether every line from this position to the end fits in `height`.
    /// The count stops at `height`, so it never lays out more than a screen.
    fn fits_below(&self, row_index: usize, line_index: usize, width: u16, height: u16) -> bool {
        let budget = usize::from(height);
        let mut count = 0usize;
        for index in row_index..self.state.ids().len() {
            let lines = self.row_lines(index, width).len();
            count += if index == row_index {
                lines.saturating_sub(line_index)
            } else {
                lines
            };
            if count > budget {
                return false;
            }
        }
        true
    }

    /// Positions the viewport at the next matching semantic row, wrapping once.
    pub fn find_next(&mut self, query: &str, reverse: bool) -> bool {
        // `search_transcript` takes a flat slice. Search runs when the query
        // changes, not per frame, so this explicit pointer copy is the
        // documented escape hatch rather than a render-path allocation.
        let mut matches = projection::search_transcript(&self.items.to_vec(), query)
            .into_iter()
            .filter_map(|hit| self.state.row_index_for(&hit.item))
            .collect::<Vec<_>>();
        matches.sort_unstable();
        matches.dedup();
        if reverse {
            matches.reverse();
        }
        let current = self
            .anchor
            .as_ref()
            .and_then(|anchor| self.row_index(&anchor.id));
        let target = matches
            .iter()
            .copied()
            .find(|index| match current {
                Some(current) if reverse => *index < current,
                Some(current) => *index > current,
                None => true,
            })
            .or_else(|| matches.first().copied());
        let Some(index) = target else { return false };
        let Some(id) = self.state.ids().get(index).cloned() else {
            return false;
        };
        self.anchor = Some(Anchor {
            id,
            source: self.state.canonical_for_row(index),
            byte_offset: 0,
        });
        self.set_follow_tail(false);
        true
    }

    /// Returns to following the newest visible transcript content.
    pub fn jump_to_tail(&mut self) {
        self.set_follow_tail(true);
        self.anchor = None;
    }

    /// Toggles the row at the current semantic anchor.
    pub fn toggle_top(&mut self) {
        let Some(anchor) = self.current_anchor(80, 1) else {
            return;
        };
        let Some(index) = self.row_index(&anchor.id) else {
            return;
        };
        let Some(source) = self.state.canonical_for_row(index) else {
            return;
        };
        self.state.toggle_expanded(&source);
        let items = self.items.clone();
        self.restore_anchor(anchor, &items);
    }

    /// Discloses the group the user clicked, using the last painted layout.
    pub fn toggle_at(&mut self, screen_row: u16) -> bool {
        let hit = self
            .line_hits
            .iter()
            .rev()
            .find(|(y, _)| *y == screen_row)
            .map(|(_, hit)| hit.clone());
        let Some(hit) = hit else {
            return false;
        };
        // `clickToolGroup` / `clickToolRow`: select and disclose only this target.
        self.focused = Some(hit.clone());
        self.toggle_hit(hit)
    }

    /// Ctrl+Up/Down: moves the selection between collapsible items in
    /// transcript order and reveals the selected one (`moveGroupFocus`).
    pub fn move_focus(&mut self, step: FocusStep, width: u16, height: u16) {
        let targets = self.collapsible(width);
        if targets.is_empty() {
            return;
        }
        let current = self
            .focused
            .as_ref()
            .and_then(|focused| targets.iter().position(|target| &target.hit == focused));
        let next = match (current, step) {
            (None, FocusStep::Previous) => targets.len() - 1,
            (None, FocusStep::Next) => 0,
            (Some(index), FocusStep::Previous) => index.saturating_sub(1),
            (Some(index), FocusStep::Next) => (index + 1).min(targets.len() - 1),
        };
        let target = targets[next].clone();
        self.focused = Some(target.hit.clone());
        if self
            .line_hits
            .iter()
            .any(|(_, painted)| *painted == target.hit)
        {
            return;
        }
        let Some(id) = self.state.ids().get(target.row).cloned() else {
            return;
        };
        self.set_follow_tail(false);
        self.anchor = Some(Anchor {
            id,
            source: self.state.canonical_for_row(target.row),
            byte_offset: target.start,
        });
        let lines = self.row_lines(target.row, width);
        let line_index = line_index_at(&lines, target.start);
        if self.fits_below(target.row, line_index, width, height) {
            self.set_follow_tail(true);
            self.anchor = None;
        }
    }

    /// Enter or Space on an empty prompt: discloses the selected item.
    pub fn toggle_focused(&mut self) -> bool {
        match self.focused.clone() {
            Some(hit) => self.toggle_hit(hit),
            None => false,
        }
    }

    /// Typing returns the keyboard to the composer (`clearGroupFocus`).
    pub fn clear_focus(&mut self) {
        self.focused = None;
    }

    /// Every disclosure target with its row and first line, in order. Prose
    /// rows carry none, so only activity rows are laid out.
    fn collapsible(&self, width: u16) -> Vec<FocusTarget> {
        let mut targets: Vec<FocusTarget> = Vec::new();
        for row in 0..self.state.ids().len() {
            if self
                .state
                .row(row)
                .is_none_or(|presentation| presentation.kind == PresentationKind::Content)
            {
                continue;
            }
            for line in self.row_lines(row, width).iter() {
                let Some(hit) = &line.hit else {
                    continue;
                };
                if !targets.iter().any(|target| &target.hit == hit) {
                    targets.push(FocusTarget {
                        hit: hit.clone(),
                        row,
                        start: line.start,
                    });
                }
            }
        }
        targets
    }

    fn toggle_hit(&mut self, hit: Hit) -> bool {
        let index = match hit {
            Hit::Group(id) => {
                self.toggle_group(id);
                return true;
            }
            Hit::Tool(id) => {
                toggle(&mut self.expanded_tools, id);
                return true;
            }
            Hit::Row(id) => match self.row_index(&id) {
                Some(index) => index,
                None => return false,
            },
        };
        let Some(source) = self.state.canonical_for_row(index) else {
            return false;
        };
        self.state.toggle_expanded(&source);
        let items = self.items.clone();
        let Some(anchor) = self.anchor_at(index) else {
            return true;
        };
        self.restore_anchor(anchor, &items);
        true
    }

    /// Opens or closes one folded group, accordion style: opening an
    /// ordinary group closes every other ordinary group, while diff
    /// (edit) groups are exempt — opening one collapses nothing, and
    /// opening an ordinary group leaves diff groups expanded. Agent
    /// groups key no segment and count as ordinary.
    fn toggle_group(&mut self, id: TranscriptItemId) {
        if self.expanded_groups.remove(&id) {
            return;
        }
        let mut target_edit = false;
        let mut edit_groups: BTreeSet<TranscriptItemId> = BTreeSet::new();
        let mut known_groups: BTreeSet<TranscriptItemId> = BTreeSet::new();
        for row_index in 0..self.state.ids().len() {
            let Some(row) = self.state.row(row_index) else {
                continue;
            };
            for segment in blocks::segments(&row.children, blocks::Mode::Compact) {
                let group_id = row.children[segment.range.start].id.clone();
                known_groups.insert(group_id.clone());
                if segment.edit {
                    if group_id == id {
                        target_edit = true;
                    }
                    edit_groups.insert(group_id);
                }
            }
        }
        self.expanded_groups.insert(id.clone());
        if target_edit {
            // Opening a diff group collapses nothing current, but ids
            // that no longer name a segment are swept either way.
            self.expanded_groups
                .retain(|group_id| group_id == &id || known_groups.contains(group_id));
            return;
        }
        self.expanded_groups
            .retain(|group_id| group_id == &id || edit_groups.contains(group_id));
    }

    /// Pages the nested calls of one folded group. The target is the
    /// expanded group at the reading anchor's row, else the first
    /// expanded group after the anchor, else the last expanded group;
    /// with none expanded the key remains plain text. Only a group with
    /// more than one page reacts. Detailed mode paints no groups.
    pub fn page_children(&mut self, delta: isize) -> bool {
        if self.detailed {
            return false;
        }
        let page_size = CHILD_PAGE_SIZE;
        let Some(anchor_index) = self.focused_index() else {
            return false;
        };
        let Some((row_index, group_id, range)) = self.paging_target(anchor_index) else {
            return false;
        };
        let Some(row) = self.state.row(row_index) else {
            return false;
        };
        let pages = range.len().div_ceil(page_size.max(1)).max(1);
        if pages <= 1 {
            return false;
        }
        // Move from the page on screen for this group (its running-call
        // default when nothing was paged explicitly), not from page 0.
        let current = blocks::displayed_child_page(
            row.children[range.clone()].iter(),
            page_size,
            self.child_pages.get(&group_id).copied(),
        );
        let current = isize::try_from(current).unwrap_or(isize::MAX);
        let length = isize::try_from(pages).unwrap_or(isize::MAX);
        let next = usize::try_from((current + delta).rem_euclid(length)).unwrap_or(0);
        self.child_pages.insert(group_id, next);
        true
    }

    /// The group `page_children` acts on: the first expanded segment
    /// with more than one page at or after the anchor row, else the last
    /// such segment overall. Single-page segments are skipped so an
    /// expanded multipage group behind one stays reachable.
    fn paging_target(
        &self,
        anchor_index: usize,
    ) -> Option<(usize, TranscriptItemId, std::ops::Range<usize>)> {
        let expanded_in = |row_index: usize| {
            let row = self.state.row(row_index)?;
            blocks::segments(&row.children, blocks::Mode::Compact)
                .into_iter()
                .find(|segment| {
                    segment.range.len() > CHILD_PAGE_SIZE
                        && self
                            .expanded_groups
                            .contains(&row.children[segment.range.start].id)
                })
                .map(|segment| {
                    (
                        row_index,
                        row.children[segment.range.start].id.clone(),
                        segment.range,
                    )
                })
        };
        for row_index in anchor_index..self.state.ids().len() {
            if let Some(target) = expanded_in(row_index) {
                return Some(target);
            }
        }
        for row_index in (0..anchor_index).rev() {
            if let Some(target) = expanded_in(row_index) {
                return Some(target);
            }
        }
        None
    }

    fn focused_index(&self) -> Option<usize> {
        self.anchor
            .as_ref()
            .and_then(|anchor| self.row_index(&anchor.id))
            .or_else(|| self.state.ids().len().checked_sub(1))
    }

    /// Whether a live shell has run long enough to earn a background hint.
    #[must_use]
    pub fn background_hint(&self) -> bool {
        self.running_since
            .as_ref()
            .is_some_and(|(_, started)| started.elapsed() >= BACKGROUND_HINT_AFTER)
    }

    /// Records first-seen Running times for tool children and drops entries
    /// that are no longer running or no longer present.
    fn prune_running_seen(&mut self) {
        let mut live: std::collections::HashSet<TranscriptItemId> =
            std::collections::HashSet::new();
        for item in self.items.iter() {
            for child in &item.children {
                if child.status == ItemStatus::Running {
                    live.insert(child.id.clone());
                }
            }
            if item.status == ItemStatus::Running {
                live.insert(item.id.clone());
            }
        }
        self.running_seen.retain(|id, _| live.contains(id));
        for id in live {
            self.running_seen.entry(id).or_insert_with(Instant::now);
        }
    }

    /// Tracks the currently live shell by presentation identity so the hint
    /// follows that exact call rather than whichever row looks tool-shaped.
    fn track_live_shell(&mut self) {
        let live = (0..self.state.ids().len()).find_map(|index| {
            let row = self.state.row(index)?;
            let shell = row.kind == PresentationKind::Shell
                || row.burst.as_ref().is_some_and(|burst| {
                    burst
                        .running
                        .iter()
                        .any(|run| run.category == ToolCategory::Shell)
                });
            (shell && row.status == ItemStatus::Running).then(|| (row.id.clone(), index))
        });
        match live {
            Some((id, _))
                if self
                    .running_since
                    .as_ref()
                    .is_none_or(|(old, _)| old != &id) =>
            {
                self.running_since = Some((id, Instant::now()));
            }
            Some(_) => {}
            None => self.running_since = None,
        }
    }

    /// Whether the viewport currently follows the transcript tail.
    #[cfg(test)]
    #[must_use]
    pub const fn follows_tail(&self) -> bool {
        self.follow_tail
    }

    /// Sets the running-turn marker painted after the live tail. Passing
    /// `None` removes it without touching the canonical transcript or anchor.
    pub fn set_activity(&mut self, facts: Option<margarita_ui::throbber::Facts>) {
        self.activity = facts;
    }

    /// Sets the in-flight turn's ephemeral live surface, painted after
    /// the canonical tail and before the activity row. Passing None
    /// (the turn ended) removes it without touching transcript rows.
    pub fn set_live(&mut self, live: Option<Arc<LiveState>>) {
        let unchanged = match (&self.live, &live) {
            (Some(current), Some(next)) => Arc::ptr_eq(current, next),
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            self.live_cache = None;
        }
        self.live = live;
    }

    /// The live lines for the current state at `width`, building at
    /// most the last `wanted` of them. The result is cached by Arc
    /// identity: a repaint that finds the same state (a spinner tick,
    /// a resize that grows the viewport past a complete entry) reuses
    /// the cached lines instead of re-sanitizing and re-wrapping.
    fn live_lines_for(&mut self, width: u16, wanted: usize) -> Arc<[Line<'static>]> {
        let Some(state) = self.live.clone() else {
            self.live_cache = None;
            return Arc::from(Vec::<Line<'static>>::new());
        };
        if let Some(cache) = &self.live_cache {
            if Arc::ptr_eq(&cache.state, &state)
                && cache.width == width
                && (cache.complete || wanted <= cache.lines.len())
            {
                return Arc::clone(&cache.lines);
            }
        }
        let lines = live_lines(&state, usize::from(width), wanted);
        let complete = lines.len() < wanted;
        let cached: Arc<[Line<'static>]> = Arc::from(lines);
        self.live_cache = Some(LiveCache {
            state,
            width,
            complete,
            lines: Arc::clone(&cached),
        });
        cached
    }

    /// The currently cached live lines, for tests asserting that an
    /// unchanged live state reuses the cache instead of rebuilding.
    #[cfg(test)]
    fn live_cache_lines(&self) -> Option<Arc<[Line<'static>]>> {
        self.live_cache
            .as_ref()
            .map(|cache| Arc::clone(&cache.lines))
    }

    /// Draws only rows needed for the current viewport.
    pub fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }

        let inner = Block::default().borders(Borders::NONE).inner(area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        self.line_hits.clear();

        if self.follow_tail {
            self.render_tail(frame, inner);
        } else {
            self.render_anchor(frame, inner);
        }
        self.paint_new_pill(frame, inner);
    }

    /// Largest laid-out line count of any single presentation row.
    /// Row budgets bound one row's layout, not the transcript total:
    /// ten thousand short messages legitimately lay out ten thousand
    /// two-line rows, while a 400-line diff painting unbounded would
    /// put hundreds of lines into one row.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn largest_row_line_count(&self, width: u16) -> usize {
        self.row_line_counts(width).into_iter().max().unwrap_or(0)
    }

    /// Laid-out line count of every presentation row, in row order.
    /// A non-ignored complexity guard can assert over the whole vector:
    /// every row resolved its source item (a missed lookup lays out as
    /// zero lines) without paying for a buffer tall enough to paint
    /// the full history.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn row_line_counts(&self, width: u16) -> Vec<usize> {
        (0..self.state.ids().len())
            .map(|index| self.row_lines(index, width).len())
            .collect()
    }

    /// While reading history, rows that arrived since leaving the tail are
    /// counted in a small pill centered on the bottom row. Clicking it (or
    /// Ctrl+End) returns to the tail.
    /// Count of Content rows whose source is user/assistant text.
    fn message_count(&self) -> usize {
        self.message_total
    }

    /// The one full-history count, run on snapshot apply; the pill reads
    /// the maintained total thereafter.
    fn compute_message_total(&self) -> usize {
        (0..self.state.ids().len())
            .filter(|&index| {
                self.state
                    .row(index)
                    .is_some_and(|row| row.kind == PresentationKind::Content)
                    && self
                        .state
                        .row(index)
                        .and_then(|row| self.source_item(row))
                        .is_some_and(|item| {
                            matches!(item.kind, ItemKind::AssistantText | ItemKind::UserText)
                        })
            })
            .count()
    }

    /// Moves between following the tail and reading history. Leaving the tail
    /// records how many messages existed at that moment, so the pill counts
    /// what arrives after the reader left, whether or not a frame was drawn in
    /// between. Returning to the tail clears the baseline.
    fn set_follow_tail(&mut self, follow: bool) {
        if follow {
            self.messages_when_left = None;
        } else if self.follow_tail {
            self.messages_when_left = Some(self.message_count());
        }
        self.follow_tail = follow;
    }

    fn paint_new_pill(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.pill = None;
        if self.follow_tail {
            return;
        }
        let current = self.message_count();
        let baseline = self.messages_when_left.unwrap_or(current);
        let new = current.saturating_sub(baseline);
        let text = if new > 0 {
            let noun = if new == 1 { "message" } else { "messages" };
            format!(" {new} new {noun} (ctrl+End) ↓ ")
        } else {
            " Jump to bottom (ctrl+End) ↓ ".to_owned()
        };
        let width = u16::try_from(text.width())
            .unwrap_or(u16::MAX)
            .min(area.width);
        let pill = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + area.height.saturating_sub(1),
            width,
            1,
        );
        frame.render_widget(ratatui::widgets::Clear, pill);
        frame.render_widget(
            Line::from(text).style(
                Style::default()
                    .fg(margarita_ui::theme::PILL_FG)
                    .bg(margarita_ui::theme::PILL_BG),
            ),
            pill,
        );
        self.pill = Some(pill);
    }

    /// Whether a click at this cell hit the `↓ N new` pill.
    #[must_use]
    pub fn pill_at(&self, column: u16, row: u16) -> bool {
        self.pill.is_some_and(|pill| {
            row == pill.y && column >= pill.x && column < pill.x.saturating_add(pill.width)
        })
    }

    fn render_tail(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let mut visible = Vec::new();
        // The reference view adds one row of space above the indicator. Reserve
        // both rows before selecting visible rows so the live turn cannot push
        // its own latest output off the viewport.
        let activity_rows = 2 * usize::from(self.activity.is_some());
        // Separator row plus at least one canonical row stay unclaimed.
        let live_wanted = usize::from(area.height).saturating_sub(activity_rows + 2);
        let live_lines = self.live_lines_for(area.width, live_wanted);
        let live_separator = usize::from(!live_lines.is_empty());
        // Keep at least one canonical row visible when the area allows.
        let live_take = live_lines
            .len()
            .min(usize::from(area.height).saturating_sub(activity_rows + live_separator + 1));
        let mut remaining =
            usize::from(area.height).saturating_sub(activity_rows + live_take + live_separator);
        for row_index in (0..self.state.ids().len()).rev() {
            let lines = self.row_lines(row_index, area.width);
            let take = lines.len().min(remaining);
            if take > 0 {
                visible.push((row_index, lines, take));
                remaining -= take;
            }
            if remaining == 0 {
                break;
            }
        }

        let mut y = area.y;
        self.header_shown = 0;
        let reached_top = visible
            .last()
            .is_none_or(|(index, lines, take)| *index == 0 && *take == lines.len());
        if reached_top && self.header_available() && remaining > 0 {
            let shown = self.header.len().min(remaining);
            for line in self.header[self.header.len() - shown..].iter().cloned() {
                frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
                y = y.saturating_add(1);
            }
        }
        self.anchor = visible.last().and_then(|(index, lines, take)| {
            let id = self.state.ids().get(*index)?.clone();
            let line = lines.get(lines.len().saturating_sub(*take))?;
            Some(Anchor {
                id,
                source: self.state.canonical_for_row(*index),
                byte_offset: line.start,
            })
        });
        for (row_index, lines, take) in visible.into_iter().rev() {
            let start = lines.len().saturating_sub(take);
            for line in lines.iter().skip(start) {
                if y >= area.y.saturating_add(area.height) {
                    break;
                }
                self.paint_line(frame, area, y, row_index, line);
                y = y.saturating_add(1);
            }
        }
        if live_take > 0 {
            y = y.saturating_add(1);
            let bottom = area.y.saturating_add(area.height);
            for line in live_lines.iter().skip(live_lines.len() - live_take) {
                if y >= bottom {
                    break;
                }
                frame.render_widget(line.clone(), Rect::new(area.x, y, area.width, 1));
                y = y.saturating_add(1);
            }
        }
        if let Some(facts) = &self.activity {
            let bottom = area.y.saturating_add(area.height);
            // marginTop={1} in throbber-view.tsx: one blank row separates the
            // indicator from the turn's last output.
            y = y.saturating_add(1);
            if y < bottom {
                let now_ms = margarita_ui::throbber::now_ms();
                let resolved =
                    margarita_ui::throbber::describe(facts, now_ms, usize::from(area.width));
                let mut spans = Vec::new();
                // The reference paints a static row dim and an animated row
                // with the accent shimmer. Both keep the same glyph and text.
                let glyph_color = if resolved.animated {
                    blend(
                        blend_accent(resolved.shimmer.first().copied().unwrap_or(0)),
                        margarita_ui::theme::ERROR,
                        facts.stall,
                    )
                } else {
                    margarita_ui::theme::DIM
                };
                spans.push(Span::styled(
                    resolved.glyph.to_owned(),
                    Style::default().fg(glyph_color),
                ));
                if !resolved.label.is_empty() {
                    spans.push(Span::raw(" "));
                    for (index, grapheme) in resolved.label.graphemes(true).enumerate() {
                        let color = if resolved.animated {
                            blend(
                                blend_accent(resolved.shimmer.get(index).copied().unwrap_or(0)),
                                margarita_ui::theme::ERROR,
                                facts.stall,
                            )
                        } else {
                            margarita_ui::theme::DIM
                        };
                        spans.push(Span::styled(
                            grapheme.to_owned(),
                            Style::default().fg(color),
                        ));
                    }
                }
                if !resolved.meta.is_empty() {
                    if !resolved.label.is_empty() {
                        spans.push(Span::raw(" "));
                    }
                    spans.push(Span::styled(
                        resolved.meta,
                        Style::default().fg(margarita_ui::theme::DIM),
                    ));
                }
                frame.render_widget(Line::from(spans), Rect::new(area.x, y, area.width, 1));
            }
        }
    }

    fn render_anchor(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let Some(anchor) = self.current_anchor(area.width, area.height) else {
            self.set_follow_tail(true);
            self.render_tail(frame, area);
            return;
        };
        let mut anchor = anchor;
        let mut row_index = self.row_index(&anchor.id).unwrap_or_else(|| {
            anchor
                .source
                .as_ref()
                .and_then(|source| self.state.row_index_for(source))
                .or_else(|| {
                    anchor
                        .source
                        .as_ref()
                        .and_then(|source| self.nearest_row(source, &self.items))
                })
                .unwrap_or(0)
        });
        if self.row_index(&anchor.id).is_none() {
            if let Some(replacement) = self.anchor_at(row_index) {
                anchor = replacement;
            }
        }
        let mut lines = self.row_lines(row_index, area.width);
        let mut line_index = line_index_at(&lines, anchor.byte_offset);
        let sticky = if self.header_shown > 0 {
            None
        } else {
            self.sticky_prompt(&anchor, row_index, line_index)
        };
        let mut y = area.y;
        if self.header_shown > 0 {
            let header = self.header[self.header.len() - self.header_shown..].to_vec();
            for line in header {
                if y >= area.y.saturating_add(area.height) {
                    break;
                }
                frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
                y = y.saturating_add(1);
            }
        }

        while y < area.y.saturating_add(area.height) {
            if let Some(line) = lines.get(line_index) {
                self.paint_line(frame, area, y, row_index, line);
                y = y.saturating_add(1);
                line_index += 1;
            } else if row_index + 1 < self.state.ids().len() {
                row_index += 1;
                lines = self.row_lines(row_index, area.width);
                line_index = 0;
            } else {
                break;
            }
        }
        if let Some(prompt) = sticky {
            self.paint_sticky_prompt(frame, area, prompt);
        }
    }

    /// The newest user prompt the reader has scrolled past, if any. Only the
    /// reading position pins it: a followed tail lets the prompt scroll away.
    fn sticky_prompt(&self, anchor: &Anchor, top_row: usize, top_line: usize) -> Option<usize> {
        let key = (
            anchor.id.clone(),
            anchor.byte_offset,
            top_row,
            top_line,
            self.snapshot_rev,
        );
        if let Some((cached_key, value)) = self.sticky_cache.borrow().as_ref() {
            if *cached_key == key {
                return *value;
            }
        }
        // Line 0 is the block's blank row and line 1 its `> ` line; once that
        // line is above the viewport the prompt itself has been passed.
        let value = (|| {
            let first = if top_line > 1 {
                top_row
            } else {
                top_row.checked_sub(1)?
            };
            (0..=first).rev().find(|&index| {
                self.state
                    .row(index)
                    .filter(|row| row.kind == PresentationKind::Content)
                    .and_then(|row| self.source_item(row))
                    .is_some_and(|item| item.kind == ItemKind::UserText)
            })
        })();
        *self.sticky_cache.borrow_mut() = Some((key, value));
        value
    }

    /// Paints the prompt's first line over the top row, clipped to one row.
    /// The covered transcript line stays reachable by scrolling one row.
    fn paint_sticky_prompt(&mut self, frame: &mut Frame<'_>, area: Rect, row_index: usize) {
        if area.height < 2 {
            return;
        }
        let lines = self.row_lines(row_index, area.width);
        let Some(line) = lines.get(1).cloned() else {
            return;
        };
        // A click on the pinned row must not open whatever it covers.
        self.line_hits.retain(|(y, _)| *y != area.y);
        frame.render_widget(
            ratatui::widgets::Clear,
            Rect::new(area.x, area.y, area.width, 1),
        );
        self.paint_line(frame, area, area.y, row_index, &line);
    }

    fn paint_line(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        y: u16,
        row_index: usize,
        line: &LayoutLine,
    ) {
        let Some(row) = self.state.row(row_index) else {
            return;
        };
        // The selected item's first painted line takes the reference focus
        // treatment: accent text, a marker in the focus slot and an (Enter)
        // hint. The hint is appended only when the whole line plus hint
        // fits the row; otherwise the title is truncated cumulatively to
        // the row width and the hint is omitted.
        let focused = line.hit.is_some()
            && line.hit == self.focused
            && !self
                .line_hits
                .iter()
                .any(|(_, hit)| Some(hit) == line.hit.as_ref());
        if let Some(hit) = &line.hit {
            self.line_hits.push((y, hit.clone()));
        }
        let width_limit = usize::from(area.width);
        let rect = Rect::new(area.x, y, area.width, 1);
        if focused {
            let accent = Style::default().fg(margarita_ui::theme::ACCENT);
            let mut spans: Vec<Span<'static>> = line
                .spans
                .iter()
                .map(|span| {
                    Span::styled(span.content.as_ref().to_owned(), span.style.patch(accent))
                })
                .collect();
            if let Some(first) = spans.first_mut() {
                if let Some(rest) = first.content.strip_prefix("   ") {
                    let rest = rest.to_owned();
                    first.content = format!("▸  {rest}").into();
                }
            }
            let used: usize = spans
                .iter()
                .map(|span| display_width(span.content.as_ref()))
                .sum();
            const HINT: &str = "  (Enter)";
            if used + HINT.width() <= width_limit {
                spans.push(Span::styled(HINT, accent));
            } else {
                spans = fit_spans(spans, width_limit);
            }
            frame.buffer_mut().set_style(rect, accent);
            let mut x = area.x;
            for span in &spans {
                if x >= area.x.saturating_add(area.width) {
                    break;
                }
                let room = usize::from(area.x.saturating_add(area.width).saturating_sub(x));
                let (next, _) =
                    frame
                        .buffer_mut()
                        .set_stringn(x, y, span.content.as_ref(), room, span.style);
                x = next;
            }
            return;
        }
        // Block separators stay unstyled so a user prompt's background never
        // bleeds into the blank row above it.
        let blank = line.spans.iter().all(|span| span.content.trim().is_empty());
        let style = if blank {
            Style::default()
        } else {
            self.row_style(row)
        };
        // Paint spans directly into the buffer: no per-row Vec or Paragraph
        // allocation for the unfocused path.
        frame.buffer_mut().set_style(rect, style);
        let mut x = area.x;
        let right = area.x.saturating_add(area.width);
        for span in &line.spans {
            if x >= right {
                break;
            }
            let room = usize::from(right.saturating_sub(x));
            let (next, _) = frame.buffer_mut().set_stringn(
                x,
                y,
                span.content.as_ref(),
                room,
                style.patch(span.style),
            );
            x = next;
        }
    }

    fn row_lines(&self, row_index: usize, width: u16) -> Arc<[LayoutLine]> {
        let Some(row) = self.state.row(row_index) else {
            return Arc::from([]);
        };
        let item = (row.kind == PresentationKind::Content)
            .then(|| self.source_item(row))
            .flatten();
        // Detailed mode hides protocol scaffolding, but a background
        // agent notice is conversation evidence: it stays visible.
        if self.detailed
            && item.is_some_and(|item| {
                is_noisy_detailed_row(item.kind) && background_notice(item).is_none()
            })
        {
            return Arc::from([]);
        }
        let shell_size = (row.kind == PresentationKind::Shell)
            .then(|| self.source_item(row))
            .flatten()
            .and_then(|item| item.shell_id.clone())
            .and_then(|id| self.shell_sizes.get(&id).copied());
        let context = blocks::Context {
            shell_size,
            width: usize::from(width.max(1)),
            mode: if self.detailed {
                blocks::Mode::Detailed
            } else {
                blocks::Mode::Compact
            },
            groups: &self.expanded_groups,
            tools: &self.expanded_tools,
            child_pages: &self.child_pages,
            background_hint: self.background_hint(),
            reduced_motion: self.reduced_motion,
            running_seen: &self.running_seen,
        };
        // Local disclosures and live hints change the layout without changing
        // the row's content revision, so those layouts are never cached.
        // Any running child can paint time-varying facts (the blink dot,
        // a shell-tail elapsed label) even when the row status itself is
        // not Running, so no row with a running child is cacheable.
        let cacheable = !row
            .first_source()
            .is_some_and(|source| self.state.is_expanded(source))
            && !blocks::locally_expanded(row, &context)
            && row.status != ItemStatus::Running
            && !row
                .children
                .iter()
                .any(|child| child.status == ItemStatus::Running);
        // The complete cache key covers every Context input that can change
        // the layout. It is built only on the cacheable path so a hit stays
        // cheap; the lookup still runs before any content work (including
        // sanitize). One Context serves every segment on the row, so the
        // key carries each painted segment's page, in segment order.
        let cache_key = cacheable.then(|| {
            let child_pages: Vec<(TranscriptItemId, Option<usize>)> =
                blocks::segments(&row.children, context.mode)
                    .iter()
                    .map(|segment| {
                        let group_id = row.children[segment.range.start].id.clone();
                        let page = self.child_pages.get(&group_id).copied();
                        (group_id, page)
                    })
                    .collect();
            LayoutCacheKey {
                id: row.id.clone(),
                revision: row.content_rev,
                width,
                detailed: self.detailed,
                child_pages,
                shell_size,
                background_hint: context.background_hint,
                reduced_motion: self.reduced_motion,
            }
        });
        if let Some(cache_key) = &cache_key {
            if let Some(lines) = self.layout_cache.borrow_mut().get(cache_key) {
                return lines;
            }
        }
        let (lines, _length) = match row.kind {
            PresentationKind::Shell => {
                let source = self.source_item(row);
                let expanded = row
                    .first_source()
                    .is_some_and(|source| self.state.is_expanded(source));
                let lines = blocks::shell(
                    row,
                    source.and_then(|item| item.exit_code),
                    source.map(|item| item.body.as_str()),
                    &context,
                    Hit::Row(row.id.clone()),
                    expanded,
                );
                (lines, 0)
            }
            PresentationKind::Routine | PresentationKind::Activity if !row.children.is_empty() => {
                (blocks::routine(row, &context), 0)
            }
            _ => self.content_lines(row, item, context.width),
        };
        let lines = Arc::from(lines);
        // The cache itself enforces the total byte bound; a long row is
        // cached on repaint instead of being re-laid out every frame.
        if let Some(cache_key) = cache_key {
            self.layout_cache
                .borrow_mut()
                .insert(cache_key, Arc::clone(&lines));
        }
        lines
    }

    /// Finds the stable split point: just after the last blank-line
    /// separator outside fenced code blocks, backing off when the line
    /// after the split is indented (a list continuation). Returns None
    /// when no candidate reaches `min_bytes`.
    fn stream_split(source: &str, min_bytes: usize) -> Option<usize> {
        let mut candidates: Vec<usize> = Vec::new();
        let mut in_fence = false;
        let mut previous_blank_end: Option<usize> = None;
        let mut offset = 0usize;
        for line in source.split_inclusive('\n') {
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
            }
            let is_blank = line.trim().is_empty();
            if is_blank && !in_fence {
                previous_blank_end = Some(offset + line.len());
            }
            offset += line.len();
            if !is_blank {
                if let Some(split) = previous_blank_end.take() {
                    candidates.push(split);
                }
            }
        }
        candidates.reverse();
        for split in candidates {
            if split < min_bytes {
                continue;
            }
            let after = &source[split..];
            let next_line = after.lines().next().unwrap_or("");
            if next_line.starts_with(|ch: char| ch.is_whitespace()) {
                continue;
            }
            return Some(split);
        }
        None
    }

    /// Byte-bounded fallback split for a long single-paragraph stream
    /// with no blank-line separator: the last word boundary (a space
    /// or newline outside fenced code) leaving a tail of at most
    /// 4 KiB, or the first boundary past `min_bytes` while the message
    /// is still short. The split sits on the boundary character
    /// itself, so no word is ever cut and the tail always starts with
    /// content (an indented continuation line is never chosen).
    fn stream_split_fallback(source: &str, min_bytes: usize) -> Option<usize> {
        const STREAM_TAIL_BYTES: usize = 4096;
        if source.len() <= min_bytes {
            return None;
        }
        let target = source.len().saturating_sub(STREAM_TAIL_BYTES);
        let mut in_fence = false;
        let mut offset = 0usize;
        let mut first_past_min: Option<usize> = None;
        let mut last_at_or_before_target: Option<usize> = None;
        for line in source.split_inclusive('\n') {
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
                offset += line.len();
                continue;
            }
            if !in_fence {
                for (index, character) in line.char_indices() {
                    if character != ' ' && character != '\n' {
                        continue;
                    }
                    let split = offset + index;
                    if split < min_bytes || split == 0 || split >= source.len() {
                        continue;
                    }
                    let after = &source[split + character.len_utf8()..];
                    if after.is_empty() || after.starts_with(|ch: char| ch.is_whitespace()) {
                        continue;
                    }
                    if first_past_min.is_none() {
                        first_past_min = Some(split);
                    }
                    if split <= target {
                        last_at_or_before_target = Some(split);
                    }
                }
            }
            offset += line.len();
        }
        if target >= min_bytes {
            last_at_or_before_target.or(first_past_min)
        } else {
            first_past_min
        }
    }

    fn stream_hash(bytes: &[u8]) -> u64 {
        use std::hash::Hash;
        use std::hash::Hasher;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        hasher.finish()
    }

    /// Prose and notices: one blank row, then the reference marker gutter
    /// (`> ` for the user, `● ` for the assistant).
    fn content_lines(
        &self,
        row: &PresentationRow,
        item: Option<&TranscriptItem>,
        width_cells: usize,
    ) -> (Vec<LayoutLine>, usize) {
        let mut lines = vec![LayoutLine {
            spans: vec![Span::raw(String::new())],
            start: 0,
            hit: None,
        }];
        // Parse the background notice once and match on it directly, so
        // the arm neither re-checks nor re-parses what its guard proved.
        let system_notice = match item {
            Some(item) if item.kind == ItemKind::System => background_notice(item),
            _ => None,
        };
        let length = match (item, &system_notice) {
            (Some(item), _)
                if matches!(item.kind, ItemKind::AssistantText | ItemKind::UserText) =>
            {
                let source = sanitize(if item.body.is_empty() {
                    &item.heading
                } else {
                    &item.body
                });
                // A long streaming assistant reply re-renders only its
                // tail: the stable prefix (up to the last blank-line
                // separator outside fences) is cached by content hash.
                if item.kind == ItemKind::AssistantText {
                    let paragraph_split = Self::stream_split(&source, 2048);
                    let split =
                        paragraph_split.or_else(|| Self::stream_split_fallback(&source, 2048));
                    let paragraph = paragraph_split.is_some();
                    if let Some(split) = split {
                        let prefix_hash = Self::stream_hash(&source.as_bytes()[..split]);
                        // Reuse the cached prefix on an exact hash hit, or
                        // extend it by rendering only the delta when the
                        // stream appended past the cached split (same id,
                        // width and mode, and the cached prefix bytes are
                        // unchanged). A moved split otherwise re-renders
                        // the whole prefix on every delta, so per-delta
                        // work grew with the message instead of the delta.
                        let cached: Option<(Arc<[LayoutLine]>, usize, Option<usize>)> = {
                            let cache = self.stream_prefix.borrow();
                            let entry = cache.as_ref().filter(|entry| {
                                entry.id == row.id
                                    && entry.width == width_cells as u16
                                    && entry.detailed == self.detailed
                                    && entry.paragraph == paragraph
                            });
                            match entry {
                                Some(entry)
                                    if entry.prefix_len == split
                                        && entry.prefix_hash == prefix_hash =>
                                {
                                    Some((Arc::clone(&entry.lines), entry.rendered_len, None))
                                }
                                Some(entry)
                                    if entry.prefix_len < split
                                        && Self::stream_hash(
                                            &source.as_bytes()[..entry.prefix_len],
                                        ) == entry.prefix_hash =>
                                {
                                    Some((
                                        Arc::clone(&entry.lines),
                                        entry.rendered_len,
                                        Some(entry.prefix_len),
                                    ))
                                }
                                _ => None,
                            }
                        };
                        let (prefix_lines, rendered_len): (Arc<[LayoutLine]>, usize) = match cached
                        {
                            Some((lines, rendered_len, None)) => (lines, rendered_len),
                            Some((old_lines, old_rendered_len, Some(old_split_len))) => {
                                let delta =
                                    markdown::render(&source[old_split_len..split], width_cells);
                                let (extended, rendered_len) = if paragraph {
                                    // The cached split was a blank-line split, so
                                    // the delta starts at a paragraph boundary
                                    // outside any fence, exactly like the tail:
                                    // rendering it alone matches the whole render.
                                    let delta_len = delta.text.len();
                                    let mut extended: Vec<LayoutLine> =
                                        old_lines.iter().cloned().collect();
                                    extended.push(LayoutLine {
                                        spans: vec![Span::raw("  ")],
                                        start: old_rendered_len + 1,
                                        hit: None,
                                    });
                                    let mut delta_lines = wrap_text(
                                        &delta.text,
                                        &delta.styles,
                                        width_cells,
                                        Some("  "),
                                    );
                                    for line in &mut delta_lines {
                                        line.start += old_rendered_len + 2;
                                    }
                                    extended.extend(delta_lines);
                                    (extended, old_rendered_len + 2 + delta_len)
                                } else {
                                    // Fallback delta starts mid-paragraph at a
                                    // word boundary: merge it into the last
                                    // cached line and rewrap only that seam,
                                    // so the result wraps exactly like the
                                    // whole-message render.
                                    let (extended, added) = append_rendered_chunk(
                                        old_lines.iter().cloned().collect(),
                                        &delta.text,
                                        &delta.styles,
                                        width_cells,
                                    );
                                    (extended, old_rendered_len + added)
                                };
                                let wrapped = Arc::from(extended);
                                *self.stream_prefix.borrow_mut() = Some(StreamPrefix {
                                    id: row.id.clone(),
                                    width: width_cells as u16,
                                    detailed: self.detailed,
                                    prefix_len: split,
                                    prefix_hash,
                                    rendered_len,
                                    paragraph,
                                    lines: Arc::clone(&wrapped),
                                });
                                (wrapped, rendered_len)
                            }
                            None => {
                                let prefix = markdown::render(&source[..split], width_cells);
                                let rendered_len = prefix.text.len();
                                let wrapped = wrap_text(
                                    &prefix.text,
                                    &prefix.styles,
                                    width_cells,
                                    Some("● "),
                                );
                                let wrapped = Arc::from(wrapped);
                                *self.stream_prefix.borrow_mut() = Some(StreamPrefix {
                                    id: row.id.clone(),
                                    width: width_cells as u16,
                                    detailed: self.detailed,
                                    prefix_len: split,
                                    prefix_hash,
                                    rendered_len,
                                    paragraph,
                                    lines: Arc::clone(&wrapped),
                                });
                                (wrapped, rendered_len)
                            }
                        };
                        if paragraph {
                            lines.extend(prefix_lines.iter().cloned());
                            // The split sits on a blank-line separator, but
                            // rendering trims the prefix's trailing newlines
                            // and the tail starts at the next paragraph, so
                            // without a synthesized blank layout line the two
                            // paragraphs merge. The whole-message render
                            // separates them with two newlines: the first
                            // ends the prefix line, the second is the blank.
                            let separator_len = 2usize;
                            lines.push(LayoutLine {
                                spans: vec![Span::raw("  ")],
                                start: rendered_len + 1,
                                hit: None,
                            });
                            let tail = markdown::render(&source[split..], width_cells);
                            let mut tail_lines =
                                wrap_text(&tail.text, &tail.styles, width_cells, Some("  "));
                            // Tail starts index into the rendered tail text;
                            // rebase by the rendered prefix length plus the
                            // synthesized separator, never by the source
                            // split, or the starts go non-monotonic wherever
                            // rendering changed the prefix length.
                            for line in &mut tail_lines {
                                line.start += rendered_len + separator_len;
                            }
                            let rendered_total = rendered_len + separator_len + tail.text.len();
                            lines.extend(tail_lines);
                            rendered_total
                        } else {
                            // Fallback tail: the split is a word boundary
                            // mid-paragraph, so the tail merges into the
                            // last prefix line instead of starting a new
                            // paragraph. Rewrapping only that seam keeps
                            // the layout identical to the whole render.
                            let tail = markdown::render(&source[split..], width_cells);
                            let prefix_vec: Vec<LayoutLine> =
                                prefix_lines.iter().cloned().collect();
                            let (merged, added) = append_rendered_chunk(
                                prefix_vec,
                                &tail.text,
                                &tail.styles,
                                width_cells,
                            );
                            lines.extend(merged);
                            rendered_len + added
                        }
                    } else {
                        let prose = markdown::render(&source, width_cells);
                        lines.extend(wrap_text(
                            &prose.text,
                            &prose.styles,
                            width_cells,
                            Some("● "),
                        ));
                        prose.text.len()
                    }
                } else {
                    let (text, styles) = cut_long_prompt(&source);
                    let prose = markdown::Markdown { text, styles };
                    lines.extend(wrap_text(
                        &prose.text,
                        &prose.styles,
                        width_cells,
                        Some("> "),
                    ));
                    prose.text.len()
                }
            }
            (Some(item), Some(notice)) => {
                let bullet_color = match notice.outcome {
                    NoticeOutcome::Failed => margarita_ui::theme::ERROR,
                    NoticeOutcome::Succeeded => margarita_ui::theme::SUCCESS,
                    NoticeOutcome::Running | NoticeOutcome::Unclassified => {
                        margarita_ui::theme::DIM
                    }
                };
                let verb = if notice.outcome.is_finished() {
                    "finished"
                } else {
                    "running"
                };
                let title = match &notice.name {
                    Some(name) => format!("Agent {name} {verb}"),
                    None => format!("Agent {verb}"),
                };
                lines.push(LayoutLine {
                    spans: vec![
                        Span::styled("● ", Style::default().fg(bullet_color)),
                        Span::styled(title, Style::default().fg(margarita_ui::theme::TEXT)),
                    ],
                    start: 0,
                    hit: None,
                });
                let text = format!("  {}", sanitize(&item.body));
                // Error prose stays white under the red bullet; a
                // successful notice's prose keeps the DIM tone.
                let prose_color = if notice.outcome.is_failed() {
                    margarita_ui::theme::TEXT
                } else {
                    margarita_ui::theme::DIM
                };
                lines.extend(wrap_text(
                    &text,
                    &[(0..text.len(), Style::default().fg(prose_color))],
                    width_cells,
                    None,
                ));
                text.len()
            }
            (Some(item), _) if item.kind == ItemKind::Reasoning => {
                // `strings.transcript.reasoning`: the heading, then the
                // supplied text within the mode's reasoning budget.
                let style = Style::default()
                    .fg(margarita_ui::theme::DIM)
                    .add_modifier(Modifier::ITALIC);
                let heading = "∴ Reasoning (model-provided)";
                lines.extend(wrap_text(
                    heading,
                    &[(0..heading.len(), style)],
                    width_cells,
                    None,
                ));
                let budget = if self.detailed { 80 } else { 12 };
                let body = sanitize(&item.body);
                let rows: Vec<&str> = body.trim_end().lines().collect();
                for row in rows.iter().take(budget) {
                    let text = format!("  {row}");
                    lines.extend(wrap_text(
                        &text,
                        &[(0..text.len(), style)],
                        width_cells,
                        None,
                    ));
                }
                if rows.len() > budget {
                    let text = format!(
                        "  … {} more rows · inspect to read the rest",
                        rows.len() - budget
                    );
                    lines.extend(wrap_text(
                        &text,
                        &[(0..text.len(), style)],
                        width_cells,
                        None,
                    ));
                }
                heading.len() + body.len()
            }
            // The reference notice node: two-space indent, toned by status.
            // Marker rows (interrupted turns) keep the result gutter in both
            // modes now that A7 publishes them in Compact too.
            (item, _) => {
                let source = item.map_or(row.heading.as_str(), |item| {
                    if item.body.is_empty() {
                        item.heading.as_str()
                    } else {
                        item.body.as_str()
                    }
                });
                let tone = if row.status == ItemStatus::Failed {
                    margarita_ui::theme::ERROR
                } else {
                    margarita_ui::theme::DIM
                };
                let is_marker = item.is_some_and(|item| item.kind == ItemKind::Marker);
                let text = if is_marker {
                    format!("  ⎿  {}", sanitize(source))
                } else {
                    format!("  {}", sanitize(source))
                };
                lines.extend(wrap_text(
                    &text,
                    &[(0..text.len(), Style::default().fg(tone))],
                    width_cells,
                    None,
                ));
                text.len()
            }
        };
        // The blank separator owns offset 0, so every prose line is shifted
        // by one: two lines sharing an offset would trap the reading anchor.
        for line in lines.iter_mut().skip(1) {
            line.start += 1;
        }
        (lines, length + 1)
    }

    /// Rebuilds the identity index from the new canonical snapshot. This is
    /// the only full pass over history; per-row work afterwards is a lookup.
    fn reindex(&mut self) {
        self.source_index.clear();
        for item in self.items.iter() {
            self.source_index.insert(item.id.clone(), Arc::clone(item));
        }
    }

    fn source_item(&self, row: &PresentationRow) -> Option<&TranscriptItem> {
        self.source_index.get(row.item.as_ref()?).map(Arc::as_ref)
    }

    fn row_style(&self, row: &PresentationRow) -> Style {
        if row.kind == PresentationKind::Content {
            if let Some(item) = self.source_item(row) {
                if item.kind == ItemKind::UserText {
                    return Style::default()
                        .fg(margarita_ui::theme::USER_FG)
                        .bg(margarita_ui::theme::USER_BG);
                }
            }
            return Style::default().fg(margarita_ui::theme::TEXT);
        }

        match row.kind {
            PresentationKind::Content => Style::default().fg(margarita_ui::theme::TEXT),
            PresentationKind::Routine => Style::default().fg(margarita_ui::theme::DIM),
            PresentationKind::Activity => match row.status {
                projection::ItemStatus::Failed => Style::default().fg(margarita_ui::theme::ERROR),
                projection::ItemStatus::Running => Style::default()
                    .fg(margarita_ui::theme::BACKGROUND_WORK)
                    .add_modifier(Modifier::BOLD),
                _ => Style::default().fg(margarita_ui::theme::WARNING),
            },
            PresentationKind::Shell => match row.status {
                ItemStatus::Running => Style::default()
                    .fg(margarita_ui::theme::BACKGROUND_WORK)
                    .add_modifier(Modifier::BOLD),
                ItemStatus::Failed => Style::default().fg(margarita_ui::theme::ERROR),
                _ => Style::default().fg(margarita_ui::theme::SELECTION),
            },
        }
    }

    fn anchor_at(&self, index: usize) -> Option<Anchor> {
        let id = self.state.ids().get(index)?.clone();
        Some(Anchor {
            id,
            source: self.state.canonical_for_row(index),
            byte_offset: 0,
        })
    }

    /// Nearest surviving row in canonical order, preferring older content.
    fn nearest_row(&self, source: &TranscriptItemId, items: &TranscriptRows) -> Option<usize> {
        let position = items.iter().position(|item| &item.id == source)?;
        for candidate in items
            .iter()
            .take(position)
            .rev()
            .chain(items.iter().skip(position + 1))
        {
            if let Some(index) = self.state.row_index_for(&candidate.id) {
                return Some(index);
            }
        }
        None
    }

    fn restore_anchor(&mut self, mut anchor: Anchor, old_items: &TranscriptRows) {
        if self.row_index(&anchor.id).is_none() {
            if self.state.ids().is_empty() {
                self.set_follow_tail(true);
                self.anchor = None;
                return;
            }
            // The anchored row is gone. Move to its nearest surviving
            // neighbour, or, when nothing from the old list survives, to the
            // row at its old canonical position clamped to the new bottom.
            // Never row 0: that is a jump to the top of history.
            let last = self.state.ids().len() - 1;
            let index = anchor
                .source
                .as_ref()
                .and_then(|source| {
                    self.state
                        .row_index_for(source)
                        .or_else(|| self.nearest_row(source, old_items))
                        .or_else(|| {
                            let old_position = old_items
                                .iter()
                                .position(|item| Some(&item.id) == anchor.source.as_ref())?;
                            Some(old_position.min(last))
                        })
                })
                .unwrap_or(last);
            if let Some(replacement) = self.anchor_at(index) {
                // Keep the line offset: the reader's place within the part
                // is the same even though the part's identity changed.
                anchor = Anchor {
                    byte_offset: anchor.byte_offset,
                    ..replacement
                };
            }
        }
        self.anchor = Some(anchor);
    }

    /// The viewport's top line. While following the tail there is no stored
    /// anchor, so it is the line `height - 1` lines above the last one: the
    /// top of what the tail view shows. Scrolling starts from there, so a
    /// small wheel step moves the view by that step and no more.
    fn current_anchor(&self, width: u16, height: u16) -> Option<Anchor> {
        if let Some(anchor) = &self.anchor {
            return Some(anchor.clone());
        }
        let mut index = self.state.ids().len().checked_sub(1)?;
        let mut lines = self.row_lines(index, width);
        let mut line = lines.len().saturating_sub(1);
        for _ in 1..usize::from(height.max(1)) {
            if line > 0 {
                line -= 1;
            } else if index > 0 {
                index -= 1;
                lines = self.row_lines(index, width);
                line = lines.len().saturating_sub(1);
            } else {
                break;
            }
        }
        let id = self.state.ids().get(index)?.clone();
        Some(Anchor {
            id,
            source: self.state.canonical_for_row(index),
            byte_offset: lines.get(line).map_or(0, |line| line.start),
        })
    }

    fn row_index(&self, id: &PresentationId) -> Option<usize> {
        self.state
            .ids()
            .iter()
            .position(|candidate| candidate == id)
    }
}

/// Opens a closed disclosure or closes an open one.
fn toggle(set: &mut BTreeSet<TranscriptItemId>, id: TranscriptItemId) {
    if !set.remove(&id) {
        set.insert(id);
    }
}

/// Protocol scaffolding that the detailed view would otherwise dump verbatim.
/// Failures, prose, tools, shells and timeline markers are never filtered: an
/// interruption or compaction notice is part of the conversation's evidence.
fn is_noisy_detailed_row(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::System | ItemKind::Skill)
}

/// Very long user prompts show at most the first 2,500 and the last 2,500
/// characters with one DIM `… +N lines …` line between them, when the prompt
/// is longer than 10,000 characters (spec 01 §6.2). N counts the hidden
/// lines of the cut text. Copy reads painted cells, so a copy of a cut
/// prompt is cut too.
fn cut_long_prompt(source: &str) -> (String, Vec<(std::ops::Range<usize>, Style)>) {
    const LIMIT: usize = 10_000;
    const KEEP: usize = 2_500;
    // Byte boundaries of the first/last KEEP characters, in one pass.
    let mut boundaries: Vec<usize> = Vec::with_capacity(2);
    let total = source.chars().count();
    if total <= LIMIT {
        return (source.to_owned(), Vec::new());
    }
    boundaries.push(byte_of_char(source, KEEP));
    boundaries.push(byte_of_char(source, total - KEEP));
    let head = &source[..boundaries[0]];
    let tail = &source[boundaries[1]..];
    let hidden_lines = source[boundaries[0]..boundaries[1]].lines().count().max(1);
    let mut text = String::with_capacity(head.len() + tail.len() + 24);
    text.push_str(head);
    if !head.ends_with('\n') {
        text.push('\n');
    }
    let note_start = text.len();
    text.push_str(&format!("… +{hidden_lines} lines …\n"));
    let note_end = text.len();
    text.push_str(tail);
    (
        text,
        vec![(
            note_start..note_end,
            Style::default().fg(margarita_ui::theme::DIM),
        )],
    )
}

/// Byte offset of the `index`-th character (or the end of the string).
fn byte_of_char(source: &str, index: usize) -> usize {
    source
        .char_indices()
        .nth(index)
        .map_or(source.len(), |(offset, _)| offset)
}

/// Display width of one extended grapheme cluster. A tab is handled by
/// callers, which know the current column.
pub(crate) fn grapheme_width(grapheme: &str) -> usize {
    if grapheme == "\t" {
        return 0;
    }
    UnicodeWidthStr::width(grapheme)
}

/// Display width of a whole string, expanding tabs to the next multiple
/// of four columns from column zero.
pub(crate) fn display_width(text: &str) -> usize {
    display_width_at(text, 0)
}

/// Like [`display_width`], but tab stops are measured from `start_column`,
/// matching where the text will actually be painted.
fn display_width_at(text: &str, start_column: usize) -> usize {
    let mut column = start_column;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            column += 4 - (column % 4);
        } else {
            column += grapheme_width(grapheme);
        }
    }
    column - start_column
}

/// Fits spans cumulatively into `width` cells: each span is clipped to the
/// room left by the spans before it, and spans past the budget drop out.
/// The result never exceeds `width` unless a single span's first grapheme
/// cannot fit at all, in which case it clips to the ellipsis.
pub(crate) fn fit_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut fitted: Vec<Span<'static>> = Vec::with_capacity(spans.len());
    let mut used = 0usize;
    for span in spans {
        if used >= width {
            break;
        }
        let room = width - used;
        let cells = display_width(span.content.as_ref());
        if cells <= room {
            used += cells;
            fitted.push(span);
        } else {
            let clipped = clip(span.content.as_ref(), room);
            fitted.push(Span::styled(clipped, span.style));
            break;
        }
    }
    fitted
}

fn clip(text: &str, cells: usize) -> String {
    if cells == 0 {
        return String::new();
    }
    let mut clipped = String::new();
    let mut width = 0usize;
    // Reserve one cell for the ellipsis so a clipped row never paints past
    // its allocated rectangle.
    let limit = cells.saturating_sub(1);
    let mut omitted = false;
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            let padding = 4 - (width % 4);
            if width + padding > limit {
                omitted = true;
                break;
            }
            for _ in 0..padding {
                clipped.push(' ');
            }
            width += padding;
            continue;
        }
        let cells_used = grapheme_width(grapheme);
        if width + cells_used > limit {
            omitted = true;
            break;
        }
        clipped.push_str(grapheme);
        width += cells_used;
    }
    if omitted {
        clipped.push('…');
        // A grapheme wider than the limit in a one-cell budget yields just
        // the ellipsis, which always fits a nonzero budget.
    }
    clipped
}

fn sanitize(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' => {
                // CRLF (and lone CR) is a line ending, not a control to
                // paint: normalize to '\n' here, before any downstream
                // lines() split could lose the pairing.
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                safe.push('\n');
            }
            '\n' | '\t' => safe.push(character),
            '\u{1b}' => {
                consume_escape_sequence(&mut chars);
                safe.push('␛');
            }
            '\u{7f}' => safe.push('␡'),
            character if character.is_control() => {
                let visible = char::from_u32(0x2400 + u32::from(character)).unwrap_or('�');
                safe.push(visible);
            }
            character if is_bidi_control(character) => {
                safe.push_str(&format!("[U+{:04X}]", u32::from(character)));
            }
            character => safe.push(character),
        }
    }
    safe
}

/// Consumes the rest of one ANSI escape sequence after the ESC, so the
/// whole sequence is replaced by a single visible marker and a parameter
/// byte can never leak into painted text as its own character.
fn consume_escape_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    let Some(next) = chars.next() else {
        return;
    };
    match next {
        '[' => {
            // CSI: parameter/intermediate bytes until a final byte.
            for character in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&character) {
                    break;
                }
            }
        }
        ']' => {
            // OSC: until BEL, or ESC backslash (ST).
            let mut previous = '\0';
            for character in chars.by_ref() {
                if character == '\u{7}' || (previous == '\u{1b}' && character == '\\') {
                    break;
                }
                previous = character;
            }
        }
        _ => {
            // Character-set designations and other sequences: intermediate
            // bytes (0x20-0x2F) then one final byte (0x30-0x7E). A lone
            // final byte is consumed as the whole sequence.
            if ('\u{30}'..='\u{7e}').contains(&next) {
                return;
            }
            if ('\u{20}'..='\u{2f}').contains(&next) {
                for character in chars.by_ref() {
                    if ('\u{30}'..='\u{7e}').contains(&character) {
                        break;
                    }
                }
            }
        }
    }
}
fn is_bidi_control(character: char) -> bool {
    matches!(
        character,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// Continuation prefix for one logical line: the base gutter, plus any
/// blockquote markers and list hanging indent the line itself carries, so
/// wrapped sublines keep the quote gutter and align under the item text.
fn logical_continuation(text: &str, start: usize, base: &str) -> (String, usize) {
    let mut rest = &text[start..];
    let mut quote = String::new();
    while let Some(after) = rest.strip_prefix("│ ") {
        quote.push_str("│ ");
        rest = after;
    }
    let spaces = rest.bytes().take_while(|byte| *byte == b' ').count();
    let after_spaces = &rest[spaces..];
    let marker_width = list_marker_width(after_spaces);
    if quote.is_empty() && marker_width == 0 {
        return (base.to_owned(), display_width(base));
    }
    let hanging = spaces + marker_width;
    let continuation = format!("{base}{quote}{}", " ".repeat(hanging));
    let width = display_width(&continuation);
    (continuation, width)
}

fn list_marker_width(rest: &str) -> usize {
    if rest.starts_with("- ") || rest.starts_with("* ") {
        return 2;
    }
    let digits = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits > 0 {
        let after = &rest[digits..];
        if after.starts_with(". ") || after.starts_with(") ") {
            return digits + 2;
        }
    }
    0
}

/// The unsanitized tail of `text` holding at most `max_lines` logical
/// lines, found by scanning backwards for newlines so a long stream is
/// never walked in full just to paint its last screenful.
fn live_tail_slice(text: &str, max_lines: usize) -> &str {
    if max_lines == 0 {
        return "";
    }
    let mut rest = text;
    if let Some(stripped) = rest.strip_suffix('\n') {
        rest = stripped.strip_suffix('\r').unwrap_or(stripped);
    }
    let mut seen = 0usize;
    for (index, byte) in rest.bytes().enumerate().rev() {
        if byte == b'\n' {
            seen += 1;
            if seen == max_lines {
                return &text[index + 1..];
            }
        }
    }
    text
}

/// The last `max_bytes` of `text`, snapped forward past any partial
/// escape sequence and to a grapheme boundary, so the fragment never
/// begins with escape parameters, an orphaned combining mark, or the
/// tail of a grapheme cluster.
fn live_tail_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    start = skip_partial_escape(text, start);
    start = next_grapheme_boundary(text, start);
    &text[start..]
}

/// The byte offset just past the escape sequence holding `start`, when
/// `start` falls inside one in the original text; otherwise `start`.
fn skip_partial_escape(text: &str, start: usize) -> usize {
    let Some(escape) = text[..start].rfind('\u{1b}') else {
        return start;
    };
    let mut chars = text[escape..].char_indices();
    let _ = chars.next();
    let Some((_, next)) = chars.next() else {
        return text.len();
    };
    let end = match next {
        '[' => chars
            .find(|(_, character)| ('\u{40}'..='\u{7e}').contains(character))
            .map_or(text.len(), |(offset, character)| {
                escape + offset + character.len_utf8()
            }),
        ']' => {
            let mut previous = '\0';
            let mut found = text.len();
            for (offset, character) in chars {
                if character == '\u{7}' || (previous == '\u{1b}' && character == '\\') {
                    found = escape + offset + character.len_utf8();
                    break;
                }
                previous = character;
            }
            found
        }
        _ if ('\u{30}'..='\u{7e}').contains(&next) => escape + next.len_utf8() + 1,
        _ if ('\u{20}'..='\u{2f}').contains(&next) => chars
            .find(|(_, character)| ('\u{30}'..='\u{7e}').contains(character))
            .map_or(text.len(), |(offset, character)| {
                escape + offset + character.len_utf8()
            }),
        _ => escape + 1 + next.len_utf8(),
    };
    if end > start {
        end
    } else {
        start
    }
}

/// The first grapheme boundary at or after `start`. Segmentation is
/// anchored at a char boundary a few dozen bytes back, never at the
/// start of a possibly huge single line, and the anchor's own first
/// (possibly partial) cluster is skipped, so the result is a true
/// boundary in the original text.
fn next_grapheme_boundary(text: &str, start: usize) -> usize {
    if start >= text.len() {
        return text.len();
    }
    let mut anchor = start.saturating_sub(48);
    while anchor > 0 && !text.is_char_boundary(anchor) {
        anchor -= 1;
    }
    let mut boundaries = text[anchor..]
        .grapheme_indices(true)
        .map(|(offset, _)| anchor + offset);
    if anchor > 0 {
        // The first boundary after a mid-text anchor ends a cluster
        // that may have begun before the anchor; skip it.
        let _ = boundaries.next();
    }
    for boundary in boundaries {
        if boundary >= start {
            return boundary;
        }
    }
    text.len()
}

/// Bytes of sanitized source worth formatting for `wanted` visual lines:
/// a visual line holds `width` cells and a sanitized grapheme costs well
/// under sixteen bytes per cell, so this tail always contains at least
/// `wanted` visual lines when the source has them.
fn live_byte_budget(wanted: usize, width: usize) -> usize {
    wanted
        .saturating_mul(width)
        .saturating_mul(16)
        .saturating_add(1024)
}

/// Paints the last `wanted` visual lines of one streamed text source.
/// Only the tail fragment the viewport can show is sanitized and
/// wrapped; a single huge logical line is byte-capped the same way.
fn live_text_lines(
    text: &str,
    style: Style,
    width: usize,
    indent: &str,
    wanted: usize,
) -> Vec<Line<'static>> {
    if wanted == 0 || width == 0 {
        return Vec::new();
    }
    let logical = live_tail_slice(text, wanted);
    let fragment = live_tail_bytes(logical, live_byte_budget(wanted, width));
    let safe = sanitize(fragment);
    let lines: Vec<&str> = safe.lines().collect();
    let mut out: Vec<Line<'static>> = Vec::new();
    for line in lines.iter().skip(lines.len().saturating_sub(wanted)) {
        let text = format!("{indent}{line}");
        let len = text.len();
        for wrapped in wrap_text(&text, &[(0..len, style)], width, None) {
            out.push(Line::from(wrapped.spans));
        }
    }
    if out.len() > wanted {
        out.drain(..out.len() - wanted);
    }
    out
}

fn live_has_text(text: &str) -> bool {
    text.bytes()
        .any(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
}

/// The lines one streamed block contributes, at most `wanted` of them
/// counting from its tail. Reasoning keeps the committed heading style.
fn live_block_lines(block: &runtime::LiveBlock, width: usize, wanted: usize) -> Vec<Line<'static>> {
    if wanted == 0 || !live_has_text(&block.text) {
        return Vec::new();
    }
    match block.kind {
        LiveBlockKind::Text(harness_api::TextKind::Answer) => {
            let style = Style::default().fg(margarita_ui::theme::TEXT);
            live_text_lines(&block.text, style, width, "", wanted)
        }
        LiveBlockKind::Text(harness_api::TextKind::Reasoning) => {
            let style = Style::default()
                .fg(margarita_ui::theme::DIM)
                .add_modifier(Modifier::ITALIC);
            let heading = "∴ Reasoning (model-provided)";
            let mut out = live_text_lines(heading, style, width, "", wanted);
            let body_wanted = wanted.saturating_sub(out.len());
            out.extend(live_text_lines(
                &block.text,
                style,
                width,
                "  ",
                body_wanted,
            ));
            out
        }
        LiveBlockKind::ToolInput => {
            let mut out = Vec::new();
            if let Some(tool) = block.tool_name.as_deref().filter(|tool| !tool.is_empty()) {
                out.push(Line::from(Span::styled(
                    format!("  {}", sanitize(tool)),
                    Style::default()
                        .fg(margarita_ui::theme::DIM)
                        .add_modifier(Modifier::BOLD),
                )));
            }
            let style = Style::default().fg(margarita_ui::theme::CODE);
            out.extend(live_text_lines(
                &block.text,
                style,
                width,
                "  ",
                wanted.saturating_sub(out.len()),
            ));
            out
        }
    }
}

/// Paints one transient command output in the existing view vocabulary:
/// the overlay title treatment (PERMISSION bold) over the body, the
/// title alone when the body is empty. Diff bodies go through the one
/// shared diff painter; an uninterpreted kind keeps its kind string in
/// the title row so the body still reads as what it is. At most the
/// last `wanted` lines are formatted, from the body's tail.
fn live_command_lines(
    output: &runtime::CommandOutputView,
    width: usize,
    wanted: usize,
) -> Vec<Line<'static>> {
    if wanted == 0 {
        return Vec::new();
    }
    let mut spans = vec![Span::raw("  ")];
    let title = sanitize(&output.title);
    spans.push(Span::styled(
        title,
        Style::default()
            .fg(margarita_ui::theme::PERMISSION)
            .add_modifier(Modifier::BOLD),
    ));
    if let harness_api::CommandOutputKind::Other(kind) = &output.kind {
        spans.push(Span::styled(
            format!("  {}", sanitize(kind)),
            Style::default().fg(margarita_ui::theme::DIM),
        ));
    }
    let mut out = vec![Line::from(spans)];
    if output.body.is_empty() {
        return out;
    }
    let body_wanted = wanted.saturating_sub(1);
    if output.kind == harness_api::CommandOutputKind::Diff {
        if body_wanted > 0 {
            let logical = live_tail_slice(&output.body, body_wanted);
            let fragment = live_tail_bytes(logical, live_byte_budget(body_wanted, width));
            let safe = sanitize(fragment);
            let body_lines: Vec<&str> = safe.lines().collect();
            for line in body_lines
                .iter()
                .skip(body_lines.len().saturating_sub(body_wanted))
            {
                let kind = margarita_ui::diff_view::kind_for_patch_line(line);
                let text = match kind {
                    projection::DiffLineKind::Add | projection::DiffLineKind::Remove => {
                        line.get(1..).unwrap_or("").to_owned()
                    }
                    projection::DiffLineKind::Context => line
                        .strip_prefix(' ')
                        .map_or_else(|| (*line).to_owned(), str::to_owned),
                    projection::DiffLineKind::Header => (*line).to_owned(),
                };
                let row = margarita_ui::diff_view::DiffRow {
                    kind,
                    text: &text,
                    old_line: None,
                    new_line: None,
                    word_ranges: &[],
                };
                out.extend(margarita_ui::diff_view::paint(&row, 0, width));
            }
        }
    } else {
        let style = Style::default().fg(margarita_ui::theme::TEXT);
        out.extend(live_text_lines(
            &output.body,
            style,
            width,
            "  ",
            body_wanted,
        ));
    }
    if out.len() > wanted {
        out.drain(..out.len() - wanted);
    }
    out
}

/// Takes one source group's lines into `groups` (newest first), keeping
/// only the last `remaining` of them, and reports whether the budget
/// is now spent so earlier sources are never formatted at all.
fn live_take_group(
    groups: &mut Vec<Vec<Line<'static>>>,
    remaining: &mut usize,
    mut lines: Vec<Line<'static>>,
) {
    if lines.len() > *remaining {
        lines.drain(..lines.len() - *remaining);
    }
    *remaining -= lines.len();
    groups.push(lines);
}

/// The ephemeral live surface of one in-flight turn as paintable lines,
/// in a fixed reading order: streamed blocks (answer in TEXT, reasoning
/// dim italic like a committed reasoning row, tool input in CODE under
/// its tool name), running tool tails, background task lines, the
/// server activity line, then transient command outputs. At most the
/// last `wanted` lines are produced: sources are visited newest first
/// and formatting stops once the budget is spent, so per-frame cost is
/// bounded by the viewport, not by the stream. Server text is
/// sanitized before it paints.
fn live_lines(live: &LiveState, width: usize, wanted: usize) -> Vec<Line<'static>> {
    if wanted == 0 || width == 0 {
        return Vec::new();
    }
    let mut groups: Vec<Vec<Line<'static>>> = Vec::new();
    let mut remaining = wanted;
    for output in live.command_outputs.iter().rev() {
        if remaining == 0 {
            break;
        }
        let lines = live_command_lines(output, width, remaining);
        live_take_group(&mut groups, &mut remaining, lines);
    }
    if remaining > 0 {
        if let Some(activity) = live.activity.as_deref().filter(|text| !text.is_empty()) {
            let lines = vec![Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    sanitize(activity),
                    Style::default().fg(margarita_ui::theme::DIM),
                ),
            ])];
            live_take_group(&mut groups, &mut remaining, lines);
        }
    }
    for task in live.task_activities.iter().rev() {
        if remaining == 0 || task.text.is_empty() {
            continue;
        }
        let lines = vec![Line::from(vec![
            Span::raw("  "),
            Span::styled(
                sanitize(&task.task),
                Style::default().fg(margarita_ui::theme::BACKGROUND_WORK),
            ),
            Span::styled(" · ", Style::default().fg(margarita_ui::theme::DIM)),
            Span::styled(
                sanitize(&task.text),
                Style::default().fg(margarita_ui::theme::DIM),
            ),
        ])];
        live_take_group(&mut groups, &mut remaining, lines);
    }
    for tail in live.tool_tails.iter().rev() {
        if remaining == 0 {
            break;
        }
        if !live_has_text(&tail.tail) {
            continue;
        }
        let style = Style::default().fg(margarita_ui::theme::DIM);
        let lines = live_text_lines(&tail.tail, style, width, "  ", remaining);
        live_take_group(&mut groups, &mut remaining, lines);
    }
    for block in live.blocks.iter().rev() {
        if remaining == 0 {
            break;
        }
        let lines = live_block_lines(block, width, remaining);
        live_take_group(&mut groups, &mut remaining, lines);
    }
    groups.reverse();
    let mut out: Vec<Line<'static>> = Vec::new();
    for group in groups {
        out.extend(group);
    }
    out
}
/// Appends an already-rendered chunk to laid-out lines at a
/// mid-paragraph seam: the last line is merged with the chunk text
/// (joined by the single space a source space or soft break renders
/// to) and only that seam segment is rewrapped, so the result wraps
/// exactly like rendering the joined text at once. Inline styles
/// spanning the seam itself are the one known divergence: each side
/// renders its own, so emphasis opened before the split does not
/// carry into the chunk. Returns the new lines and how much rendered
/// length the chunk added (join space plus chunk text).
fn append_rendered_chunk(
    mut lines: Vec<LayoutLine>,
    chunk_text: &str,
    chunk_styles: &[(std::ops::Range<usize>, Style)],
    width: usize,
) -> (Vec<LayoutLine>, usize) {
    if chunk_text.is_empty() {
        return (lines, 0);
    }
    let Some(last) = lines.pop() else {
        let wrapped = wrap_text(chunk_text, chunk_styles, width, Some("\u{25cf} "));
        return (wrapped, chunk_text.len());
    };
    let gutter = if lines.is_empty() { "\u{25cf} " } else { "  " };
    let mut last_text = String::new();
    let mut combined_styles: Vec<(std::ops::Range<usize>, Style)> = Vec::new();
    for (index, span) in last.spans.iter().enumerate() {
        if index == 0 && span.content.as_ref() == gutter {
            continue;
        }
        let start = last_text.len();
        last_text.push_str(span.content.as_ref());
        if span.style != Style::default() && !span.content.is_empty() {
            combined_styles.push((start..last_text.len(), span.style));
        }
    }
    let join_space =
        !last_text.is_empty() && !chunk_text.starts_with(' ') && !chunk_text.starts_with('\n');
    let shift = last_text.len() + usize::from(join_space);
    combined_styles.extend(
        chunk_styles
            .iter()
            .map(|(range, style)| (range.start + shift..range.end + shift, *style)),
    );
    let mut combined = last_text.clone();
    if join_space {
        combined.push(' ');
    }
    combined.push_str(chunk_text);
    let mut seam_lines = wrap_text(&combined, &combined_styles, width, Some(gutter));
    for line in &mut seam_lines {
        line.start += last.start;
    }
    lines.extend(seam_lines);
    (lines, shift + chunk_text.len() - last_text.len())
}

fn wrap_text(
    text: &str,
    styles: &[(std::ops::Range<usize>, Style)],
    width: usize,
    marker: Option<&str>,
) -> Vec<LayoutLine> {
    let marker = marker.filter(|_| width > 2);
    let gutter = if marker.is_some() { 2 } else { 0 };
    let continuation = " ".repeat(gutter);
    let mut lines = Vec::new();
    let mut spans = marker.map_or_else(Vec::new, |marker| vec![Span::raw(marker.to_owned())]);
    let mut run = String::new();
    let mut active_style = Style::default();
    let mut styles = styles.iter().peekable();
    let mut column = gutter;
    let mut line_start = 0usize;
    let mut logical_start = 0usize;
    let mut cont: (String, usize) = (continuation.clone(), gutter);
    let mut words = text.split_word_bound_indices().peekable();
    for (offset, grapheme) in text.grapheme_indices(true) {
        if offset == logical_start {
            cont = logical_continuation(text, offset, &continuation);
        }
        while words
            .peek()
            .is_some_and(|(start, word)| *start + word.len() <= offset)
        {
            words.next();
        }
        // Word-boundary wrap for every marker: when the word at the cursor
        // fits a fresh (continuation) line whole, break before it instead
        // of splitting it. Only a word longer than a fresh line is broken
        // at grapheme boundaries.
        let wraps_word = words.peek().is_some_and(|(start, word)| {
            *start == offset && !word.starts_with(char::is_whitespace) && {
                // Tab stops depend on where the word starts: measure
                // it at the fresh-line column for the fits-whole
                // check and at the current column for the overflow.
                let fresh_cells = display_width_at(word, cont.1);
                let cells = display_width_at(word, column);
                fresh_cells <= width.saturating_sub(cont.1) && column + cells > width
            }
        });
        if grapheme == "\n"
            || column > cont.1 && (wraps_word || column + grapheme_width(grapheme) > width)
        {
            push_run(&mut spans, &mut run, active_style);
            let newline = grapheme == "\n";
            lines.push(LayoutLine {
                spans: std::mem::take(&mut spans),
                start: line_start,
                hit: None,
            });
            line_start = offset + usize::from(newline);
            if newline {
                logical_start = line_start;
                cont = (continuation.clone(), gutter);
                if gutter != 0 {
                    spans.push(Span::raw(continuation.clone()));
                }
                column = gutter;
                continue;
            }
            spans.push(Span::raw(cont.0.clone()));
            column = cont.1;
        }
        while styles.peek().is_some_and(|(range, _)| range.end <= offset) {
            styles.next();
        }
        // Compose every style range covering this grapheme, in order, so
        // nested bold/italic/link/code survive the wrap.
        let mut style = Style::default();
        for (range, range_style) in styles.clone() {
            if range.start > offset {
                break;
            }
            if range.contains(&offset) {
                style = style.patch(*range_style);
            }
        }
        if style != active_style {
            push_run(&mut spans, &mut run, active_style);
            active_style = style;
        }
        if grapheme == "\t" {
            let padding = (4 - column % 4).min(width.saturating_sub(column));
            run.push_str(&" ".repeat(padding));
            column += padding;
        } else {
            run.push_str(grapheme);
            column += grapheme_width(grapheme);
        }
    }
    push_run(&mut spans, &mut run, active_style);
    lines.push(LayoutLine {
        spans,
        start: line_start,
        hit: None,
    });
    lines
}
fn push_run(spans: &mut Vec<Span<'static>>, run: &mut String, style: Style) {
    if !run.is_empty() {
        spans.push(Span::styled(std::mem::take(run), style));
    }
}

fn line_index_at(lines: &[LayoutLine], byte_offset: usize) -> usize {
    lines
        .partition_point(|line| line.start <= byte_offset)
        .saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use identity::BindingRevision;
    use identity::ConnectionEpoch;
    use identity::OperationTarget;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use std::sync::Arc;
    use std::time::Duration;
    use std::time::Instant;

    use projection::DiffLine;
    use projection::DiffLineKind;
    use projection::DiffPreview;
    use projection::ItemKind;
    use projection::ItemStatus;
    use projection::ToolChild;
    use projection::TranscriptItem;
    use projection::TranscriptItemId;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;
    use ratatui::Terminal;
    use runtime::ActiveConversation;

    use super::is_noisy_detailed_row;
    use super::live_lines;
    use super::LayoutCache;
    use super::LayoutCacheKey;
    use super::LayoutLine;
    use super::TranscriptView;
    use super::LAYOUT_CACHE_ROWS;

    fn session(name: &str) -> SessionKey {
        SessionKey::new(
            ServerId::new(),
            SessionId::try_new(name).expect("session id"),
        )
    }

    fn item(id: &str, body: &str) -> std::sync::Arc<TranscriptItem> {
        std::sync::Arc::new(TranscriptItem {
            background: None,
            id: TranscriptItemId::from_encoded(id),
            item: harness_api::ItemId::try_new(session("ses_a"), None, "row").expect("item"),
            session: session("ses_a"),
            message: None,
            kind: ItemKind::AssistantText,
            heading: String::new(),
            body: body.to_owned(),
            status: ItemStatus::None,
            content_rev: 1,
            truncated: false,
            has_full_content: false,
            shell_id: None,
            model: None,
            children: Vec::new(),
            diff: None,
            created_ms: None,
            duration_ms: None,
            exit_code: None,
            shell_end: None,
            marker: None,
        })
    }

    fn conversation(key: SessionKey, rows: &[(&str, &str)]) -> ActiveConversation {
        ActiveConversation {
            target: OperationTarget::new(
                key.clone(),
                BindingRevision::INITIAL,
                ConnectionEpoch::INITIAL,
            ),
            key,
            items: rows
                .iter()
                .map(|(id, body)| item(id, body))
                .collect::<Vec<_>>()
                .into(),
            older_available: false,
            usage: Default::default(),
            responses: std::sync::Arc::default(),
            requires_reconciliation: false,
        }
    }

    fn conversation_items(
        key: SessionKey,
        items: Vec<std::sync::Arc<TranscriptItem>>,
    ) -> ActiveConversation {
        ActiveConversation {
            target: OperationTarget::new(
                key.clone(),
                BindingRevision::INITIAL,
                ConnectionEpoch::INITIAL,
            ),
            key,
            items: items.into(),
            older_available: false,
            usage: Default::default(),
            responses: std::sync::Arc::default(),
            requires_reconciliation: false,
        }
    }

    #[test]
    fn applying_a_snapshot_keeps_the_published_chunked_revision() {
        let key = session("ses_rows");
        let active = conversation_items(key, vec![item("a", "alpha"), item("b", "bravo")]);
        let published = active.items.clone();
        let mut view = TranscriptView::new();
        view.apply(Some(&active), false, &[]);
        assert!(
            view.items.same(&published),
            "a snapshot must be cloned as one row revision, not flattened and rebuilt"
        );
    }

    fn child(id: &str, label: &str, status: ItemStatus) -> ToolChild {
        let name = label.split_whitespace().next().unwrap_or("tool").to_owned();
        ToolChild {
            id: TranscriptItemId::from_encoded(id),
            kind: crate::test_support::tool_kind_for_name(&name),
            name,
            label: label.to_owned(),
            status,
            body: String::new(),
            diff: None,
            has_full_content: true,
            truncated: false,
        }
    }

    fn group_item(id: &str, children: Vec<ToolChild>) -> std::sync::Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(item(id, "")).expect("single owner");
        value.kind = ItemKind::ToolGroup;
        value.heading = "Work".to_owned();
        value.status = ItemStatus::Completed;
        value.children = children;
        Arc::new(value)
    }

    fn shell_item(
        id: &str,
        heading: &str,
        body: &str,
        status: ItemStatus,
    ) -> std::sync::Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(item(id, body)).expect("single owner");
        value.kind = ItemKind::Shell;
        value.heading = heading.to_owned();
        value.status = status;
        value.truncated = true;
        Arc::new(value)
    }

    fn line_text(line: &LayoutLine) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// Flattened per-line comparison data: start offset plus every
    /// span's text and style, so seam drift in style or offset cannot
    /// hide behind equal joined text.
    fn line_facts(lines: &[LayoutLine]) -> Vec<(usize, Vec<(String, ratatui::style::Style)>)> {
        lines
            .iter()
            .map(|line| {
                (
                    line.start,
                    line.spans
                        .iter()
                        .map(|span| (span.content.as_ref().to_owned(), span.style))
                        .collect(),
                )
            })
            .collect()
    }

    /// The whole-message assistant render, built directly from the
    /// Markdown + wrap pipeline the no-split branch uses, with the
    /// blank separator line and the +1 start shift content_lines adds.
    fn whole_message_lines(body: &str, width: usize) -> Vec<LayoutLine> {
        let source = super::sanitize(body);
        let prose = super::markdown::render(&source, width);
        let mut lines = vec![LayoutLine {
            spans: vec![ratatui::text::Span::raw(String::new())],
            start: 0,
            hit: None,
        }];
        lines.extend(super::wrap_text(
            &prose.text,
            &prose.styles,
            width,
            Some("\u{25cf} "),
        ));
        for line in lines.iter_mut().skip(1) {
            line.start += 1;
        }
        lines
    }

    fn rendered(lines: &[LayoutLine]) -> String {
        lines.iter().map(line_text).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn compact_folds_runs_like_the_reference_and_names_the_live_call() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let mut edit = child("edit-a", "Edit a.rs", ItemStatus::Completed);
        edit.name = "edit".to_owned();
        edit.diff = Some(DiffPreview {
            path: Some("a.rs".to_owned()),
            lines: (0..20)
                .map(|index| DiffLine {
                    kind: DiffLineKind::Add,
                    text: format!("+line {index}"),
                    old_line: None,
                    new_line: Some(u32::try_from(index + 1).expect("line number")),
                })
                .collect(),
            additions: 20,
            deletions: 0,
            hidden: 0,
            numbered: false,
        });
        let mut failed = child("make", "Shell make", ItemStatus::Failed);
        failed.name = "bash".to_owned();
        failed.body = "error: no target".to_owned();
        let mut live = child("test", "Shell cargo test", ItemStatus::Running);
        live.name = "bash".to_owned();
        let group = group_item(
            "group",
            vec![
                child("read-a", "Read a.rs", ItemStatus::Completed),
                child("read-b", "Read b.rs", ItemStatus::Completed),
                edit,
                failed,
                live,
            ],
        );
        let full = conversation_items(key, vec![group]);
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        let expected = [
            "",
            "   Read 2 files",
            "",
            "● Update(a.rs)",
            "  ⎿  Added 20 lines, removed 0 lines",
        ];
        for (line, want) in text.lines().zip(expected) {
            assert_eq!(line.trim_end(), want, "{text}");
        }
        assert!(text.contains("+ line 15"), "{text}");
        assert!(
            !text.contains("+ line 16"),
            "compact diff budget is 16 painted rows"
        );
        assert!(
            text.contains("    … 4 more lines · Enter to expand"),
            "{text}"
        );
        assert!(
            text.contains(
                "● Shell(make)
  ⎿  error: no target"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "   Running 1 shell command…
    └ $ cargo test"
            ),
            "{text}"
        );
    }

    #[test]
    fn detailed_lists_every_call_with_its_result() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let mut read = child("read-a", "Read a.rs", ItemStatus::Completed);
        read.body = "line one
line two"
            .to_owned();
        let full = conversation_items(key, vec![group_item("group", vec![read])]);
        view.apply(Some(&full), true, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains(
                "● Read(a.rs)
  ⎿  line one
     line two"
            ),
            "{text}"
        );
    }

    #[test]
    fn shells_follow_the_reference_layout() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let body = (1..=30)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        let shell = shell_item("shell", "cargo test", &body, ItemStatus::Completed);
        let full = conversation_items(key, vec![shell]);
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains(
                "! cargo test 
  ⎿  done
    line 01"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "    line 20
    … 10 more rows · Ctrl+O to read the rest"
            ),
            "{text}"
        );
    }

    #[test]
    fn detailed_shell_reads_canonical_body_and_reports_omitted_lines() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let body = (1..=80)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let shell = shell_item("shell", "cargo test", &body, ItemStatus::Completed);
        let full = conversation_items(key, vec![shell]);
        view.apply(Some(&full), true, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("line 01"),
            "detailed reads the canonical body from its first line: {text}"
        );
        assert!(
            text.contains("line 60"),
            "the detailed budget shows sixty lines: {text}"
        );
        assert!(
            !text.contains("line 61"),
            "lines past the budget are omitted, not painted: {text}"
        );
        assert!(
            text.contains("… 20 more rows · inspect to read the rest"),
            "the omitted count is reported: {text}"
        );
    }

    #[test]
    fn click_toggles_the_group_under_the_pointer() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let group = group_item(
            "group",
            vec![child("read-a", "Read a.rs", ItemStatus::Completed)],
        );
        let full = conversation_items(key, vec![group]);
        view.apply(Some(&full), false, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, ratatui::layout::Rect::new(0, 0, 40, 6)))
            .expect("draw");
        // Row 0 is the block's leading blank row; row 1 is the summary.
        assert!(!view.toggle_at(0));
        assert!(view.toggle_at(1));
        assert!(rendered(&view.row_lines(0, 40)).contains("   ● Read(a.rs)"));
    }

    #[test]
    fn row_style_uses_the_index_for_a_user_row() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let mut items: Vec<_> = (0..5_000)
            .map(|index| item(&format!("a{index}"), "assistant text"))
            .collect();
        let mut user = item("last", "a user prompt");
        std::sync::Arc::get_mut(&mut user).expect("fresh item").kind = ItemKind::UserText;
        items.push(user);
        let full = conversation_items(key, items);
        view.apply(Some(&full), false, &[]);
        // Paint once so the index is populated before the first row_style,
        // as the render path guarantees.
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).expect("terminal");
        terminal
            .draw(|frame| {
                view.render(frame, ratatui::layout::Rect::new(0, 0, 120, 36));
            })
            .expect("draw");
        let count = view.state.ids().len();
        let row = (0..count)
            .filter_map(|index| view.state.row(index))
            .find(|row| row.item.as_ref().is_some_and(|id| id.as_str() == "last"))
            .expect("user row");
        let style = view.row_style(row);
        assert_eq!(style.fg, Some(margarita_ui::theme::USER_FG));
        assert_eq!(style.bg, Some(margarita_ui::theme::USER_BG));
    }

    #[test]
    fn source_index_tracks_the_canonical_snapshot_without_stale_items() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key.clone(), vec![item("a1", "one"), item("a2", "two")]);
        view.apply(Some(&full), false, &[]);
        assert_eq!(
            view.source_index.len(),
            2,
            "both canonical items are indexed"
        );
        assert!(view
            .source_index
            .contains_key(&TranscriptItemId::from_encoded("a1")));

        let shorter = conversation_items(key, vec![item("a1", "one")]);
        view.apply(Some(&shorter), false, &[]);
        assert_eq!(
            view.source_index.len(),
            1,
            "a replaced snapshot drops stale items"
        );
        assert!(!view
            .source_index
            .contains_key(&TranscriptItemId::from_encoded("a2")));

        view.reset();
        assert!(view.source_index.is_empty(), "navigation clears the index");
    }

    fn live_state(blocks: Vec<runtime::LiveBlock>) -> Arc<runtime::LiveState> {
        Arc::new(runtime::LiveState {
            turn: Some("t-1".to_owned()),
            blocks,
            ..runtime::LiveState::default()
        })
    }

    fn live_answer(text: &str) -> runtime::LiveBlock {
        runtime::LiveBlock {
            block_index: 0,
            kind: runtime::LiveBlockKind::Text(harness_api::TextKind::Answer),
            tool_name: None,
            text: text.to_owned(),
        }
    }

    #[test]
    fn live_answer_and_reasoning_paint_in_distinct_styles() {
        let reasoning = runtime::LiveBlock {
            block_index: 1,
            kind: runtime::LiveBlockKind::Text(harness_api::TextKind::Reasoning),
            tool_name: None,
            text: "why it works".to_owned(),
        };
        let lines = live_lines(
            &live_state(vec![live_answer("the answer"), reasoning]),
            40,
            100,
        );
        let text: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert!(
            text.iter().any(|row| row.contains("the answer")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|row| row.contains("why it works")),
            "{text:?}"
        );
        let answer_fg = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("the answer"))
            .map(|span| span.style.fg);
        let reasoning_span = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("why it works"))
            .expect("reasoning span");
        assert_eq!(
            answer_fg,
            Some(Some(margarita_ui::theme::TEXT)),
            "answer paints in body text"
        );
        assert_eq!(
            reasoning_span.style.fg,
            Some(margarita_ui::theme::DIM),
            "reasoning paints dim"
        );
        assert!(
            reasoning_span.style.add_modifier.contains(Modifier::ITALIC),
            "reasoning paints italic"
        );
    }

    #[test]
    fn live_tool_tail_task_and_activity_paint_after_blocks() {
        let mut state = (*live_state(vec![live_answer("hi")])).clone();
        state.tool_tails.push(runtime::LiveToolTail {
            tool_call_id: "call_1".to_owned(),
            tail: "compiling\nlinking".to_owned(),
        });
        state.task_activities.push(runtime::LiveTaskActivity {
            task: "task-9".to_owned(),
            text: "running tests".to_owned(),
        });
        state.activity = Some("reading files".to_owned());
        let lines = live_lines(&state, 60, 100);
        let text: String = lines
            .iter()
            .flat_map(|line| line.spans.iter().map(|span| span.content.to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("compiling"), "{text}");
        assert!(text.contains("linking"), "{text}");
        assert!(
            text.contains("task-9") && text.contains("running tests"),
            "{text}"
        );
        assert!(text.contains("reading files"), "{text}");
    }

    #[test]
    fn live_command_output_text_diff_and_other_render_in_view_vocabulary() {
        let mut state = (*live_state(Vec::new())).clone();
        state.command_outputs.push(runtime::CommandOutputView {
            turn: None,
            kind: harness_api::CommandOutputKind::Text,
            title: "Permissions".to_owned(),
            body: "readonly mode".to_owned(),
            meta: harness_api::DataValue::Null,
        });
        state.command_outputs.push(runtime::CommandOutputView {
            turn: None,
            kind: harness_api::CommandOutputKind::Diff,
            title: "Turn 1".to_owned(),
            body: "@@ -1 +1 @@\n-old\n+new".to_owned(),
            meta: harness_api::DataValue::Null,
        });
        state.command_outputs.push(runtime::CommandOutputView {
            turn: None,
            kind: harness_api::CommandOutputKind::Other("html".to_owned()),
            title: "Page".to_owned(),
            body: "<p>hi</p>".to_owned(),
            meta: harness_api::DataValue::Null,
        });
        let lines = live_lines(&state, 60, 100);
        let text: String = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Permissions") && text.contains("readonly mode"),
            "{text}"
        );
        assert!(
            text.contains("Turn 1") && text.contains("+ new") && text.contains("- old"),
            "{text}"
        );
        assert!(
            text.contains("Page") && text.contains("html") && text.contains("<p>hi</p>"),
            "{text}"
        );
        let title = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("Permissions"))
            .expect("title span");
        assert_eq!(
            title.style.fg,
            Some(margarita_ui::theme::PERMISSION),
            "command title uses the overlay title colour"
        );
        assert!(
            title.style.add_modifier.contains(Modifier::BOLD),
            "command title is bold"
        );
    }

    #[test]
    fn live_surface_paints_transiently_and_clears_without_touching_rows() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key, vec![item("a1", "committed")]);
        view.apply(Some(&full), false, &[]);
        let rows_before = view.state.ids().len();
        view.set_live(Some(live_state(vec![live_answer("streaming words")])));
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).expect("test backend");
        let paint = |view: &mut TranscriptView, terminal: &mut Terminal<TestBackend>| -> String {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|row| {
                    (0..buffer.area.width)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let shown = paint(&mut view, &mut terminal);
        assert!(shown.contains("streaming words"), "{shown}");
        assert_eq!(
            view.state.ids().len(),
            rows_before,
            "live text never becomes a row"
        );
        view.set_live(None);
        let cleared = paint(&mut view, &mut terminal);
        assert!(
            !cleared.contains("streaming words"),
            "turn end clears the live surface: {cleared}"
        );
        assert!(cleared.contains("committed"), "{cleared}");
    }
    #[test]
    fn live_lines_only_formats_the_viewport_tail() {
        let long: String = (0..500).map(|index| format!("line{index}\n")).collect();
        let text = format!("{long}tail end");
        let state = live_state(vec![live_answer(&text)]);
        let lines = live_lines(&state, 40, 3);
        assert!(
            lines.len() <= 3,
            "bounded by the wanted rows: {}",
            lines.len()
        );
        let joined: String = lines
            .iter()
            .flat_map(|line| line.spans.iter().map(|span| span.content.to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("tail end"), "{joined}");
        assert!(
            !joined.contains("line0"),
            "the head of the stream is not formatted: {joined}"
        );
        // A single huge logical line is byte-capped to the same budget.
        let one_line = "x".repeat(100_000);
        let state = live_state(vec![live_answer(&one_line)]);
        let lines = live_lines(&state, 40, 2);
        assert!(
            lines.len() <= 2,
            "one huge line still bounds to the viewport: {}",
            lines.len()
        );
    }

    #[test]
    fn repeated_paints_with_unchanged_live_state_reuse_the_cache() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key, vec![item("a1", "committed")]);
        view.apply(Some(&full), false, &[]);
        view.set_live(Some(live_state(vec![live_answer("streaming words")])));
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).expect("test backend");
        let paint = |view: &mut TranscriptView, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
        };
        paint(&mut view, &mut terminal);
        let first = view.live_cache_lines().expect("live lines cached");
        assert!(!first.is_empty(), "the live surface painted");
        // Spinner-shaped repaints find the same Arc state: no rebuild.
        paint(&mut view, &mut terminal);
        paint(&mut view, &mut terminal);
        let again = view.live_cache_lines().expect("live lines still cached");
        assert!(
            Arc::ptr_eq(&first, &again),
            "unchanged live state reuses the cached lines"
        );
        // A new live state Arc is a new stream position: rebuild once.
        view.set_live(Some(live_state(vec![live_answer("different words")])));
        paint(&mut view, &mut terminal);
        let rebuilt = view.live_cache_lines().expect("live lines rebuilt");
        assert!(
            !Arc::ptr_eq(&first, &rebuilt),
            "a changed live state does not reuse stale lines"
        );
        let buffer = terminal.backend().buffer();
        let shown: String = (0..buffer.area.height)
            .map(|row| {
                (0..buffer.area.width)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains("different words"), "{shown}");
        view.set_live(None);
        paint(&mut view, &mut terminal);
        assert!(
            view.live_cache_lines().is_none(),
            "turn end drops the cache with the state"
        );
    }
    #[test]
    fn running_turn_marker_is_painted_inside_the_transcript_viewport() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation_items(key, vec![item("a1", "latest output")]);
        view.apply(Some(&full), false, &[]);
        let start = margarita_ui::throbber::now_ms().saturating_sub(3_000);
        view.set_activity(Some(margarita_ui::throbber::Facts {
            phase: margarita_ui::throbber::Phase::Running,
            started_at_ms: start,
            completed_label: None,
            output_tokens: None,
            activity: Some(margarita_ui::throbber::Activity::Shell),
            seed: 1,
            reduced_motion: true,
            ascii: false,
            label_override: None,
            stall: 0,
        }));
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).expect("test backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw transcript");
        let buffer = terminal.backend().buffer();
        let mut rows = Vec::new();
        for row in 0..buffer.area.height {
            let text: String = (0..buffer.area.width)
                .filter_map(|column| buffer.cell((column, row)))
                .map(|cell| cell.symbol().to_owned())
                .collect();
            rows.push(text.trim_end().to_owned());
        }
        assert!(
            rows.iter()
                .any(|row| row.contains("3s") && row.starts_with('◜')),
            "the running turn must be a transcript row with a glyph, verb and age: {rows:?}"
        );
    }

    #[test]
    fn running_marker_has_a_state_verb_and_scrolls_away_with_history() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let rows = vec![
            item("a1", "first answer"),
            item("a2", "second answer"),
            item("a3", "latest answer"),
        ];
        let full = conversation_items(key, rows);
        view.apply(Some(&full), false, &[]);
        let start = margarita_ui::throbber::now_ms().saturating_sub(13 * 60_000 + 3_000);
        view.set_activity(Some(margarita_ui::throbber::Facts {
            phase: margarita_ui::throbber::Phase::Running,
            started_at_ms: start,
            completed_label: None,
            output_tokens: None,
            activity: Some(margarita_ui::throbber::Activity::Shell),
            seed: 3,
            reduced_motion: true,
            ascii: false,
            label_override: None,
            stall: 0,
        }));
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).expect("test backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw tail");
        let buffer = terminal.backend().buffer();
        let painted = |row: u16| -> String {
            (0..80)
                .filter_map(|column| buffer.cell((column, row)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        let marker = (0..8)
            .map(painted)
            .find(|line| line.starts_with('◜'))
            .expect("an orbit glyph is painted in the transcript");
        assert!(marker.contains('…'), "a verb follows the glyph: {marker:?}");
        assert!(
            marker.contains("13m 3s"),
            "dim age follows the verb: {marker:?}"
        );
        let index = (0..8)
            .map(painted)
            .position(|line| line.starts_with('◜'))
            .expect("marker");
        assert!(index > 0, "there is a blank row above the marker");
        assert!(
            painted((index - 1) as u16).is_empty(),
            "the reference leaves one row of space above the indicator"
        );

        view.scroll(2, 80, 8);
        assert!(!view.follow_tail, "scrolling up leaves the live tail");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw history");
        let history = terminal.backend().buffer();
        let any_marker = (0..8).any(|row| {
            (0..80)
                .filter_map(|column| history.cell((column, row)))
                .any(|cell| cell.symbol() == "◜")
        });
        assert!(
            !any_marker,
            "the live marker must scroll away with the turn it monitors"
        );
    }

    #[test]
    fn the_passed_prompt_sticks_to_the_top_only_while_reading_history() {
        let key = session("ses_a");
        let mut items = vec![item("a0", "earlier answer")];
        let mut prompt = (*item("prompt", "what changed?")).clone();
        prompt.kind = ItemKind::UserText;
        items.push(Arc::new(prompt));
        for index in 0..30 {
            items.push(item(&format!("r{index}"), &format!("reply {index}")));
        }
        let full = conversation_items(key, items);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).expect("terminal");
        let top = |terminal: &Terminal<TestBackend>| -> String {
            let buffer = terminal.backend().buffer();
            (0..40)
                .filter_map(|column| buffer.cell((column, 0)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw tail");
        assert!(
            !top(&terminal).contains("what changed?"),
            "the tail lets it go"
        );

        view.scroll(10, 40, 8);
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw history");
        assert_eq!(top(&terminal), "> what changed?", "pinned once passed");

        view.scroll(1000, 40, 8);
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw top");
        assert!(
            !top(&terminal).contains("what changed?"),
            "nothing is pinned before the prompt is reached"
        );
    }

    #[test]
    fn scrolling_one_line_at_a_time_reaches_the_top_and_back_to_the_tail() {
        let key = session("ses_a");
        let rows: Vec<(String, String)> = (0..12)
            .map(|index| (format!("r{index}"), format!("reply {index}")))
            .collect();
        let borrowed: Vec<(&str, &str)> = rows
            .iter()
            .map(|(id, body)| (id.as_str(), body.as_str()))
            .collect();
        let full = conversation(key, &borrowed);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw");
        // 12 blocks of two lines: 24 lines, six visible.
        for _ in 0..30 {
            view.scroll(1, 40, 6);
        }
        let anchor = view.anchor.clone().expect("reading");
        assert_eq!(view.row_index(&anchor.id), Some(0), "the top is reachable");
        for _ in 0..30 {
            view.scroll(-1, 40, 6);
        }
        assert!(
            view.follow_tail,
            "scrolling down to the end follows the tail"
        );
    }

    #[test]
    fn a_wheel_step_from_the_tail_moves_the_view_by_that_step() {
        let key = session("ses_w");
        let rows: Vec<(String, String)> = (0..20)
            .map(|index| (format!("r{index}"), format!("reply {index}")))
            .collect();
        let borrowed: Vec<(&str, &str)> = rows
            .iter()
            .map(|(id, body)| (id.as_str(), body.as_str()))
            .collect();
        let mut view = TranscriptView::new();
        view.apply(Some(&conversation(key, &borrowed)), true, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        let mut screen = |view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..6)
                .map(|row| {
                    (0..40)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .filter(|line| !line.is_empty())
                .count()
        };
        let _full = screen(&mut view);
        view.scroll(3, 40, 6);
        // C2-08: scrolled up, the bottom row carries the pill (covering one
        // text row), so the count drops by the covered line, not to empty.
        assert!(!view.follows_tail());
        // The pill row itself is non-empty text, so the count can drop by the
        // covered line minus the pill line; it must stay a full screen.
        let shown = screen(&mut view);
        assert!(
            shown >= _full.saturating_sub(2),
            "shown {shown} vs full {_full}"
        );
        view.scroll(-3, 40, 6);
        assert!(view.follows_tail());
    }

    #[test]
    fn the_header_sits_above_the_first_row_and_new_rows_show_a_pill() {
        let key = session("ses_a");
        let rows: Vec<(String, String)> = (0..12)
            .map(|index| (format!("r{index}"), format!("reply {index}")))
            .collect();
        let borrowed: Vec<(&str, &str)> = rows
            .iter()
            .map(|(id, body)| (id.as_str(), body.as_str()))
            .collect();
        let full = conversation(key.clone(), &borrowed);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.set_header(Arc::from(vec![
            ratatui::text::Line::from("HEADER A"),
            ratatui::text::Line::from("HEADER B"),
        ]));
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        let screen = |terminal: &mut Terminal<TestBackend>, view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..6)
                .map(|row| {
                    (0..40)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert!(!screen(&mut terminal, &mut view).contains(&"HEADER A".to_owned()));
        for _ in 0..40 {
            view.scroll(1, 40, 6);
        }
        let top = screen(&mut terminal, &mut view);
        assert_eq!(top[0], "HEADER A", "{top:?}");
        assert_eq!(top[1], "HEADER B", "{top:?}");
        // Two new rows arrive while reading.
        let mut more = borrowed.clone();
        more.push(("r12", "reply 12"));
        more.push(("r13", "reply 13"));
        view.apply(Some(&conversation(key, &more)), false, &[]);
        let reading = screen(&mut terminal, &mut view);
        // The pill overlays only the middle of the row, not the whole row.
        assert!(
            reading[5].contains("2 new messages (ctrl+End) ↓"),
            "{reading:?}"
        );
        assert!(view.pill_at(20, 5));
        view.jump_to_tail();
        let tail = screen(&mut terminal, &mut view);
        assert!(!tail[5].contains("new"), "{tail:?}");
        for _ in 0..40 {
            view.scroll(-1, 40, 6);
        }
        assert!(
            view.follow_tail,
            "scrolling back down through the header returns"
        );
    }

    #[test]
    fn pill_shows_jump_to_bottom_when_nothing_new_and_counts_only_messages() {
        let key = session("ses_a");
        let base = conversation_items(
            key.clone(),
            vec![
                item("a0", "answer"),
                group_item("g0", vec![child("c0", "Read a.rs", ItemStatus::Completed)]),
            ],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&base), false, &[]);
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).expect("terminal");
        let bottom = |terminal: &mut Terminal<TestBackend>, view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..80)
                .filter_map(|column| buffer.cell((column, 5)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
        };
        assert!(
            !bottom(&mut terminal, &mut view).contains("Jump to bottom"),
            "tail: no pill"
        );
        // Enough history to scroll: prepend older messages, then scroll up.
        let mut items: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items.push(item("a0", "answer"));
        items.push(group_item(
            "g0",
            vec![child("c0", "Read a.rs", ItemStatus::Completed)],
        ));
        view.apply(Some(&conversation_items(key.clone(), items)), false, &[]);
        view.scroll(2, 80, 6);
        assert!(
            bottom(&mut terminal, &mut view).contains("Jump to bottom (ctrl+End) ↓"),
            "nothing new yet"
        );
        assert!(view.pill_at(40, 5));
        // New tool rows alone do not count as messages: append another group.
        let mut items2: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items2.push(item("a0", "answer"));
        items2.push(group_item(
            "g0",
            vec![child("c0", "Read a.rs", ItemStatus::Completed)],
        ));
        items2.push(group_item(
            "g1",
            vec![child("c1", "Shell make", ItemStatus::Completed)],
        ));
        view.apply(Some(&conversation_items(key.clone(), items2)), false, &[]);
        let after_tool = bottom(&mut terminal, &mut view);
        assert!(
            after_tool.contains("Jump to bottom"),
            "tool rows do not count: {after_tool}"
        );
        // Two new assistant messages count.
        let mut items3: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items3.push(item("a0", "answer"));
        items3.push(group_item(
            "g0",
            vec![child("c0", "Read a.rs", ItemStatus::Completed)],
        ));
        items3.push(group_item(
            "g1",
            vec![child("c1", "Shell make", ItemStatus::Completed)],
        ));
        items3.push(item("a1", "next answer"));
        items3.push(item("a2", "another answer"));
        view.apply(Some(&conversation_items(key, items3)), false, &[]);
        assert!(bottom(&mut terminal, &mut view).contains("2 new messages (ctrl+End) ↓"));
        view.jump_to_tail();
        assert!(!bottom(&mut terminal, &mut view).contains("new messages"));
    }

    #[test]
    fn keyboard_focus_selects_and_discloses_groups() {
        let key = session("ses_a");
        let group = group_item(
            "group",
            vec![
                child("read-a", "Read a.rs", ItemStatus::Completed),
                child("read-b", "Read b.rs", ItemStatus::Completed),
            ],
        );
        let full = conversation_items(key, vec![group]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        let draw = |terminal: &mut Terminal<TestBackend>, view: &mut TranscriptView| {
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            (0..6)
                .map(|row| {
                    (0..40)
                        .filter_map(|column| buffer.cell((column, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert!(!view.toggle_focused(), "nothing is selected yet");
        view.move_focus(super::FocusStep::Previous, 40, 6);
        let screen = draw(&mut terminal, &mut view);
        assert_eq!(screen[1], "▸  Read 2 files  (Enter)", "{screen:?}");
        assert!(view.toggle_focused());
        let screen = draw(&mut terminal, &mut view);
        assert!(
            screen.iter().any(|line| line.contains("   ● Read(a.rs)")),
            "{screen:?}"
        );
        view.clear_focus();
        let screen = draw(&mut terminal, &mut view);
        assert_eq!(screen[1], "   Read 2 files", "typing returns focus");
    }

    #[test]
    fn background_hint_waits_for_a_long_running_shell() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let shell = shell_item("shell", "cargo test", "first", ItemStatus::Running);
        let full = conversation_items(key, vec![shell]);
        view.apply(Some(&full), false, &[]);
        let id = view.state.ids()[0].clone();
        view.running_since = Some((id, Instant::now()));
        assert!(!view.background_hint());
        view.running_since = Some((
            view.state.ids()[0].clone(),
            Instant::now()
                .checked_sub(Duration::from_secs(1))
                .expect("earlier"),
        ));
        assert!(!view.background_hint(), "before the 2 s threshold");
        view.running_since = Some((
            view.state.ids()[0].clone(),
            Instant::now()
                .checked_sub(Duration::from_secs(3))
                .expect("earlier"),
        ));
        assert!(view.background_hint());
    }

    #[test]
    fn transient_snapshot_keeps_the_reading_position() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(
            key.clone(),
            &[("a", "alpha"), ("b", "bravo"), ("c", "charlie")],
        );
        view.apply(Some(&full), false, &[]);
        view.scroll(1, 80, 8);
        assert!(!view.follows_tail());
        let anchor = view.anchor.clone();

        assert_eq!(view.apply(None, false, &[]), presentation::ListPlan::None);
        assert_eq!(view.anchor, anchor);
        assert!(!view.follows_tail());

        let other = conversation(session("ses_b"), &[("x", "xray")]);
        view.apply(Some(&other), false, &[]);
        assert_eq!(view.anchor, anchor);
        assert!(!view.follows_tail());
    }

    #[test]
    fn prepending_older_history_keeps_the_anchored_row() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let tail = conversation(
            key.clone(),
            &[
                ("c", "charlie"),
                ("d", "delta"),
                ("e", "echo"),
                ("f", "foxtrot"),
            ],
        );
        view.apply(Some(&tail), false, &[]);
        view.scroll(2, 40, 4);
        assert!(!view.follows_tail());
        let anchored = view
            .anchor
            .as_ref()
            .and_then(|anchor| anchor.source.clone())
            .expect("a scrolled view has a source anchor");
        let full = conversation(
            key,
            &[
                ("a", "alpha"),
                ("b", "bravo"),
                ("c", "charlie"),
                ("d", "delta"),
                ("e", "echo"),
                ("f", "foxtrot"),
            ],
        );
        view.apply(Some(&full), false, &[]);
        assert!(
            !view.follows_tail(),
            "older history must not jump the reader to the tail"
        );
        assert_eq!(
            view.anchor
                .as_ref()
                .and_then(|anchor| anchor.source.clone()),
            Some(anchored),
            "the same row stays anchored after a prepend"
        );
    }

    #[test]
    fn removing_the_anchored_item_keeps_the_reader_in_history() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(
            key.clone(),
            &[("a", "alpha"), ("b", "bravo"), ("c", "charlie")],
        );
        view.apply(Some(&full), false, &[]);
        view.scroll(1, 80, 8);
        assert!(!view.follows_tail());

        let trimmed = conversation(key, &[("a", "alpha"), ("c", "charlie")]);
        view.apply(Some(&trimmed), false, &[]);
        assert!(
            !view.follows_tail(),
            "losing a row must never jump the reader to the tail"
        );
        assert!(view.anchor.is_some());
    }

    #[test]
    fn losing_every_anchored_row_keeps_the_place_and_line_offset_not_the_top() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(
            key.clone(),
            &[
                ("a", "alpha"),
                ("b", "bravo"),
                ("c", "charlie"),
                ("d", "delta"),
                ("e", "echo"),
            ],
        );
        view.apply(Some(&full), false, &[]);
        view.anchor = view.anchor_at(3);
        view.anchor.as_mut().expect("anchored").byte_offset = 4;

        let replaced = conversation(key, &[("x", "xray"), ("y", "yankee")]);
        view.apply(Some(&replaced), false, &[]);

        let anchor = view.anchor.clone().expect("still reading history");
        assert_eq!(
            view.row_index(&anchor.id),
            Some(1),
            "the anchor stays at its old position, clamped to the new bottom, not row 0"
        );
        assert_eq!(anchor.byte_offset, 4, "the line offset survives the move");
    }

    #[test]
    fn layout_cache_evicts_the_least_recently_used_entry() {
        let mut view = TranscriptView::new();
        view.apply(
            Some(&conversation(session("ses_a"), &[("a", "alpha")])),
            false,
            &[],
        );
        let id = view.state.ids()[0].clone();
        let key = |width: u16| LayoutCacheKey {
            id: id.clone(),
            revision: 0,
            width,
            detailed: false,
            child_pages: Vec::new(),
            shell_size: None,
            background_hint: false,
            reduced_motion: false,
        };
        let empty = || -> Arc<[LayoutLine]> { Arc::from(Vec::<LayoutLine>::new()) };
        let mut cache = LayoutCache::default();
        for width in 0..u16::try_from(LAYOUT_CACHE_ROWS).expect("the row bound fits in u16") {
            cache.insert(key(width), empty());
        }

        assert!(cache.get(&key(0)).is_some(), "width 0 is now most recent");
        cache.insert(key(999), empty());

        assert!(
            cache.get(&key(1)).is_none(),
            "the oldest untouched entry is the one evicted"
        );
        assert!(cache.get(&key(0)).is_some(), "a hit keeps its entry");
        assert_eq!(cache.map.len(), LAYOUT_CACHE_ROWS);
        assert_eq!(cache.recency.len(), LAYOUT_CACHE_ROWS);
    }

    #[test]
    fn a_running_shell_is_tracked_when_the_snapshot_applies_without_a_paint() {
        let key = session("ses_a");
        let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
        shell_child.name = "bash".to_owned();
        shell_child.kind = harness_api::ToolKind::Shell;
        let full = conversation_items(key, vec![group_item("g", vec![shell_child])]);
        let mut view = TranscriptView::new();

        view.apply(Some(&full), false, &[]);

        let row = view.state.ids()[0].clone();
        assert_eq!(
            view.running_since.as_ref().map(|(id, _)| id),
            Some(&row),
            "the live shell is known from the snapshot, before any frame is drawn"
        );
    }

    #[test]
    fn the_new_message_count_starts_when_the_reader_leaves_not_at_the_next_paint() {
        let key = session("ses_a");
        let mut items: Vec<_> = (0..12)
            .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
            .collect();
        items.push(item("a0", "answer"));
        let mut view = TranscriptView::new();
        view.apply(
            Some(&conversation_items(key.clone(), items.clone())),
            false,
            &[],
        );
        view.scroll(2, 80, 6);

        // The reader leaves the tail; two replies arrive before any frame.
        items.push(item("r12", "reply 12"));
        items.push(item("r13", "reply 13"));
        view.apply(Some(&conversation_items(key, items)), false, &[]);

        let mut terminal = Terminal::new(TestBackend::new(80, 6)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let bottom: String = (0..80)
            .filter_map(|column| buffer.cell((column, 5)))
            .map(|cell| cell.symbol().to_owned())
            .collect();
        assert!(bottom.contains("2 new messages"), "{bottom}");
    }

    #[test]
    fn streaming_increments_match_rendering_the_whole_message_at_once() {
        let key = session("ses_stream");
        let mut view = TranscriptView::new();
        let body: String = (0..300)
            .map(|paragraph| format!("Paragraph {paragraph} has several ordinary words in it."))
            .collect::<Vec<_>>()
            .join("\n\n");
        assert!(body.len() > 2048, "fixture exercises the prefix cache");
        #[allow(unused_assignments)]
        let mut incremental: Option<Arc<[LayoutLine]>> = None;
        let mut step = 0usize;
        while step < body.len() {
            let partial = &body[..step.min(body.len())];
            let mut streamed = item("stream", partial);
            // The fixture helper fixes content_rev at 1; a real stream
            // bumps it per delta, which is what invalidates the cache.
            Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
            let full = conversation_items(key.clone(), vec![streamed]);
            view.apply(Some(&full), false, &[]);
            let _ = view.row_lines(0, 80);
            step += 100;
        }
        let mut streamed_item = item("stream", &body);
        Arc::get_mut(&mut streamed_item)
            .expect("fresh item")
            .content_rev = u64::MAX;
        let full = conversation_items(key.clone(), vec![streamed_item]);
        view.apply(Some(&full), false, &[]);
        incremental = Some(view.row_lines(0, 80));
        let mut fresh = TranscriptView::new();
        let full = conversation(key, &[("stream", &body)]);
        fresh.apply(Some(&full), false, &[]);
        let once = fresh.row_lines(0, 80);
        // Full span text, styles and start offsets, not joined text
        // alone: a seam that drifted in style or offset must fail here,
        // against both the fresh split render and the whole-message one.
        let streamed = line_facts(&incremental.expect("streamed lines"));
        assert_eq!(streamed, line_facts(&once), "incremental vs fresh");
        assert_eq!(
            streamed,
            line_facts(&whole_message_lines(&body, 80)),
            "incremental vs whole-message render"
        );
    }

    #[test]
    fn a_fence_is_never_cut_by_the_stream_split() {
        let mut body = "intro\n\n".repeat(300);
        body.push_str("```rust\nfn main() {}\n\nmore code\n```\n\nafter\n");
        let split = TranscriptView::stream_split(&body, 2048).expect("a split exists");
        let before = &body[..split];
        // The fence opener is in the tail or the closer balances the prefix:
        // the prefix must not end inside the fence.
        let fences = before.matches("```").count();
        assert_eq!(fences % 2, 0, "split at {split} cuts inside a fence");
    }

    #[test]
    fn streaming_delta_renders_only_a_bounded_delta() {
        // Per-delta work is measured in source bytes handed to the
        // Markdown renderer, not wall time: once the stream prefix is
        // established, one more small delta must render only the delta
        // plus the bounded tail, never the whole message again.
        let key = session("ses_stream");
        let mut view = TranscriptView::new();
        let body: String = (0..400)
            .map(|paragraph| format!("Paragraph {paragraph} has several ordinary words in it."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut step = 0usize;
        while step < 8192 {
            let partial = &body[..step.min(body.len())];
            let mut streamed = item("stream", partial);
            Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
            let full = conversation_items(key.clone(), vec![streamed]);
            view.apply(Some(&full), false, &[]);
            let _ = view.row_lines(0, 80);
            step += 100;
        }
        assert!(
            view.stream_prefix.borrow().is_some(),
            "the stream prefix cache engages on a long reply"
        );
        super::markdown::reset_rendered_source_bytes();
        let partial = &body[..step.min(body.len())];
        let mut streamed = item("stream", partial);
        Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
        let full = conversation_items(key.clone(), vec![streamed]);
        view.apply(Some(&full), false, &[]);
        let _ = view.row_lines(0, 80);
        let rendered = super::markdown::rendered_source_bytes();
        assert!(
            rendered < 4096,
            "one delta after an 8 KiB prefix rendered {rendered} source bytes"
        );
    }

    #[test]
    fn stream_split_fallback_bounds_the_tail_of_a_single_paragraph() {
        // No blank line anywhere: the paragraph split cannot engage, so
        // the fallback must pick a word boundary at least 2048 bytes in
        // that leaves a byte-bounded tail, never cutting a word.
        let body: String = (0..3000)
            .map(|index| format!("w{index}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            TranscriptView::stream_split(&body, 2048).is_none(),
            "fixture has no blank-line split"
        );
        let split =
            TranscriptView::stream_split_fallback(&body, 2048).expect("a fallback split exists");
        assert!(split >= 2048, "prefix reaches the minimum: {split}");
        let tail = body.len() - split;
        assert!(
            tail <= 4096 + 8,
            "tail stays byte-bounded: {tail} bytes for a {}-byte body",
            body.len()
        );
        assert_eq!(
            body.as_bytes()[split],
            b' ',
            "split sits on a word boundary"
        );
        assert!(
            !body[..split].ends_with(' '),
            "prefix does not end mid-separator"
        );
    }

    #[test]
    fn streaming_single_paragraph_renders_only_a_bounded_delta() {
        // A long single-paragraph reply (no blank lines) streams through
        // the fallback split: after the prefix is established, one more
        // small delta renders only the extension plus the bounded tail,
        // and the composed lines equal the whole-message render.
        let key = session("ses_stream_single");
        let mut view = TranscriptView::new();
        let body: String = (0..3000)
            .map(|index| format!("w{index}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(body.len() > 16_384, "fixture is a long reply");
        let mut step = 0usize;
        let measure_at = 16_384usize;
        let mut measured = None;
        while step < body.len() {
            let partial = &body[..step.min(body.len())];
            let mut streamed = item("stream", partial);
            Arc::get_mut(&mut streamed).expect("fresh item").content_rev = step as u64 + 1;
            let full = conversation_items(key.clone(), vec![streamed]);
            view.apply(Some(&full), false, &[]);
            if step >= measure_at && measured.is_none() {
                super::markdown::reset_rendered_source_bytes();
                let _ = view.row_lines(0, 80);
                measured = Some(super::markdown::rendered_source_bytes());
            } else {
                let _ = view.row_lines(0, 80);
            }
            step += 100;
        }
        let rendered = measured.expect("a delta past 16 KiB was measured");
        assert!(
            rendered < 8192,
            "one delta after a 16 KiB single-paragraph prefix rendered              {rendered} source bytes"
        );
        {
            let cache = view.stream_prefix.borrow();
            let prefix = cache.as_ref().expect("fallback prefix is cached");
            assert!(!prefix.paragraph, "the fallback split engaged");
            assert!(prefix.prefix_len >= 2048, "prefix reaches the minimum");
            assert!(
                body.len() - prefix.prefix_len <= 8192,
                "cached prefix leaves a byte-bounded tail"
            );
        }
        // The fully streamed reply paints exactly like the
        // whole-message render: the seam merges, it does not rewrap.
        let mut final_item = item("stream", &body);
        Arc::get_mut(&mut final_item)
            .expect("fresh item")
            .content_rev = u64::MAX - 1;
        let full = conversation_items(key, vec![final_item]);
        view.apply(Some(&full), false, &[]);
        let lines = view.row_lines(0, 80);
        assert_eq!(
            line_facts(&lines),
            line_facts(&whole_message_lines(&body, 80)),
            "single-paragraph split render matches the whole-message render"
        );
    }

    #[test]
    fn a_long_finished_row_is_layout_cached_on_repaint() {
        // Past the old 16 KiB per-row gate a finished row was never
        // cached and re-sanitized/re-wrapped on every repaint; the
        // cache now bounds total bytes instead of refusing long rows.
        let key = session("ses_long_row");
        let body = "word ".repeat(6000);
        assert!(body.len() > 16_384, "fixture past the old per-row gate");
        let conv = conversation_items(key, vec![item("a0", &body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), false, &[]);
        let first = view.row_lines(0, 80);
        assert!(!first.is_empty());
        assert!(
            !view.layout_cache.borrow().map.is_empty(),
            "a long finished row enters the layout cache"
        );
        assert!(
            view.layout_cache.borrow().bytes > 16_384,
            "the cached entry covers the long row"
        );
    }

    #[test]
    fn a_row_with_a_running_non_shell_child_is_not_layout_cached() {
        // The running dot blink is painted for a running child even
        // when the row status is Completed, so caching that layout
        // would freeze a time-varying glyph at first paint.
        let key = session("ses_running_child");
        let running = child("c1", "Read a.rs", ItemStatus::Running);
        let group = group_item("g0", vec![running]);
        let conv = conversation_items(key, vec![group]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), false, &[]);
        let lines = view.row_lines(0, 80);
        assert!(!lines.is_empty(), "the routine row still paints");
        assert!(
            view.layout_cache.borrow().map.is_empty(),
            "no layout is cached while a child is running"
        );
    }

    #[test]
    fn switching_detail_rebuilds_wrapped_layout() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let full = conversation(key, &[("a", "alpha"), ("b", "bravo")]);
        view.apply(Some(&full), false, &[]);
        let compact = view.row_lines(0, 80);
        assert_eq!(compact.len(), 2, "one blank row precedes every block");
        assert!(view.row_lines(0, 3).len() > 2, "a narrow width rewraps");

        view.apply(Some(&full), true, &[]);
        let detailed = view.row_lines(0, 80);
        assert_eq!(detailed.len(), 2, "Detailed keeps the same block spacing");
    }

    #[test]
    fn a_long_transcript_keeps_a_bounded_cache_and_its_anchor_across_resize() {
        let key = session("ses_long");
        let items: Vec<std::sync::Arc<TranscriptItem>> = (0..10_000)
            .map(|index| item(&format!("row{index:05}"), "short message"))
            .collect();
        let conversation = conversation_items(key, items);
        let mut view = TranscriptView::new();
        view.apply(Some(&conversation), false, &[]);
        assert_eq!(view.state.ids().len(), 10_000);

        // Measuring a long window fills the cache only up to its bound.
        for index in 0..1_000 {
            assert!(!view.row_lines(index, 80).is_empty());
        }
        assert!(view.layout_cache.borrow().map.len() <= super::LAYOUT_CACHE_ROWS);
        assert!(!view.layout_cache.borrow().map.is_empty());
        let cached = view.layout_cache.borrow().map.len();
        for index in 0..1_000 {
            let _ = view.row_lines(index, 80);
        }
        assert_eq!(
            view.layout_cache.borrow().map.len(),
            cached,
            "re-measuring the same rows cannot grow the cache"
        );

        // A reading position keeps its row identity and byte offset at a new
        // width; the layout is re-measured, the semantic row is not reselected.
        view.anchor = view.anchor_at(5_000);
        view.follow_tail = false;
        let before = view.anchor.clone().expect("anchor");
        for width in [40, 80, 120, 40] {
            let current = view
                .current_anchor(width, 24)
                .expect("anchor survives resize");
            assert_eq!(current.id, before.id, "width {width}");
            assert_eq!(current.byte_offset, before.byte_offset, "width {width}");
        }
    }

    #[test]
    fn detailed_view_filters_protocol_scaffolding_only() {
        assert!(is_noisy_detailed_row(ItemKind::System));
        assert!(is_noisy_detailed_row(ItemKind::Skill));
        assert!(!is_noisy_detailed_row(ItemKind::Marker));
        assert!(!is_noisy_detailed_row(ItemKind::AssistantText));
        assert!(!is_noisy_detailed_row(ItemKind::Tool));
        // The predicate is not the behavior: a Marker must actually
        // paint through row_lines in Detailed, and System must not.
        let key = session("ses_marker");
        let mut marker_item = item("m0", "");
        {
            let m = Arc::get_mut(&mut marker_item).expect("fresh item");
            m.kind = ItemKind::Marker;
            m.heading = "Interrupted".to_owned();
            m.status = ItemStatus::Marker;
            m.marker = Some(projection::MarkerKind::Interrupted);
        }
        let mut view = TranscriptView::new();
        let conv = conversation_items(key.clone(), vec![marker_item]);
        view.apply(Some(&conv), true, &[]);
        let lines = view.row_lines(0, 80);
        let text = rendered(&lines);
        assert!(
            text.contains("⎿"),
            "marker gutter paints in Detailed: {text:?}"
        );
        assert!(
            text.contains("Interrupted"),
            "marker heading paints in Detailed: {text:?}"
        );
        let mut system_item = item("s0", "protocol scaffolding");
        {
            let m = Arc::get_mut(&mut system_item).expect("fresh item");
            m.kind = ItemKind::System;
        }
        let mut view = TranscriptView::new();
        let conv = conversation_items(key, vec![system_item]);
        view.apply(Some(&conv), true, &[]);
        assert!(
            view.row_lines(0, 80).is_empty(),
            "system rows stay filtered in Detailed"
        );
    }

    #[test]
    fn stream_split_tail_starts_follow_rendered_prefix_offsets() {
        // The blockquote prefix renders wider than its source, so a
        // source-byte split would rebase the tail before the last
        // prefix lines and the anchor search would go non-monotonic.
        let mut body = "> quoted words here\n".repeat(140);
        body.push_str("\ntailmarker words follow here");
        let key = session("ses_stream");
        let conv = conversation_items(key, vec![item("a0", &body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), false, &[]);
        for _ in 0..2 {
            // Twice: the second pass takes the cached-prefix path.
            let lines = view.row_lines(0, 80);
            let starts: Vec<usize> = lines.iter().map(|line| line.start).collect();
            assert!(
                starts.windows(2).all(|pair| pair[0] <= pair[1]),
                "monotonic starts: {starts:?}"
            );
            let tail_index = lines
                .iter()
                .position(|line| line_text(line).contains("tailmarker"))
                .expect("tail paints");
            assert!(
                lines[..tail_index]
                    .iter()
                    .all(|line| line.start <= lines[tail_index].start),
                "tail rebased after prefix"
            );
            let _ = super::line_index_at(&lines, lines[tail_index].start);
        }
        // Equality with the whole-message render, styles and starts
        // included, on both the first and the cached-prefix pass.
        let lines = view.row_lines(0, 80);
        assert_eq!(
            line_facts(&lines),
            line_facts(&whole_message_lines(&body, 80)),
            "split render matches the whole-message render"
        );
    }

    #[test]
    fn stream_split_keeps_the_paragraph_break_at_the_seam() {
        // Long enough to take the cached-prefix split: the paragraph
        // after the split must still be preceded by a blank layout
        // line, exactly as the whole-message render separates them.
        let mut body = String::new();
        for index in 0..80 {
            body.push_str(&format!(
                "paragraph {index} has several ordinary words in it\n\n"
            ));
        }
        body.push_str("tailmarker paragraph follows here");
        assert!(
            TranscriptView::stream_split(&body, 2048).is_some(),
            "fixture exercises the stream split"
        );
        let key = session("ses_stream");
        let conv = conversation_items(key, vec![item("a0", &body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&conv), false, &[]);
        for _ in 0..2 {
            // Twice: the second pass takes the cached-prefix path.
            let lines = view.row_lines(0, 80);
            let tail_index = lines
                .iter()
                .position(|line| line_text(line).contains("tailmarker"))
                .expect("tail paints");
            let before = line_text(&lines[tail_index - 1]);
            assert!(
                before.trim().is_empty(),
                "blank separator before the tail paragraph: {before:?}"
            );
            let starts: Vec<usize> = lines.iter().map(|line| line.start).collect();
            assert!(
                starts.windows(2).all(|pair| pair[0] <= pair[1]),
                "monotonic starts across the seam: {starts:?}"
            );
        }
        let lines = view.row_lines(0, 80);
        assert_eq!(
            line_facts(&lines),
            line_facts(&whole_message_lines(&body, 80)),
            "split render matches the whole-message render"
        );
    }

    #[test]
    fn live_tail_bytes_never_starts_mid_escape_or_mid_grapheme() {
        let esc_text = format!("abcd\u{1b}[38;5;196m{}", "x".repeat(20));
        let tail = super::live_tail_bytes(&esc_text, 24);
        assert_eq!(tail, "x".repeat(20), "partial CSI dropped whole: {tail:?}");
        let combining = format!("aaaae\u{301}{}", "b".repeat(10));
        assert_eq!(super::live_tail_bytes(&combining, 12), "b".repeat(10));
        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let zwj = format!("aa{family}{}", "b".repeat(4));
        assert_eq!(super::live_tail_bytes(&zwj, zwj.len() - 9), "bbbb");
    }

    #[test]
    fn a_short_final_assistant_reply_is_painted_without_a_large_delta() {
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let empty = conversation(key.clone(), &[("q", ""), ("a", "")]);
        view.apply(Some(&empty), false, &[]);
        let brief = conversation(key, &[("q", ""), ("a", "ok")]);
        view.apply(Some(&brief), false, &[]);
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).expect("short final backend");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw short final reply");
        let buffer = terminal.backend().buffer();
        let painted: String = (0..8)
            .map(|row| {
                (0..40)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            painted.contains("ok"),
            "a short final assistant reply must be visible: {painted}"
        );
    }

    #[test]
    fn user_prompt_strip_uses_chevron_and_full_width_background() {
        let key = session("ses_user");
        let mut prompt = item("prompt", "a user prompt");
        Arc::get_mut(&mut prompt).expect("fresh item").kind = ItemKind::UserText;
        let full = conversation_items(key, vec![prompt]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let lines = view.row_lines(0, 80);
        // Line 0 is the blank separator; line 1 is the prompt itself.
        assert!(
            line_text(&lines[1]).starts_with("> a user prompt"),
            "{lines:?}"
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        // The prompt row (first painted row after the blank separator at the
        // tail starts with blank, so the prompt is row 1) carries USER_BG in
        // every cell; the blank row above carries none.
        for column in 0..80 {
            let prompt_cell = buffer.cell((column, 1)).expect("cell");
            assert_eq!(
                prompt_cell.bg,
                margarita_ui::theme::USER_BG,
                "prompt cell {column} keeps the strip background"
            );
            let blank_cell = buffer.cell((column, 0)).expect("cell");
            assert_ne!(
                blank_cell.bg,
                margarita_ui::theme::USER_BG,
                "blank separator cell {column} stays unstyled"
            );
        }
        // Same strip at the narrow size.
        let narrow = view.row_lines(0, 40);
        assert!(line_text(&narrow[1]).starts_with("> a user prompt"));
    }

    #[test]
    fn a_twenty_thousand_character_prompt_paints_the_cut_marker() {
        let key = session("ses_long_prompt");
        let body: String = (0..2_000)
            .map(|index| format!("line {index} of the prompt\n"))
            .collect();
        assert!(body.chars().count() > 10_000);
        let mut prompt = item("prompt", &body);
        Arc::get_mut(&mut prompt).expect("fresh item").kind = ItemKind::UserText;
        let full = conversation_items(key, vec![prompt]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("… +"), "cut marker painted: {text:.200}");
        assert!(text.contains("lines …"), "cut marker painted");
        assert!(text.contains("line 0 of the prompt"), "head is kept");
        assert!(
            text.contains("line 1999 of the prompt"),
            "tail is kept: {}",
            &text[text.len().saturating_sub(200)..]
        );
        assert!(
            !text.contains("line 1000 of the prompt"),
            "the middle is cut"
        );
    }

    /// TestBackend dump helper for the C2 capture files (owner sign-off).
    #[test]
    #[ignore = "capture generation"]
    fn dump_c2_captures() {
        let key = session("ses_a");
        let mut prompt = item("p0", "please summarise the attached report");
        Arc::get_mut(&mut prompt).expect("fresh item").kind = ItemKind::UserText;
        let mut second = item("p1", "and keep it under one page");
        Arc::get_mut(&mut second).expect("fresh item").kind = ItemKind::UserText;
        let full = conversation_items(
            key.clone(),
            vec![prompt, item("a0", "Here is the summary."), second],
        );
        for (width, height) in [(80u16, 24u16), (120, 35)] {
            let mut view = TranscriptView::new();
            view.apply(Some(&full), false, &[]);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
            terminal
                .draw(|frame| view.render(frame, frame.area()))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            println!("{width}x{height}");
            for row in 0..height {
                let text: String = (0..width)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                let bg: String = (0..width)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| match cell.bg {
                        margarita_ui::theme::USER_BG => 'U',
                        _ => '.',
                    })
                    .collect();
                println!("{row:02}|{text}| bg:{bg}");
            }
        }
        // C2-11 session header at 40 and 120 columns (via welcome::lines).
        for w in [40usize, 120] {
            let header = margarita_ui::welcome::lines(
                &margarita_ui::welcome::Facts {
                    greeting: "hey!",
                    detail: "build · anthropic/claude#fast".to_owned(),
                    directory: "/work/margarita",
                },
                w,
            );
            println!("header-{w}");
            for line in &header {
                println!("{}|", line.to_string().trim_end());
            }
        }
        // C2-10 subagent groups: 3 agents with a failure, and expansion.
        {
            let d = |id: &str, who: &str, status: ItemStatus| {
                let mut c = child(id, &format!("Delegate {who}"), status);
                c.name = "delegate".to_owned();
                c
            };
            let conv = conversation_items(
                key.clone(),
                vec![group_item(
                    "ag",
                    vec![
                        d("a1", "reviewer", ItemStatus::Running),
                        d("a2", "tester", ItemStatus::Completed),
                        d("a3", "fixer", ItemStatus::Failed),
                    ],
                )],
            );
            for (w, h) in [(80u16, 24u16), (120, 35)] {
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), false, &[]);
                let mut term = Terminal::new(TestBackend::new(w, h)).expect("agents terminal");
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("agents-{w}x{h}");
                for row in 0..h {
                    let text: String = (0..w)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    println!("{row:02}|{text}|");
                }
                // Expansion paints individual tool rows under the header.
                v.expanded_groups
                    .insert(TranscriptItemId::from_encoded("a1"));
                let text = rendered(&v.row_lines(0, w));
                println!("agents-expanded-{w}");
                for line in text.lines().take(8) {
                    println!("{line}|");
                }
            }
        }
        // C2-09 running shell tail (aged past 2 s) and a shell entry.
        {
            let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
            shell_child.name = "bash".to_owned();
            shell_child.body = (1..=12)
                .map(|i| format!("out {i}"))
                .collect::<Vec<_>>()
                .join("\n");
            let conv = conversation_items(
                key.clone(),
                vec![
                    group_item("g9", vec![shell_child]),
                    shell_item("se1", "cargo build", "build ok", ItemStatus::Completed),
                ],
            );
            for (w, h) in [(80u16, 24u16), (120, 35)] {
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), false, &[]);
                v.running_seen.insert(
                    TranscriptItemId::from_encoded("sh1"),
                    Instant::now() - Duration::from_secs(3),
                );
                let mut term = Terminal::new(TestBackend::new(w, h)).expect("shell terminal");
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("shells-{w}x{h}");
                for row in 0..h {
                    let text: String = (0..w)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    println!("{row:02}|{text}|");
                }
            }
        }
        // C2-08 pill: scrolled up with nothing new, then with 2 new messages.
        {
            let key2 = session("ses_a");
            let mut items: Vec<_> = (0..12)
                .map(|i| item(&format!("r{i}"), &format!("reply {i}")))
                .collect();
            let conv = conversation_items(key2.clone(), items.clone());
            let mut v = TranscriptView::new();
            v.apply(Some(&conv), false, &[]);
            let mut term = Terminal::new(TestBackend::new(80, 24)).expect("pill terminal");
            let dump = |term: &mut Terminal<TestBackend>, v: &mut TranscriptView, tag: &str| {
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("pill-{tag}-80x24");
                for row in 0..24u16 {
                    let text: String = (0..80)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    println!("{row:02}|{text}|");
                }
            };
            v.scroll(5, 80, 24);
            dump(&mut term, &mut v, "jump");
            items.push(item("n1", "fresh answer one"));
            items.push(item("n2", "fresh answer two"));
            v.apply(Some(&conversation_items(key2, items)), false, &[]);
            dump(&mut term, &mut v, "new2");
        }
        // C2-07 live-turn line: running with tokens/stall, and the done line.
        for (label, facts) in [
            (
                "live",
                margarita_ui::throbber::Facts {
                    phase: margarita_ui::throbber::Phase::Running,
                    started_at_ms: margarita_ui::throbber::now_ms().saturating_sub(42_000),
                    completed_label: None,
                    output_tokens: Some(63_600),
                    activity: Some(margarita_ui::throbber::Activity::Shell),
                    seed: 3,
                    reduced_motion: true,
                    ascii: false,
                    label_override: None,
                    stall: 0,
                },
            ),
            (
                "stalled",
                margarita_ui::throbber::Facts {
                    phase: margarita_ui::throbber::Phase::Running,
                    started_at_ms: margarita_ui::throbber::now_ms().saturating_sub(42_000),
                    completed_label: None,
                    output_tokens: Some(63_600),
                    activity: Some(margarita_ui::throbber::Activity::Shell),
                    seed: 3,
                    reduced_motion: true,
                    ascii: false,
                    label_override: None,
                    stall: 1000,
                },
            ),
            (
                "done",
                margarita_ui::throbber::Facts {
                    phase: margarita_ui::throbber::Phase::Completed,
                    started_at_ms: margarita_ui::throbber::now_ms().saturating_sub(42_000),
                    completed_label: Some("Done in 42s · 2:40 PM".to_owned()),
                    output_tokens: None,
                    activity: None,
                    seed: 3,
                    reduced_motion: true,
                    ascii: false,
                    label_override: None,
                    stall: 0,
                },
            ),
        ] {
            for (w, h) in [(80u16, 24u16), (120, 35)] {
                let conv = conversation_items(key.clone(), vec![item("a0", "latest output")]);
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), false, &[]);
                v.set_activity(Some(facts.clone()));
                let mut term = Terminal::new(TestBackend::new(w, h)).expect("live terminal");
                term.draw(|f| v.render(f, f.area())).expect("draw");
                let buf = term.backend().buffer();
                println!("live-{label}-{w}x{h}");
                for row in 0..h {
                    let text: String = (0..w)
                        .filter_map(|col| buf.cell((col, row)))
                        .map(|cell| cell.symbol().to_owned())
                        .collect::<String>()
                        .trim_end()
                        .to_owned();
                    if text.contains('◜') || text.contains('◌') || text.contains("Done in") {
                        let glyph_fg = (0..w)
                            .filter_map(|col| buf.cell((col, row)))
                            .next()
                            .map(|cell| cell.fg);
                        println!("{row:02}|{text}| glyph_fg={glyph_fg:?}");
                    }
                }
            }
        }
        // C2-06 two-hunk diff, numbered and wrapped, at 40/80/120.
        let make_diff = |numbered: bool| {
            let patch = [
                "@@ -10,3 +20,3 @@",
                "-the quick brown fox jumps",
                "+the quick red fox jumps over the lazy dog repeatedly and onwards",
                " unchanged line here",
                "@@ -30,2 +40,2 @@",
                "-second hunk old",
                "+second hunk new",
            ];
            let mut additions = 0usize;
            let mut deletions = 0usize;
            let mut lines = Vec::new();
            let (mut old_no, mut new_no) = (10u32, 20u32);
            for raw in patch {
                let kind = match raw.chars().next() {
                    Some('+') if !raw.starts_with("+++") => DiffLineKind::Add,
                    Some('-') if !raw.starts_with("---") => DiffLineKind::Remove,
                    Some('@') => DiffLineKind::Header,
                    _ => DiffLineKind::Context,
                };
                let (old_line, new_line) = if numbered {
                    match kind {
                        DiffLineKind::Add => {
                            let n = new_no;
                            new_no += 1;
                            (None, Some(n))
                        }
                        DiffLineKind::Remove => {
                            let n = old_no;
                            old_no += 1;
                            (Some(n), None)
                        }
                        DiffLineKind::Context => {
                            let n = new_no;
                            old_no += 1;
                            new_no += 1;
                            (Some(n), Some(n))
                        }
                        DiffLineKind::Header => (None, None),
                    }
                } else {
                    (None, None)
                };
                match kind {
                    DiffLineKind::Add => additions += 1,
                    DiffLineKind::Remove => deletions += 1,
                    _ => {}
                }
                lines.push(DiffLine {
                    kind,
                    text: raw.to_owned(),
                    old_line,
                    new_line,
                });
            }
            DiffPreview {
                path: Some("src/a.rs".to_owned()),
                lines,
                additions,
                deletions,
                hidden: 0,
                numbered,
            }
        };
        for numbered in [true, false] {
            for w in [40u16, 80, 120] {
                let mut e = child("e0", "Edit src/a.rs", ItemStatus::Completed);
                e.name = "edit".to_owned();
                e.diff = Some(make_diff(numbered));
                let conv = conversation_items(key.clone(), vec![group_item("g6", vec![e])]);
                let mut v = TranscriptView::new();
                v.apply(Some(&conv), true, &[]);
                let term_lines = v.row_lines(0, w);
                println!("diff-{w} numbered={numbered}");
                for line in term_lines.iter() {
                    let text = line_text(line);
                    if !text.trim().is_empty() {
                        println!("{text}|");
                    }
                }
            }
        }
        // C2-05 summaries: running group in present tense, done group past.
        for (w, h) in [(80u16, 24u16), (120, 35)] {
            let mut v = TranscriptView::new();
            let live = conversation_items(
                key.clone(),
                vec![group_item(
                    "sum",
                    vec![
                        child("s1", "Shell make", ItemStatus::Running),
                        child("s2", "Shell test", ItemStatus::Running),
                        child("s3", "Read a.rs", ItemStatus::Completed),
                    ],
                )],
            );
            v.apply(Some(&live), false, &[]);
            let mut term = Terminal::new(TestBackend::new(w, h)).expect("summary terminal");
            term.draw(|f| v.render(f, f.area())).expect("draw");
            let buf = term.backend().buffer();
            println!("summary-{w}x{h}");
            for row in 0..h {
                let text: String = (0..w)
                    .filter_map(|col| buf.cell((col, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                println!("{row:02}|{text}|");
            }
        }
        // C2-04 result previews: 3-line compact budget, gutter and marker.
        let mk = |id: &str, label: &str, status: ItemStatus, n: usize| {
            let mut c = child(id, label, status);
            c.body = (1..=n)
                .map(|i| format!("out {i}"))
                .collect::<Vec<_>>()
                .join("\n");
            c
        };
        let mut marker_item = item("m0", "");
        {
            let m = Arc::get_mut(&mut marker_item).expect("fresh item");
            m.kind = ItemKind::Marker;
            m.heading = "Interrupted".to_owned();
            m.status = ItemStatus::Marker;
            m.marker = Some(projection::MarkerKind::Interrupted);
        }
        let results = conversation_items(
            key.clone(),
            vec![
                group_item("r1", vec![mk("x1", "Read a.rs", ItemStatus::Completed, 8)]),
                marker_item,
            ],
        );
        for (w, h) in [(80u16, 24u16), (120, 35)] {
            let mut v = TranscriptView::new();
            v.apply(Some(&results), true, &[]);
            let mut term = Terminal::new(TestBackend::new(w, h)).expect("results terminal");
            term.draw(|f| v.render(f, f.area())).expect("draw");
            let buf = term.backend().buffer();
            println!("results-{w}x{h}");
            for row in 0..h {
                let text: String = (0..w)
                    .filter_map(|col| buf.cell((col, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                println!("{row:02}|{text}|");
            }
        }
        // C2-03 tool rows at 80x24 and 120x35, completed/failed/running.
        let show = |id: &str, label: &str, status: ItemStatus, body: &str| {
            let mut c = child(id, label, status);
            c.body = body.to_owned();
            c
        };
        let tools = conversation_items(
            key.clone(),
            vec![group_item(
                "tools",
                vec![
                    show("t1", "Read src/a.rs", ItemStatus::Completed, "fn main() {}"),
                    show(
                        "t2",
                        "Shell cargo test",
                        ItemStatus::Failed,
                        "error: 3 tests failed",
                    ),
                    show("t3", "Shell cargo build", ItemStatus::Running, ""),
                ],
            )],
        );
        for (w, h) in [(80u16, 24u16), (120, 35)] {
            let mut v = TranscriptView::new();
            v.apply(Some(&tools), true, &[]);
            let mut term = Terminal::new(TestBackend::new(w, h)).expect("tools terminal");
            term.draw(|f| v.render(f, f.area())).expect("draw");
            let buf = term.backend().buffer();
            println!("tools-{w}x{h}");
            for row in 0..h {
                let text: String = (0..w)
                    .filter_map(|col| buf.cell((col, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned();
                println!("{row:02}|{text}|");
            }
        }
        // C2-02 markdown details through the real prose path.
        let md = item(
            "a1",
            "# Top heading\n\nWait ~5 minutes, see [docs](https://example.invalid) and run `make it`.\n\n> quoted line\n\n---\n\n```\nfenced block\n```",
        );
        let mut md_view = TranscriptView::new();
        md_view.apply(Some(&conversation_items(key.clone(), vec![md])), false, &[]);
        let mut md_terminal = Terminal::new(TestBackend::new(80, 24)).expect("md terminal");
        md_terminal
            .draw(|frame| md_view.render(frame, frame.area()))
            .expect("md draw");
        let md_buffer = md_terminal.backend().buffer();
        println!("markdown-80x24");
        for row in 0..24u16 {
            let text: String = (0..80)
                .filter_map(|column| md_buffer.cell((column, row)))
                .map(|cell| cell.symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned();
            println!("{row:02}|{text}|");
        }
        // The long-prompt cut line, from the laid-out row at 80 columns.
        let body: String = (0..2_000)
            .map(|i| format!("line {i} of the prompt\n"))
            .collect();
        let mut long = item("p2", &body);
        Arc::get_mut(&mut long).expect("fresh item").kind = ItemKind::UserText;
        let long_view = {
            let mut v = TranscriptView::new();
            v.apply(Some(&conversation_items(key, vec![long])), false, &[]);
            v
        };
        for line in long_view.row_lines(0, 80).iter() {
            let text = line_text(line);
            if text.contains("lines …") {
                println!("cut|{text}|");
            }
        }
    }

    #[test]
    fn running_shell_child_shows_tail_status_and_hint_after_two_seconds() {
        let key = session("ses_a");
        let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
        shell_child.name = "bash".to_owned();
        shell_child.kind = harness_api::ToolKind::Shell;
        shell_child.body = (1..=12)
            .map(|i| format!("out {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let full = conversation_items(key.clone(), vec![group_item("g", vec![shell_child])]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        // Freshly seen: only the command line.
        let fresh = rendered(&view.row_lines(0, 80));
        assert!(fresh.contains("└ $ cargo test"), "{fresh}");
        assert!(!fresh.contains("out 12"), "before 2 s no tail: {fresh}");
        // Backdate the observed start past the threshold.
        let started = Instant::now() - Duration::from_secs(3);
        view.running_seen
            .insert(TranscriptItemId::from_encoded("sh1"), started);
        let aged = rendered(&view.row_lines(0, 80));
        assert!(aged.contains("      out 8"), "{aged}");
        assert!(aged.contains("      out 12"), "{aged}");
        assert!(!aged.contains("      out 7"), "only the last five: {aged}");
        assert!(aged.contains("+12 lines ·"), "{aged}");
        assert!(aged.contains("(ctrl+b to run in background)"), "{aged}");
    }

    #[test]
    fn running_shell_child_with_empty_body_shows_running_elapsed() {
        let key = session("ses_a");
        let mut shell_child = child("sh1", "Shell cargo test", ItemStatus::Running);
        shell_child.name = "bash".to_owned();
        shell_child.kind = harness_api::ToolKind::Shell;
        let full = conversation_items(key, vec![group_item("g", vec![shell_child])]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.running_seen.insert(
            TranscriptItemId::from_encoded("sh1"),
            Instant::now() - Duration::from_secs(3),
        );
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("Running…"), "{text}");
        assert!(text.contains("(ctrl+b to run in background)"), "{text}");
    }

    #[test]
    fn shell_entry_title_carries_shell_colours_and_size_formats() {
        assert_eq!(super::blocks::format_size(512), "512 B");
        assert_eq!(super::blocks::format_size(2048), "2.0 KB");
        assert_eq!(super::blocks::format_size(2 * 1024 * 1024), "2.0 MB");
        let key = session("ses_a");
        let mut view = TranscriptView::new();
        let shell = shell_item("shell", "cargo test", "done output", ItemStatus::Completed);
        let full = conversation_items(key, vec![shell]);
        view.shell_sizes.insert("sh-x".to_owned(), 2048);
        view.apply(Some(&full), false, &[]);
        let lines = view.row_lines(0, 80);
        let title = &lines[1];
        assert_eq!(title.spans[0].content, "!");
        assert_eq!(title.spans[0].style.fg, Some(margarita_ui::theme::SHELL));
        assert_eq!(title.spans[2].style.fg, Some(margarita_ui::theme::TEXT));
        assert_eq!(title.spans[2].style.bg, Some(margarita_ui::theme::SHELL_BG));
    }

    fn delegate(id: &str, label: &str, status: ItemStatus) -> ToolChild {
        let mut c = child(id, label, status);
        c.name = "delegate".to_owned();
        c
    }

    #[test]
    fn three_agents_render_header_tree_and_failure_count() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Running),
                    delegate("a2", "Delegate tester", ItemStatus::Completed),
                    delegate("a3", "Delegate fixer", ItemStatus::Failed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("● 3 background agents launched…"), "{text}");
        assert!(text.contains("├─ Agent reviewer · running"), "{text}");
        assert!(text.contains("├─ Agent tester · finished"), "{text}");
        assert!(text.contains("└─ Agent fixer · failed"), "{text}");
        assert!(text.contains("· 1 failed"), "{text}");
    }

    #[test]
    fn finished_agents_header_counts_failures() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Completed),
                    delegate("a2", "Delegate tester", ItemStatus::Failed),
                    delegate("a3", "Delegate fixer", ItemStatus::Completed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("3 agents finished · 1 failed"), "{text}");
    }

    fn system_item(id: &str, body: &str) -> std::sync::Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(item(id, body)).expect("single owner");
        value.kind = ItemKind::System;
        value.marker = Some(projection::MarkerKind::BackgroundResult);
        Arc::new(value)
    }

    #[test]
    fn five_agents_mixed_paint_one_row_each_and_no_bodies() {
        let key = session("ses_a");
        let mut tester = delegate("a2", "Delegate tester", ItemStatus::Completed);
        tester.body = "agent body text".to_owned();
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Running),
                    tester,
                    delegate("a3", "Delegate fixer", ItemStatus::Failed),
                    delegate("a4", "Delegate scout", ItemStatus::Completed),
                    delegate("a5", "Delegate writer", ItemStatus::Running),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let lines = view.row_lines(0, 80);
        let text = rendered(&lines);
        assert!(text.contains("5 background agents launched"), "{text}");
        assert!(text.contains("· 1 failed"), "{text}");
        assert!(text.contains("├─ Agent reviewer · running"), "{text}");
        assert!(text.contains("├─ Agent tester · finished"), "{text}");
        assert!(text.contains("├─ Agent fixer · failed"), "{text}");
        assert!(text.contains("├─ Agent scout · finished"), "{text}");
        assert!(text.contains("└─ Agent writer · running"), "{text}");
        assert!(!text.contains("agent body text"), "no bodies: {text}");
        // The failed agent's marker is red; its text stays normal color.
        let failed = lines
            .iter()
            .find(|line| line_text(line).contains("Agent fixer"))
            .expect("failed agent row");
        assert_eq!(
            failed.spans[0].style.fg,
            Some(margarita_ui::theme::ERROR),
            "{text}"
        );
        assert_eq!(
            failed.spans[1].style.fg,
            Some(margarita_ui::theme::TEXT),
            "{text}"
        );
    }

    #[test]
    fn five_agents_all_finished_say_finished_on_every_row() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Completed),
                    delegate("a2", "Delegate tester", ItemStatus::Completed),
                    delegate("a3", "Delegate fixer", ItemStatus::Completed),
                    delegate("a4", "Delegate scout", ItemStatus::Completed),
                    delegate("a5", "Delegate writer", ItemStatus::Completed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("5 agents finished"), "{text}");
        assert!(!text.contains("launched"), "{text}");
        let finished_rows = text
            .lines()
            .filter(|line| line.contains("· finished"))
            .count();
        assert_eq!(finished_rows, 5, "{text}");
    }

    fn rendered_system(body: &str, width: u16, detailed: bool) -> (Vec<LayoutLine>, String) {
        let key = session("ses_a");
        let full = conversation_items(key, vec![system_item("s1", body)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), detailed, &[]);
        let lines: Vec<LayoutLine> = view.row_lines(0, width).iter().cloned().collect();
        let text = rendered(&lines);
        (lines, text)
    }

    /// A marked background-notice row that carries a typed payload.
    fn background_system(
        body: &str,
        outcome: harness_api::BackgroundOutcome,
    ) -> Arc<TranscriptItem> {
        let mut value = Arc::try_unwrap(system_item("s1", body)).expect("single owner");
        value.background = Some(harness_api::BackgroundResult {
            agent: "error-handler".to_owned(),
            session: Some("ses_child".to_owned()),
            outcome,
            summary: Some(body.to_owned()),
        });
        Arc::new(value)
    }

    fn rendered_background(
        body: &str,
        outcome: harness_api::BackgroundOutcome,
        width: u16,
        detailed: bool,
    ) -> (Vec<LayoutLine>, String) {
        let key = session("ses_a");
        let full = conversation_items(key, vec![background_system(body, outcome)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), detailed, &[]);
        let lines: Vec<LayoutLine> = view.row_lines(0, width).iter().cloned().collect();
        let text = rendered(&lines);
        (lines, text)
    }

    #[test]
    fn error_handler_succeeded_renders_as_success() {
        let body = "Background agent error-handler (ses_child) finished (end_turn). Patched it.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Succeeded, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::SUCCESS));
        assert_eq!(bullet.spans[1].style.fg, Some(margarita_ui::theme::TEXT));
    }

    #[test]
    fn failure_notice_paints_a_red_bullet_with_white_text() {
        let body = "Background agent error-handler (ses_child) failed. error: boom";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Failed, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::ERROR));
        assert_eq!(
            bullet.spans[1].style.fg,
            Some(margarita_ui::theme::TEXT),
            "title text never takes the error color: {text}"
        );
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("error: boom"))
            .expect("prose line");
        assert_eq!(
            prose.spans[0].style.fg,
            Some(margarita_ui::theme::TEXT),
            "failed prose stays white, never DIM: {text}"
        );
    }

    #[test]
    fn unknown_outcome_renders_a_dim_finished_bullet() {
        let body = "Background agent error-handler (ses_child) finished (forked).";
        let outcome = harness_api::BackgroundOutcome::unknown("outcome", "forked");
        let (lines, text) = rendered_background(body, outcome, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::DIM));
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("(forked)"))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));

        // A marked row without a typed payload paints the same dim bullet.
        let (lines, text) = rendered_system(body, 120, true);
        assert!(text.contains("● Agent finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::DIM));
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("(forked)"))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn running_notice_is_dim_and_not_finished() {
        let body = "Background agent error-handler (ses_child) running. partial answer";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Running, 120, true);
        assert!(text.contains("● Agent error-handler running"), "{text}");
        assert!(!text.contains("error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler running"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn cancelled_notice_paints_a_red_bullet() {
        let body = "Background agent error-handler (ses_child) cancelled.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Cancelled, 120, true);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::ERROR));
    }

    #[test]
    fn background_notice_paints_in_compact_mode() {
        let body =
            "Background agent error-handler (ses_child) finished (end_turn). Read its answer.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Succeeded, 160, false);
        assert!(text.contains("● Agent error-handler finished"), "{text}");
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(bullet.spans[0].style.fg, Some(margarita_ui::theme::SUCCESS));
        assert_eq!(bullet.spans[1].style.fg, Some(margarita_ui::theme::TEXT));
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("Read its answer."))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn success_notice_stays_green_when_the_answer_mentions_an_error() {
        let body = "Background agent error-handler (ses_child) finished (end_turn). Fixed the parser error and shipped it.";
        let (lines, text) =
            rendered_background(body, harness_api::BackgroundOutcome::Succeeded, 160, true);
        let bullet = lines
            .iter()
            .find(|line| line_text(line).contains("Agent error-handler finished"))
            .expect("bullet line");
        assert_eq!(
            bullet.spans[0].style.fg,
            Some(margarita_ui::theme::SUCCESS),
            "prose keywords never redden a successful notice: {text}"
        );
        let prose = lines
            .iter()
            .find(|line| line_text(line).contains("parser error"))
            .expect("prose line");
        assert_eq!(prose.spans[0].style.fg, Some(margarita_ui::theme::DIM));
    }

    #[test]
    fn ordinary_user_prose_is_unchanged() {
        let key = session("ses_a");
        let mut value = Arc::try_unwrap(item("u1", "hello there")).expect("single owner");
        value.kind = ItemKind::UserText;
        let full = conversation_items(key, vec![Arc::new(value)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("> hello there"), "{text}");
        assert!(!text.contains("Agent finished"), "{text}");
    }

    #[test]
    fn single_delegate_stays_a_tool_row_with_done_line() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![delegate("a1", "Delegate reviewer", ItemStatus::Completed)],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("● Delegate(reviewer)"), "{text}");
        assert!(text.contains("  ⎿  Done"), "{text}");
    }

    #[test]
    fn agents_expand_on_toggle_into_tool_rows() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![group_item(
                "g",
                vec![
                    delegate("a1", "Delegate reviewer", ItemStatus::Completed),
                    delegate("a2", "Delegate tester", ItemStatus::Completed),
                ],
            )],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("a1"));
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("● Delegate(reviewer)"), "{text}");
        assert!(text.contains("● Delegate(tester)"), "{text}");
    }

    fn expanded_reads_view(count: usize, running: Option<usize>) -> TranscriptView {
        let key = session("ses_a");
        let children: Vec<ToolChild> = (0..count)
            .map(|index| {
                let status = if Some(index) == running {
                    ItemStatus::Running
                } else {
                    ItemStatus::Completed
                };
                let mut entry = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    status,
                );
                entry.name = "read".to_owned();
                entry
            })
            .collect();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        view
    }

    #[test]
    fn page_children_wraps_and_repaints_the_selected_page() {
        let key = session("ses_a");
        let children: Vec<ToolChild> = (0..27)
            .map(|index| {
                let mut child = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    ItemStatus::Completed,
                );
                child.name = "read".to_owned();
                child
            })
            .collect();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));

        let first = rendered(&view.row_lines(0, 80));
        assert!(
            first.contains("showing 10 of 27 nested calls · page 1/3 · [/] page"),
            "{first}"
        );
        assert!(first.contains("file-00"), "{first}");
        assert!(!first.contains("file-10"), "{first}");

        assert!(view.page_children(1));
        let second = rendered(&view.row_lines(0, 80));
        assert!(second.contains("page 2/3"), "{second}");
        assert!(second.contains("file-10"), "{second}");
        assert!(!second.contains("file-00"), "{second}");

        assert!(view.page_children(1));
        let third = rendered(&view.row_lines(0, 80));
        assert!(
            third.contains("showing 7 of 27 nested calls · page 3/3"),
            "{third}"
        );

        // Paging wraps in both directions and repaints the new page.
        assert!(view.page_children(1));
        let wrapped = rendered(&view.row_lines(0, 80));
        assert!(wrapped.contains("page 1/3"), "{wrapped}");
        assert!(view.page_children(-1));
        let back = rendered(&view.row_lines(0, 80));
        assert!(back.contains("page 3/3"), "{back}");
    }

    #[test]
    fn page_children_is_a_noop_on_a_single_page() {
        let key = session("ses_a");
        let children: Vec<ToolChild> = (0..3)
            .map(|index| {
                let mut child = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    ItemStatus::Completed,
                );
                child.name = "read".to_owned();
                child
            })
            .collect();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        assert!(!view.page_children(1));
        let text = rendered(&view.row_lines(0, 80));
        // Nothing omitted on a single page: no footer at all.
        assert!(!text.contains("showing"), "{text}");
        assert!(!text.contains("[/]"), "{text}");
    }

    #[test]
    fn page_children_moves_from_the_displayed_running_page() {
        // Regression: the painter defaulted to the running page (2) while
        // the pager assumed page 0, so `]` stored 1 (no move) and `[`
        // stored 2 (moved forward). Keys must move from what is shown.
        let mut view = expanded_reads_view(27, Some(12));
        let default = rendered(&view.row_lines(0, 80));
        assert!(default.contains("page 2/3"), "{default}");
        assert!(default.contains("file-12"), "{default}");
        assert!(!default.contains("file-00"), "{default}");

        assert!(view.page_children(1));
        let third = rendered(&view.row_lines(0, 80));
        assert!(third.contains("page 3/3"), "{third}");
        assert!(third.contains("file-20"), "{third}");
        assert!(!third.contains("file-12"), "{third}");

        assert!(view.page_children(-1));
        let back = rendered(&view.row_lines(0, 80));
        assert!(back.contains("page 2/3"), "{back}");
        assert!(back.contains("file-12"), "{back}");
    }

    #[test]
    fn explicit_page_zero_is_distinct_from_the_running_default() {
        let mut view = expanded_reads_view(27, Some(12));
        let row_id = view.state.row(0).expect("row").id.clone();
        let group_id = TranscriptItemId::from_encoded("c00");

        // The layout cache key must not conflate the implicit default
        // with an explicit page 0.
        let default_key = super::LayoutCacheKey {
            id: row_id.clone(),
            revision: 1,
            width: 80,
            detailed: false,
            child_pages: vec![(group_id.clone(), None)],
            shell_size: None,
            background_hint: false,
            reduced_motion: false,
        };
        let explicit_zero_key = super::LayoutCacheKey {
            child_pages: vec![(group_id.clone(), Some(0))],
            ..default_key.clone()
        };
        assert_ne!(default_key, explicit_zero_key);

        let default = rendered(&view.row_lines(0, 80));
        assert!(default.contains("page 2/3"), "{default}");

        view.child_pages.insert(group_id.clone(), 0);
        let first = rendered(&view.row_lines(0, 80));
        assert!(first.contains("page 1/3"), "{first}");
        assert!(first.contains("file-00"), "{first}");
        assert!(!first.contains("file-12"), "{first}");

        view.child_pages.remove(&group_id);
        let again = rendered(&view.row_lines(0, 80));
        assert!(again.contains("page 2/3"), "{again}");
    }

    #[test]
    fn failed_child_paints_standalone_on_every_group_page() {
        // `is_foldable` keeps Failed children out of the folded group and
        // the fold splits the read run around it (21 reads before, 5
        // after), so the failure paints as its own row between the two
        // segments no matter which page of the first segment is shown.
        let key = session("ses_a");
        let mut children: Vec<ToolChild> = (0..27)
            .map(|index| {
                let mut entry = child(
                    &format!("c{index:02}"),
                    &format!("Read file-{index:02}.rs"),
                    ItemStatus::Completed,
                );
                entry.name = "read".to_owned();
                entry
            })
            .collect();
        children[21].status = ItemStatus::Failed;
        children[21].body = "boom at 21".to_owned();
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));

        let first = rendered(&view.row_lines(0, 80));
        assert!(first.contains("Read 21 files"), "{first}");
        assert!(first.contains("Read 5 files"), "{first}");
        assert!(first.contains("boom at 21"), "{first}");

        assert!(view.page_children(1));
        assert!(view.page_children(1));
        let last = rendered(&view.row_lines(0, 80));
        assert!(
            last.contains("showing 1 of 21 nested calls · page 3/3"),
            "{last}"
        );
        // The trailing 5-read segment stays collapsed (its first call was
        // never expanded), but the standalone failure still shows.
        assert!(last.contains("Read 5 files"), "{last}");
        assert!(last.contains("boom at 21"), "{last}");
    }

    fn read_range(prefix: &str, start: usize, count: usize) -> Vec<ToolChild> {
        (start..start + count)
            .map(|index| {
                let mut entry = child(
                    &format!("{prefix}{index:02}"),
                    &format!("Read file-{prefix}{index:02}.rs"),
                    ItemStatus::Completed,
                );
                entry.name = "read".to_owned();
                entry
            })
            .collect()
    }

    fn failed_bash(id: &str) -> ToolChild {
        let mut entry = child(id, "Shell boom", ItemStatus::Failed);
        entry.name = "bash".to_owned();
        entry.body = "boom".to_owned();
        entry
    }

    #[test]
    fn two_segments_on_one_row_page_independently() {
        let key = session("ses_a");
        let mut children = read_range("c", 0, 25);
        children.push(failed_bash("c25"));
        children.extend(read_range("c", 26, 15));
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c26"));

        // The anchor row's first expanded group is segment 1 (25 calls).
        assert!(view.page_children(1));
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("showing 10 of 25 nested calls · page 2/3"),
            "{text}"
        );
        assert!(text.contains("file-c10.rs"), "{text}");
        assert!(!text.contains("file-c00.rs"), "{text}");
        // Segment 2 (15 calls) keeps its own page and footer.
        assert!(
            text.contains("showing 10 of 15 nested calls · page 1/2"),
            "{text}"
        );
        assert!(text.contains("file-c26.rs"), "{text}");
        assert!(!text.contains("file-c36.rs"), "{text}");
    }

    #[test]
    fn page_children_noops_without_an_expanded_group_or_in_detailed() {
        let mut view = expanded_reads_view(27, None);
        view.expanded_groups.clear();
        assert!(!view.page_children(1));
        assert!(!view.page_children(-1));

        let mut detailed = expanded_reads_view(27, None);
        detailed.detailed = true;
        assert!(!detailed.page_children(1));
    }

    #[test]
    fn paging_targets_first_expanded_after_the_anchor() {
        let key = session("ses_a");
        let full = conversation_items(
            key,
            vec![
                group_item("ga", read_range("a", 0, 27)),
                item("sep1", "break"),
                group_item("gb", read_range("b", 0, 27)),
                item("sep2", "break"),
                group_item("gc", read_range("c", 0, 27)),
            ],
        );
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("b00"));
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("c00"));
        view.anchor = view.anchor_at(0);

        assert!(view.page_children(1));
        let middle = rendered(&view.row_lines(2, 80));
        assert!(middle.contains("page 2/3"), "{middle}");
        assert!(middle.contains("file-b10.rs"), "{middle}");
        let last = rendered(&view.row_lines(4, 80));
        assert!(last.contains("page 1/3"), "{last}");
        assert!(last.contains("file-c00.rs"), "{last}");

        // With the anchor on the last row, paging falls back to the last
        // expanded group overall (here still the middle row's group is
        // the only other candidate after row 2 is collapsed).
        view.expanded_groups
            .remove(&TranscriptItemId::from_encoded("c00"));
        view.anchor = view.anchor_at(4);
        assert!(view.page_children(1));
        let middle = rendered(&view.row_lines(2, 80));
        assert!(middle.contains("page 3/3"), "{middle}");
    }

    #[test]
    fn opening_a_second_ordinary_group_collapses_the_first_but_not_diffs() {
        let key = session("ses_a");
        let mut children = read_range("a", 0, 3);
        children.push(failed_bash("f1"));
        for id in ["e1", "e2"] {
            let mut entry = child(id, &format!("Edit {id}.rs"), ItemStatus::Completed);
            entry.name = "edit".to_owned();
            children.push(entry);
        }
        children.push(failed_bash("f2"));
        children.extend(read_range("b", 0, 3));
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let open = |view: &mut TranscriptView, id: &str| {
            assert!(view.toggle_hit(super::Hit::Group(TranscriptItemId::from_encoded(id))));
        };
        let expanded = |view: &TranscriptView| -> Vec<String> {
            view.expanded_groups
                .iter()
                .map(|id| id.to_string())
                .collect()
        };

        open(&mut view, "a00");
        assert_eq!(expanded(&view), ["a00"]);
        // Opening the diff group collapses nothing.
        open(&mut view, "e1");
        assert_eq!(expanded(&view), ["a00", "e1"]);
        // Opening a second ordinary group collapses the first ordinary
        // group but leaves the diff group expanded.
        open(&mut view, "b00");
        assert_eq!(expanded(&view), ["b00", "e1"]);
        let text = rendered(&view.row_lines(0, 80));
        assert!(text.contains("Edit(e1.rs)"), "{text}");
        assert!(text.contains("file-b00.rs"), "{text}");
        assert!(!text.contains("file-a00.rs"), "{text}");
    }

    #[test]
    fn keys_move_from_the_expanded_segments_displayed_page() {
        // 25 reads, a failure, then 25 reads with the Running call last:
        // the row-level default would be the final page, but the expanded
        // first segment displays page 1 and keys move from there.
        let build = || {
            let key = session("ses_a");
            let mut children = read_range("c", 0, 25);
            children.push(failed_bash("c25"));
            let mut second = read_range("c", 26, 25);
            second[24].status = ItemStatus::Running;
            children.extend(second);
            let full = conversation_items(key, vec![group_item("g", children)]);
            let mut view = TranscriptView::new();
            view.apply(Some(&full), false, &[]);
            view.expanded_groups
                .insert(TranscriptItemId::from_encoded("c00"));
            view
        };

        let mut view = build();
        let first = rendered(&view.row_lines(0, 80));
        assert!(
            first.contains("showing 10 of 25 nested calls · page 1/3"),
            "{first}"
        );
        assert!(view.page_children(1));
        let second = rendered(&view.row_lines(0, 80));
        assert!(second.contains("page 2/3"), "{second}");
        assert!(second.contains("file-c10.rs"), "{second}");

        let mut backwards = build();
        assert!(backwards.page_children(-1));
        let wrapped = rendered(&backwards.row_lines(0, 80));
        assert!(wrapped.contains("page 3/3"), "{wrapped}");
        assert!(wrapped.contains("file-c20.rs"), "{wrapped}");
    }

    #[test]
    fn stale_page_for_a_shrunk_group_is_clamped() {
        let mut view = expanded_reads_view(27, None);
        let group_id = TranscriptItemId::from_encoded("c00");
        view.child_pages.insert(group_id.clone(), 99);
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("showing 7 of 27 nested calls · page 3/3"),
            "{text}"
        );
        assert!(text.contains("file-20"), "{text}");
        assert!(!text.contains("file-00"), "{text}");

        // Paging also starts from the clamped displayed page.
        assert!(view.page_children(1));
        assert_eq!(view.child_pages.get(&group_id), Some(&0));
        let first = rendered(&view.row_lines(0, 80));
        assert!(first.contains("page 1/3"), "{first}");
    }

    #[test]
    fn paging_skips_single_page_groups_to_reach_a_multipage_diff_group() {
        let key = session("ses_a");
        let mut children = read_range("a", 0, 3);
        children.push(failed_bash("f1"));
        for index in 0..15 {
            let mut entry = child(
                &format!("e{index:02}"),
                &format!("Edit e{index:02}.rs"),
                ItemStatus::Completed,
            );
            entry.name = "edit".to_owned();
            children.push(entry);
        }
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("a00"));
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("e00"));

        assert!(view.page_children(1));
        assert_eq!(
            view.child_pages.get(&TranscriptItemId::from_encoded("e00")),
            Some(&1)
        );
        let text = rendered(&view.row_lines(0, 80));
        assert!(
            text.contains("showing 5 of 15 nested calls · page 2/2"),
            "{text}"
        );
        assert!(text.contains("Edit(e10.rs)"), "{text}");
        assert!(text.contains("file-a00.rs"), "{text}");
    }

    #[test]
    fn opening_a_group_sweeps_stale_expanded_ids_on_both_paths() {
        let key = session("ses_a");
        let mut children = read_range("a", 0, 3);
        children.push(failed_bash("f1"));
        for id in ["e1", "e2"] {
            let mut entry = child(id, &format!("Edit {id}.rs"), ItemStatus::Completed);
            entry.name = "edit".to_owned();
            children.push(entry);
        }
        let full = conversation_items(key, vec![group_item("g", children)]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let expanded = |view: &TranscriptView| -> Vec<String> {
            view.expanded_groups
                .iter()
                .map(|id| id.to_string())
                .collect()
        };

        // Diff path: opening the diff group sweeps the stale id while
        // collapsing nothing current.
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("ghost"));
        assert!(view.toggle_hit(super::Hit::Group(TranscriptItemId::from_encoded("e1"))));
        assert_eq!(expanded(&view), ["e1"]);

        // Ordinary path: opening the ordinary group also sweeps stale
        // ids and keeps the expanded diff group.
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("ghost2"));
        assert!(view.toggle_hit(super::Hit::Group(TranscriptItemId::from_encoded("a00"))));
        assert_eq!(expanded(&view), ["a00", "e1"]);
    }

    #[test]
    fn nested_execute_fixture_pages_its_hundred_reads() {
        let fixture = crate::test_support::Fixture::all()
            .into_iter()
            .find(|fixture| fixture.id() == "nested-execute-late-failure")
            .expect("fixture");
        let conversation = fixture.conversation();
        let mut view = TranscriptView::new();
        view.apply(Some(&conversation), false, &[]);
        view.expanded_groups
            .insert(TranscriptItemId::from_encoded("fixture-00000-c000"));
        let text = rendered(&view.row_lines(0, 120));
        assert!(
            text.contains("showing 10 of 100 nested calls · page 1/10 · [/] page"),
            "{text}"
        );
        // The failed call is not part of the folded read group; it paints
        // as a standalone row after the group on every page.
        assert!(text.contains("late failure"), "{text}");
    }

    #[test]
    fn inline_diff_uses_full_width_add_remove_backgrounds() {
        let add = margarita_ui::diff_view::DiffRow {
            kind: DiffLineKind::Add,
            text: "added",
            old_line: None,
            new_line: Some(1),
            word_ranges: &[],
        };
        let lines = margarita_ui::diff_view::paint(&add, 1, 20);
        assert!(lines[0].spans.iter().all(|span| span.style.bg
            == Some(margarita_ui::theme::DIFF_ADDED_BG)
            || span
                .content
                .chars()
                .all(|c| c == ' ' && span.style.bg == Some(margarita_ui::theme::DIFF_ADDED_BG))));
        let remove = margarita_ui::diff_view::DiffRow {
            kind: DiffLineKind::Remove,
            text: "gone",
            old_line: Some(1),
            new_line: None,
            word_ranges: &[],
        };
        let lines = margarita_ui::diff_view::paint(&remove, 1, 20);
        assert_eq!(
            lines[0].spans.first().expect("mark span").style.bg,
            Some(margarita_ui::theme::DIFF_REMOVED_BG)
        );
        let context = margarita_ui::diff_view::DiffRow {
            kind: DiffLineKind::Context,
            text: "same",
            old_line: Some(1),
            new_line: Some(1),
            word_ranges: &[],
        };
        let lines = margarita_ui::diff_view::paint(&context, 1, 20);
        assert!(lines[0]
            .spans
            .iter()
            .all(|span| span.style.bg.is_none()
                || span.style.bg == Some(ratatui::style::Color::Reset)));
    }

    #[test]
    fn interrupted_marker_paints_with_result_gutter_in_compact() {
        let key = session("ses_a");
        let mut marker = item("m0", "");
        {
            let m = Arc::get_mut(&mut marker).expect("fresh item");
            m.kind = ItemKind::Marker;
            m.heading = "Interrupted".to_owned();
            m.status = ItemStatus::Marker;
            m.marker = Some(projection::MarkerKind::Interrupted);
        }
        let full = conversation_items(key, vec![item("a0", "working"), marker]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let mut found = false;
        for row in 0..view.state.ids().len() {
            let text = rendered(&view.row_lines(row, 80));
            if text.contains("Interrupted") {
                assert!(text.contains("  ⎿  Interrupted"), "{text}");
                found = true;
            }
        }
        assert!(found, "the marker row reaches Compact");
    }
    #[test]
    fn clip_never_splits_grapheme_clusters() {
        let family = "👨‍👩‍👧‍👦";
        let clipped = super::clip(&format!("ab{family}cd"), 4);
        assert!(super::display_width(&clipped) <= 4, "{clipped:?}");
        // The 2-cell cluster cannot fit after "ab" in a 4-cell budget
        // that reserves one cell for the ellipsis, so it drops whole
        // and the ellipsis survives: never a split cluster, never a
        // vacuous pass from clipping everything away.
        assert_eq!(clipped, "ab\u{2026}", "whole cluster dropped: {clipped:?}");
        let combined = "e\u{301}clair";
        let clipped = super::clip(combined, 3);
        assert_eq!(clipped, "e\u{301}c…", "{clipped:?}");
        assert_eq!(super::display_width(&clipped), 3);
    }

    #[test]
    fn clip_expands_tabs_to_next_multiple_of_four() {
        assert_eq!(super::clip("a\tb", 12), "a   b");
        assert_eq!(super::clip("abcd\tb", 12), "abcd    b");
        assert_eq!(super::clip("\tb", 12), "    b");
    }

    #[test]
    fn sanitize_normalizes_crlf_and_lone_cr() {
        assert_eq!(super::sanitize("one\r\ntwo\r\nthree"), "one\ntwo\nthree");
        assert_eq!(super::sanitize("one\rtwo"), "one\ntwo");
        assert_eq!(super::sanitize("trailing\r\n"), "trailing\n");
        assert!(
            !super::sanitize("a\r\nb").contains('\u{240d}'),
            "no control-picture glyph for carriage returns"
        );
    }

    #[test]
    fn sanitize_consumes_whole_ansi_sequences() {
        assert_eq!(super::sanitize("a\u{1b}[38;5;196mb\u{1b}[0mc"), "a␛b␛c");
        assert_eq!(super::sanitize("x\u{1b}]8;;http://e\u{7}y"), "x␛y");
        assert_eq!(super::sanitize("x\u{1b}(By"), "x␛y");
        assert_eq!(super::sanitize("plain"), "plain");
    }

    #[test]
    fn wrap_breaks_at_word_boundaries_for_every_marker() {
        let text = "alpha beta gamma delta epsilon";
        for marker in [Some("> "), Some("● "), Some("  "), None] {
            let lines = super::wrap_text(text, &[], 14, marker);
            let joined: Vec<String> = lines.iter().map(line_text).collect();
            for line in &joined {
                assert!(
                    super::display_width(line.trim_end()) <= 14,
                    "marker {marker:?} line fits: {line:?} in {joined:?}"
                );
            }
            // No word is split across lines.
            for word in ["alpha", "beta", "gamma", "delta", "epsilon"] {
                assert!(
                    joined.iter().any(|line| line.contains(word)),
                    "word {word} whole under marker {marker:?}: {joined:?}"
                );
            }
        }
    }

    #[test]
    fn wrap_composes_nested_styles() {
        let text = "plain bolditalic tail";
        let bold = ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::BOLD);
        let italic = ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::ITALIC);
        let styles = vec![(6..16, bold), (10..16, italic)];
        let lines = super::wrap_text(text, &styles, 40, None);
        let span = lines[0]
            .spans
            .iter()
            .find(|span| span.content.contains("italic"))
            .expect("italic span");
        assert!(span
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD));
        assert!(span
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::ITALIC));
    }

    #[test]
    fn blockquote_and_list_continuations_keep_their_prefix() {
        let rendered_md = super::markdown::render(
            "> quoted alpha beta gamma delta epsilon zeta\n\n- first item alpha beta gamma delta epsilon",
            20,
        );
        let lines = super::wrap_text(&rendered_md.text, &rendered_md.styles, 20, Some("● "));
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        let quote_lines: Vec<&String> = texts.iter().filter(|line| line.contains("│")).collect();
        assert!(
            quote_lines.len() >= 2,
            "blockquote wraps to more than one line: {texts:?}"
        );
        assert!(
            texts
                .iter()
                .filter(|line| line.contains("gamma")
                    || line.contains("delta")
                    || line.contains("epsilon"))
                .any(|line| line.contains("│")),
            "wrapped quote continuation keeps the gutter: {texts:?}"
        );
    }

    #[test]
    fn focused_hint_is_omitted_when_it_cannot_fit() {
        let key = session("ses_focus_hint");
        let calls: Vec<ToolChild> = (0..6)
            .map(|index| {
                child(
                    &format!("c{index}"),
                    "Shell verylongcommand",
                    ItemStatus::Completed,
                )
            })
            .collect();
        let group = group_item("ghint", calls);
        let full = conversation_items(key, vec![group]);
        let mut view = TranscriptView::new();
        view.apply(Some(&full), false, &[]);
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).expect("terminal");
        terminal
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw wide");
        // The group summary is the first hit line under the blank separator.
        assert!(view.toggle_at(1), "summary line toggles focus");
        let mut narrow = Terminal::new(TestBackend::new(18, 8)).expect("narrow terminal");
        narrow
            .draw(|frame| view.render(frame, frame.area()))
            .expect("draw narrow");
        let buffer = narrow.backend().buffer();
        let rows: Vec<String> = (0..8)
            .map(|row| {
                (0..18)
                    .filter_map(|column| buffer.cell((column, row)))
                    .map(|cell| cell.symbol().to_owned())
                    .collect::<String>()
            })
            .collect();
        assert!(
            rows.iter().all(|row| !row.contains("Enter")),
            "hint omitted at narrow width: {rows:?}"
        );
        assert!(
            rows.iter()
                .all(|row| super::display_width(row.trim_end()) <= 18),
            "rows fit the narrow width: {rows:?}"
        );
    }
}
