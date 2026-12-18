//! Search over the transcript's semantic rows.

use super::Anchor;
use super::TranscriptView;

/// Which way a transcript search steps from the current match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Backward,
    Forward,
}

impl TranscriptView {
    /// Positions the viewport at the next matching semantic row, wrapping once.
    pub fn find_next(&mut self, query: &str, reverse: Direction) -> bool {
        let reverse = reverse == Direction::Backward;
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
}
