//! Scroll position, the reading anchor and follow-the-tail state.

use super::layout::line_index_at;
use super::Anchor;
#[cfg(feature = "test-support")]
use super::ScrollPosition;
use super::TranscriptView;
use presentation::PresentationId;
use projection::TranscriptItemId;
use projection::TranscriptRows;

impl TranscriptView {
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

    /// Whether the reading position is the first line of the first row.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn reading_first_line(&mut self, width: u16) -> bool {
        let Some(anchor) = self.anchor.clone() else {
            return false;
        };
        let lines = self.row_lines(0, width);
        self.row_index(&anchor.id) == Some(0) && line_index_at(&lines, anchor.byte_offset) == 0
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
    pub(super) fn fits_below(
        &mut self,
        row_index: usize,
        line_index: usize,
        width: u16,
        height: u16,
    ) -> bool {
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

    /// Returns to following the newest visible transcript content.
    pub fn jump_to_tail(&mut self) {
        self.set_follow_tail(true);
        self.anchor = None;
    }

    /// Whether the viewport currently follows the transcript tail.
    #[cfg(test)]
    #[must_use]
    pub const fn follows_tail(&self) -> bool {
        self.follow_tail
    }

    /// Largest laid-out line count of any single presentation row.
    /// Row budgets bound one row's layout, not the transcript total:
    /// ten thousand short messages legitimately lay out ten thousand
    /// two-line rows, while a 400-line diff painting unbounded would
    /// put hundreds of lines into one row.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn largest_row_line_count(&mut self, width: u16) -> usize {
        self.row_line_counts(width).into_iter().max().unwrap_or(0)
    }

    /// Laid-out line count of every presentation row, in row order.
    /// A non-ignored complexity guard can assert over the whole vector:
    /// every row resolved its source item (a missed lookup lays out as
    /// zero lines) without paying for a buffer tall enough to paint
    /// the full history.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn row_line_counts(&mut self, width: u16) -> Vec<usize> {
        (0..self.state.ids().len())
            .map(|index| self.row_lines(index, width).len())
            .collect()
    }

    /// Moves between following the tail and reading history. Leaving the tail
    /// records how many messages existed at that moment, so the pill counts
    /// what arrives after the reader left, whether or not a frame was drawn in
    /// between. Returning to the tail clears the baseline.
    pub(super) fn set_follow_tail(&mut self, follow: bool) {
        if follow {
            self.messages_when_left = None;
        } else if self.follow_tail {
            self.messages_when_left = Some(self.message_count());
        }
        self.follow_tail = follow;
    }

    pub(super) fn anchor_at(&self, index: usize) -> Option<Anchor> {
        let id = self.state.ids().get(index)?.clone();
        Some(Anchor {
            id,
            source: self.state.canonical_for_row(index),
            byte_offset: 0,
        })
    }

    /// Nearest surviving row in canonical order, preferring older content.
    pub(super) fn nearest_row(
        &self,
        source: &TranscriptItemId,
        items: &TranscriptRows,
    ) -> Option<usize> {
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

    pub(super) fn restore_anchor(&mut self, mut anchor: Anchor, old_items: &TranscriptRows) {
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
    pub(super) fn current_anchor(&mut self, width: u16, height: u16) -> Option<Anchor> {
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

    pub(super) fn row_index(&self, id: &PresentationId) -> Option<usize> {
        self.state
            .ids()
            .iter()
            .position(|candidate| candidate == id)
    }
}
