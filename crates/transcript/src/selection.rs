//! Focus, disclosure and paging of the transcript's rows and child pages.

use std::collections::BTreeSet;

use super::layout::line_index_at;
use super::Anchor;
use super::FocusStep;
use super::FocusTarget;
use super::Hit;
use super::TranscriptView;
use super::CHILD_PAGE_SIZE;
use crate::blocks;
use presentation::PresentationKind;
use projection::TranscriptItemId;

impl TranscriptView {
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
    pub(super) fn collapsible(&mut self, width: u16) -> Vec<FocusTarget> {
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

    pub(super) fn toggle_hit(&mut self, hit: Hit) -> bool {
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
    pub(super) fn toggle_group(&mut self, id: TranscriptItemId) {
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
    pub(super) fn paging_target(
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

    pub(super) fn focused_index(&self) -> Option<usize> {
        self.anchor
            .as_ref()
            .and_then(|anchor| self.row_index(&anchor.id))
            .or_else(|| self.state.ids().len().checked_sub(1))
    }
}

/// Opens a closed disclosure or closes an open one.
pub(super) fn toggle(set: &mut BTreeSet<TranscriptItemId>, id: TranscriptItemId) {
    if !set.remove(&id) {
        set.insert(id);
    }
}
