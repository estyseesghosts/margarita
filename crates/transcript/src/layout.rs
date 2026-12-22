//! Row layout: the tail and anchored frames' row lines, streamed Markdown splits, and live-text wrapping.

use std::sync::Arc;

use crate::cache::LayoutCacheKey;
use crate::text::display_width;
use crate::text::display_width_at;
use crate::text::grapheme_width;
use crate::text::sanitize;

use super::view_model::background_notice;
use super::view_model::is_noisy_detailed_row;
use super::Anchor;
use super::FramePlan;
use super::Hit;
use super::LayoutLine;
use super::LiveCache;
use super::NoticeOutcome;
use super::StreamPrefix;
use super::TranscriptView;
use super::BACKGROUND_HINT_AFTER;
use crate::blocks;
use crate::markdown;
use presentation::PresentationKind;
use presentation::PresentationRow;
use projection::ItemKind;
use projection::ItemStatus;
use projection::ToolCategory;
use projection::TranscriptItem;
use projection::TranscriptItemId;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use runtime::LiveBlockKind;
use runtime::LiveState;
use unicode_segmentation::UnicodeSegmentation;

impl TranscriptView {
    pub(super) fn header_available(&self) -> bool {
        !self.older_available && !self.header.is_empty()
    }

    /// The live lines for the current state at `width`, building at
    /// most the last `wanted` of them. The result is cached by Arc
    /// identity: a repaint that finds the same state (a spinner tick,
    /// a resize that grows the viewport past a complete entry) reuses
    /// the cached lines instead of re-sanitizing and re-wrapping.
    pub(super) fn live_lines_for(&mut self, width: u16, wanted: usize) -> Arc<[Line<'static>]> {
        let Some(state) = self.live.clone() else {
            self.live_cache = None;
            return Arc::from(Vec::<Line<'static>>::new());
        };
        if let Some(cache) = &self.live_cache {
            if Arc::ptr_eq(&cache.state, &state)
                && cache.detailed == self.detailed
                && cache.width == width
                && (cache.complete || wanted <= cache.lines.len())
            {
                return Arc::clone(&cache.lines);
            }
        }
        let lines = live_lines(&state, self.detailed, usize::from(width), wanted);
        let complete = lines.len() < wanted;
        let cached: Arc<[Line<'static>]> = Arc::from(lines);
        self.live_cache = Some(LiveCache {
            state,
            detailed: self.detailed,
            width,
            complete,
            lines: Arc::clone(&cached),
        });
        cached
    }

    /// Whether the agent is still at work on the calls of row `index`: its
    /// turn runs, nothing follows the row, and no answer is being written.
    /// Thinking does not count as following.
    fn working_on(&self, index: usize) -> bool {
        let running = self
            .activity
            .as_ref()
            .is_some_and(|facts| facts.phase == margarita_ui::throbber::Phase::Running);
        let answering = self.live.as_ref().is_some_and(|live| {
            live.blocks.iter().any(|block| {
                block.kind == LiveBlockKind::Text(harness_api::TextKind::Answer)
                    && live_has_text(&block.text)
            })
        });
        running && !answering && index + 1 == self.state.ids().len()
    }

    /// The currently cached live lines, for tests asserting that an
    /// unchanged live state reuses the cache instead of rebuilding.
    #[cfg(test)]
    pub(super) fn live_cache_lines(&self) -> Option<Arc<[Line<'static>]>> {
        self.live_cache
            .as_ref()
            .map(|cache| Arc::clone(&cache.lines))
    }

    /// Decides the tail view: the header, the canonical rows that fit, the live
    /// surface, and the row of the activity line.
    pub(super) fn layout_tail(&mut self, area: Rect) -> FramePlan {
        let mut plan = FramePlan::default();
        let mut visible = Vec::new();
        // The reference view adds one row of space above the indicator. Reserve
        // both rows before selecting visible rows so the live turn cannot push
        // its own latest output off the viewport.
        // Waiting prompts take at most a quarter of the view, and none of a
        // view too short to spare the rows.
        let queued_take = if area.height >= 7 {
            self.queued.len().min(usize::from(area.height / 4))
        } else {
            0
        };
        let activity_rows =
            2 * usize::from(self.activity.is_some()) + queued_take + usize::from(queued_take > 0);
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
                plan.header.push((y, line));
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
                let painted = self.plan_row(y, row_index, line);
                plan.rows.push(painted);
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
                plan.live.push((y, line.clone()));
                y = y.saturating_add(1);
            }
        }
        if queued_take > 0 {
            y = y.saturating_add(1);
            let bottom = area.y.saturating_add(area.height);
            for line in self.queued.iter().take(queued_take) {
                if y >= bottom {
                    break;
                }
                plan.queued.push((y, line.clone()));
                y = y.saturating_add(1);
            }
        }
        if self.activity.is_some() {
            // marginTop={1} in throbber-view.tsx: one blank row separates the
            // indicator from the turn's last output.
            let bottom = area.y.saturating_add(area.height);
            y = y.saturating_add(1);
            if y < bottom {
                plan.activity_y = Some(y);
            }
        }
        plan
    }

    /// Decides the reading view, from the anchor down. Without an anchor it
    /// falls back to the tail.
    pub(super) fn layout_anchor(&mut self, area: Rect) -> FramePlan {
        let Some(anchor) = self.current_anchor(area.width, area.height) else {
            self.set_follow_tail(true);
            return self.layout_tail(area);
        };
        let mut plan = FramePlan::default();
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
                plan.header.push((y, line));
                y = y.saturating_add(1);
            }
        }

        while y < area.y.saturating_add(area.height) {
            if let Some(line) = lines.get(line_index) {
                let painted = self.plan_row(y, row_index, line);
                plan.rows.push(painted);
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
            plan.sticky = self.plan_sticky(area, prompt);
        }
        plan
    }

    /// The newest user prompt the reader has scrolled past, if any. Only the
    /// reading position pins it: a followed tail lets the prompt scroll away.
    pub(super) fn sticky_prompt(
        &mut self,
        anchor: &Anchor,
        top_row: usize,
        top_line: usize,
    ) -> Option<usize> {
        let key = (
            anchor.id.clone(),
            anchor.byte_offset,
            top_row,
            top_line,
            self.snapshot_rev,
        );
        if let Some((cached_key, value)) = self.sticky_cache.as_ref() {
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
        self.sticky_cache = Some((key, value));
        value
    }

    pub(super) fn row_lines(&mut self, row_index: usize, width: u16) -> Arc<[LayoutLine]> {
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
            working: self.working_on(row_index),
            running_seen: &self.running_seen,
        };
        // Local disclosures change the layout without changing the row's
        // content revision, so those layouts are never cached. Running rows
        // are cacheable: the pulsing dot and the shell elapsed label are
        // placeholders that paint fills from the clock, so the cached lines
        // never hold a time.
        let cacheable = !row
            .first_source()
            .is_some_and(|source| self.state.is_expanded(source))
            && !blocks::locally_expanded(row, &context);
        // The complete cache key covers every Context input that can change
        // the layout. It is built only on the cacheable path so a hit stays
        // cheap; the lookup still runs before any content work (including
        // sanitize). One Context serves every segment on the row, so the
        // key carries each painted segment's page, in segment order.
        let cache_key = cacheable.then(|| {
            let child_pages: Vec<(TranscriptItemId, Option<usize>)> = row
                .nodes(context.mode == blocks::Mode::Detailed)
                .into_iter()
                .filter_map(|node| match node {
                    presentation::RowNode::Group(range) => Some(range),
                    _ => None,
                })
                .map(|range| {
                    let group_id = row.children[range.start].id.clone();
                    let page = self.child_pages.get(&group_id).copied();
                    (group_id, page)
                })
                .collect();
            // A running shell's tail appears once its first-seen instant is
            // old enough: that flips with time, not with the revision.
            let tails_due = row
                .children
                .iter()
                .filter(|child| {
                    child.status == ItemStatus::Running
                        && ToolCategory::from(child.kind) == ToolCategory::Shell
                        && self
                            .running_seen
                            .get(&child.id)
                            .is_some_and(|seen| seen.elapsed() >= BACKGROUND_HINT_AFTER)
                })
                .map(|child| child.id.clone())
                .collect();
            LayoutCacheKey {
                id: row.id.clone(),
                revision: row.content_rev,
                width,
                detailed: self.detailed,
                child_pages,
                shell_size,
                background_hint: context.background_hint,
                working: context.working,
                reduced_motion: self.reduced_motion,
                tails_due,
            }
        });
        if let Some(cache_key) = &cache_key {
            if let Some(lines) = self.layout_cache.get(cache_key) {
                return lines;
            }
        }
        let mut prefix_update: Option<StreamPrefix> = None;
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
                    if expanded {
                        crate::blocks::Expansion::Expanded
                    } else {
                        crate::blocks::Expansion::Collapsed
                    },
                );
                (lines, 0)
            }
            PresentationKind::Routine | PresentationKind::Activity if !row.children.is_empty() => {
                (blocks::routine(row, &context), 0)
            }
            _ => {
                let item = (row.kind == PresentationKind::Content)
                    .then(|| self.source_item(row))
                    .flatten();
                self.content_lines(row, item, context.width, &mut prefix_update)
            }
        };
        if let Some(update) = prefix_update {
            self.stream_prefix = Some(update);
        }
        let lines = Arc::from(lines);
        // The cache itself enforces the total byte bound; a long row is
        // cached on repaint instead of being re-laid out every frame.
        if let Some(cache_key) = cache_key {
            self.layout_cache.insert(cache_key, Arc::clone(&lines));
        }
        lines
    }

    /// Finds the stable split point: just after the last blank-line
    /// separator outside fenced code blocks, backing off when the line
    /// after the split is indented (a list continuation). Returns None
    /// when no candidate reaches `min_bytes`.
    pub(super) fn stream_split(source: &str, min_bytes: usize) -> Option<usize> {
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
    pub(super) fn stream_split_fallback(source: &str, min_bytes: usize) -> Option<usize> {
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

    pub(super) fn stream_hash(bytes: &[u8]) -> u64 {
        use std::hash::Hash;
        use std::hash::Hasher;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        hasher.finish()
    }

    /// Prose and notices: one blank row, then the reference marker gutter
    /// (`> ` for the user, `● ` for the assistant).
    pub(super) fn content_lines(
        &self,
        row: &PresentationRow,
        item: Option<&TranscriptItem>,
        width_cells: usize,
        prefix_out: &mut Option<StreamPrefix>,
    ) -> (Vec<LayoutLine>, usize) {
        let mut lines = vec![LayoutLine {
            spans: vec![Span::raw(String::new())],
            start: 0,
            hit: None,
            live: None,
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
                            let cache = self.stream_prefix.as_ref();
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
                                        live: None,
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
                                *prefix_out = Some(StreamPrefix {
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
                                *prefix_out = Some(StreamPrefix {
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
                                live: None,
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
                        Some("❯ "),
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
                    live: None,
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
                let heading = "Thought";
                lines.extend(wrap_text(
                    heading,
                    &[(0..heading.len(), style)],
                    width_cells,
                    None,
                ));
                let budget = if self.detailed { 80 } else { 12 };
                let body = sanitize(&item.body);
                let rows: Vec<&str> = body.trim_end().lines().collect();
                // Each row is wrapped alone, so its offsets are moved past
                // the text before it.
                let mut base = heading.len() + 1;
                for row in rows.iter().take(budget) {
                    let text = format!("  {row}");
                    let mut wrapped =
                        wrap_text(&text, &[(0..text.len(), style)], width_cells, None);
                    for line in &mut wrapped {
                        line.start += base;
                    }
                    lines.extend(wrapped);
                    base += text.len() + 1;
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
        separate_starts(&mut lines);
        (lines, length + 1)
    }
}

/// Raises any line start that does not pass the one before it. Rows built
/// from several wrapped pieces restart at zero for each piece, and the reading
/// anchor is found by offset: with a shared one it can never leave that line.
fn separate_starts(lines: &mut [LayoutLine]) {
    let mut least = 0;
    for line in lines {
        line.start = line.start.max(least);
        least = line.start + 1;
    }
}

/// Very long user prompts show at most the first 2,500 and the last 2,500
/// characters with one DIM `… +N lines …` line between them, when the prompt
/// is longer than 10,000 characters (spec 01 §6.2). N counts the hidden
/// lines of the cut text. Copy reads painted cells, so a copy of a cut
/// prompt is cut too.
pub(super) fn cut_long_prompt(source: &str) -> (String, Vec<(std::ops::Range<usize>, Style)>) {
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
pub(super) fn byte_of_char(source: &str, index: usize) -> usize {
    source
        .char_indices()
        .nth(index)
        .map_or(source.len(), |(offset, _)| offset)
}

/// Continuation prefix for one logical line: the base gutter, plus any
/// blockquote markers and list hanging indent the line itself carries, so
/// wrapped sublines keep the quote gutter and align under the item text.
pub(super) fn logical_continuation(text: &str, start: usize, base: &str) -> (String, usize) {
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

pub(super) fn list_marker_width(rest: &str) -> usize {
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
pub(super) fn live_tail_slice(text: &str, max_lines: usize) -> &str {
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
pub(super) fn live_tail_bytes(text: &str, max_bytes: usize) -> &str {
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
pub(super) fn skip_partial_escape(text: &str, start: usize) -> usize {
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
pub(super) fn next_grapheme_boundary(text: &str, start: usize) -> usize {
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
pub(super) fn live_byte_budget(wanted: usize, width: usize) -> usize {
    wanted
        .saturating_mul(width)
        .saturating_mul(16)
        .saturating_add(1024)
}

/// Paints the last `wanted` visual lines of one streamed text source.
/// Only the tail fragment the viewport can show is sanitized and
/// wrapped; a single huge logical line is byte-capped the same way.
pub(super) fn live_text_lines(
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

pub(super) fn live_has_text(text: &str) -> bool {
    text.bytes()
        .any(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
}

/// The lines one streamed block contributes, at most `wanted` of them
/// counting from its tail. Reasoning keeps the committed heading style.
pub(super) fn live_block_lines(
    block: &runtime::LiveBlock,
    width: usize,
    wanted: usize,
) -> Vec<Line<'static>> {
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
            let heading = "Thought";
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
pub(super) fn live_command_lines(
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
pub(super) fn live_take_group(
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
///
/// Reasoning and half-written tool input are for the detailed view. The
/// compact one has the activity line and the live entry for that.
pub(super) fn live_lines(
    live: &LiveState,
    detailed: bool,
    width: usize,
    wanted: usize,
) -> Vec<Line<'static>> {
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
        if !detailed && block.kind != LiveBlockKind::Text(harness_api::TextKind::Answer) {
            continue;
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
pub(super) fn append_rendered_chunk(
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

pub(super) fn wrap_text(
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
            trim_line_end(&mut spans);
            let newline = grapheme == "\n";
            lines.push(LayoutLine {
                spans: std::mem::take(&mut spans),
                start: line_start,
                hit: None,
                live: None,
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
            let overflowed_space = grapheme.trim().is_empty();
            spans.push(Span::raw(cont.0.clone()));
            column = cont.1;
            if overflowed_space {
                // The space that forced the wrap separates words; it must
                // not become a leading space on the continuation line.
                continue;
            }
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
        live: None,
    });
    lines
}

pub(super) fn push_run(spans: &mut Vec<Span<'static>>, run: &mut String, style: Style) {
    if !run.is_empty() {
        spans.push(Span::styled(std::mem::take(run), style));
    }
}

/// Drops spaces left at a wrapped line's end so the separator between words
/// disappears at the break instead of trailing the line.
fn trim_line_end(spans: &mut Vec<Span<'static>>) {
    if spans
        .iter()
        .all(|span| span.content.chars().all(char::is_whitespace))
    {
        return;
    }
    while let Some(last) = spans.last_mut() {
        let trimmed = last.content.trim_end_matches(' ');
        if trimmed.len() == last.content.len() {
            break;
        }
        let empty = trimmed.is_empty();
        last.content = trimmed.to_owned().into();
        if !empty {
            break;
        }
        spans.pop();
    }
}

pub(super) fn line_index_at(lines: &[LayoutLine], byte_offset: usize) -> usize {
    lines
        .partition_point(|line| line.start <= byte_offset)
        .saturating_sub(1)
}
