//! Bounded least-recently-used cache of laid-out transcript rows.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Arc;

use presentation::PresentationId;
use projection::TranscriptItemId;

use super::LayoutLine;

// Keep idle and animation redraws from wrapping the same visible rows again.
pub(super) const LAYOUT_CACHE_ROWS: usize = 128;
/// Total laid-out span bytes the layout cache may hold. Rows past the
/// old per-row gate are cached too, up to this total, so a long
/// finished reply is not re-sanitized and re-wrapped on every repaint.
const MAX_LAYOUT_CACHE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct LayoutCacheKey {
    pub(super) id: PresentationId,
    pub(super) revision: u64,
    pub(super) width: u16,
    pub(super) detailed: bool,
    pub(super) child_pages: Vec<(TranscriptItemId, Option<usize>)>,
    pub(super) shell_size: Option<u64>,
    pub(super) background_hint: bool,
    /// Whether the row's last run of calls is the one being worked on.
    pub(super) working: bool,
    pub(super) reduced_motion: bool,
    /// Running shell calls whose tail is due (seen for the hint threshold).
    /// The tail's lines exist only once it is due, so the key carries that.
    pub(super) tails_due: Vec<TranscriptItemId>,
}

/// A least-recently-used cache of laid-out rows. `map` holds each entry with
/// the tick of its last use; `recency` indexes the same keys by tick, so a hit
/// re-keys its entry and eviction pops the oldest tick, both in O(log n)
/// instead of a scan over every entry.
#[derive(Debug, Default)]
pub(super) struct LayoutCache {
    pub(super) map: HashMap<LayoutCacheKey, (Arc<[LayoutLine]>, u64)>,
    pub(super) recency: BTreeMap<u64, LayoutCacheKey>,
    tick: u64,
    pub(super) bytes: usize,
    /// Lookups that found a laid-out row, for the cache-hit tests.
    #[cfg(test)]
    pub(super) hits: usize,
}

fn layout_lines_bytes(lines: &[LayoutLine]) -> usize {
    lines
        .iter()
        .flat_map(|line| &line.spans)
        .map(|span| span.content.len())
        .sum()
}

impl LayoutCache {
    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.recency.clear();
        self.tick = 0;
        self.bytes = 0;
    }

    pub(super) fn get(&mut self, key: &LayoutCacheKey) -> Option<Arc<[LayoutLine]>> {
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        let (lines, last_used) = self.map.get_mut(key)?;
        let previous = std::mem::replace(last_used, tick);
        let lines = Arc::clone(lines);
        #[cfg(test)]
        {
            self.hits += 1;
        }
        if let Some(moved) = self.recency.remove(&previous) {
            self.recency.insert(tick, moved);
        }
        Some(lines)
    }

    pub(super) fn insert(&mut self, key: LayoutCacheKey, lines: Arc<[LayoutLine]>) {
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
