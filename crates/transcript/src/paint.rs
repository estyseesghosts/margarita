//! Paints a planned frame: header, rows, live surface, activity line, sticky prompt and pill.

use std::borrow::Cow;

use crate::text::display_width;
use crate::text::fit_spans;
use std::time::Instant;

use super::FramePlan;
use super::LayoutLine;
use super::LiveSlot;
use super::PaintedLine;
use super::TranscriptView;
use super::ACCENT_LIGHT;
use crate::blocks;
use projection::ItemStatus;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::Frame;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

impl TranscriptView {
    /// Draws only rows needed for the current viewport. The frame is decided
    /// first, with every state write, and then painted from that plan.
    pub fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }

        let inner = Block::default().borders(Borders::NONE).inner(area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        self.line_hits.clear();

        let plan = if self.follow_tail {
            self.layout_tail(inner)
        } else {
            self.layout_anchor(inner)
        };
        let pill = self.plan_new_pill(inner);
        self.paint(frame, inner, &plan, pill.as_ref());
    }

    /// Decides how one transcript line is drawn at `y` and records its click
    /// target. The focus treatment goes to the first painted line of the
    /// focused target, so lines already recorded in this frame are checked.
    pub(super) fn plan_row(&mut self, y: u16, row_index: usize, line: &LayoutLine) -> PaintedLine {
        let focused = line.hit.is_some()
            && line.hit == self.focused
            && !self
                .line_hits
                .iter()
                .any(|(_, hit)| Some(hit) == line.hit.as_ref());
        if let Some(hit) = &line.hit {
            self.line_hits.push((y, hit.clone()));
        }
        PaintedLine {
            y,
            row_index,
            line: line.clone(),
            focused,
        }
    }

    /// The pinned prompt's first line over the top row, if it fits. A click on
    /// the pinned row must not open whatever it covers, so its hits are dropped.
    pub(super) fn plan_sticky(&mut self, area: Rect, row_index: usize) -> Option<PaintedLine> {
        if area.height < 2 {
            return None;
        }
        let lines = self.row_lines(row_index, area.width);
        let line = lines.get(1).cloned()?;
        self.line_hits.retain(|(y, _)| *y != area.y);
        Some(self.plan_row(area.y, row_index, &line))
    }

    /// Decides the `↓ N new` pill: its text and rectangle on the bottom row.
    /// While reading history, rows that arrived since leaving the tail are
    /// counted from the baseline set when the reader left.
    pub(super) fn plan_new_pill(&mut self, area: Rect) -> Option<(Rect, String)> {
        self.pill = None;
        if self.follow_tail {
            return None;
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
        self.pill = Some(pill);
        Some((pill, text))
    }

    /// Draws a planned frame. It reads state only: every write happened in the
    /// layout steps.
    pub(super) fn paint(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        plan: &FramePlan,
        pill: Option<&(Rect, String)>,
    ) {
        for (y, line) in &plan.header {
            frame.render_widget(line.clone(), Rect::new(area.x, *y, area.width, 1));
        }
        for row in &plan.rows {
            self.paint_row(frame, area, row);
        }
        for (y, line) in &plan.live {
            frame.render_widget(line.clone(), Rect::new(area.x, *y, area.width, 1));
        }
        for (y, line) in &plan.queued {
            frame.render_widget(line.clone(), Rect::new(area.x, *y, area.width, 1));
        }
        if let Some(y) = plan.activity_y {
            self.paint_activity(frame, area, y);
        }
        if let Some(sticky) = &plan.sticky {
            frame.render_widget(
                ratatui::widgets::Clear,
                Rect::new(area.x, area.y, area.width, 1),
            );
            self.paint_row(frame, area, sticky);
        }
        if let Some((rect, text)) = pill {
            frame.render_widget(ratatui::widgets::Clear, *rect);
            frame.render_widget(
                Line::from(text.clone()).style(
                    Style::default()
                        .fg(margarita_ui::theme::PILL_FG)
                        .bg(margarita_ui::theme::PILL_BG),
                ),
                *rect,
            );
        }
    }

    /// The spans a planned line paints, with its live slot filled from the
    /// clock and the first-seen instants. A line without a slot borrows its
    /// layout spans unchanged.
    pub(super) fn painted_spans<'a>(&self, line: &'a LayoutLine) -> Cow<'a, [Span<'static>]> {
        let Some(slot) = &line.live else {
            return Cow::Borrowed(&line.spans);
        };
        let mut spans = line.spans.clone();
        match slot {
            LiveSlot::Dot(status) => {
                if let Some(dot) = spans.first_mut() {
                    let color = dot_color(
                        *status,
                        if self.reduced_motion {
                            crate::paint::DotPulse::Steady
                        } else {
                            crate::paint::DotPulse::Pulsing
                        },
                        margarita_ui::throbber::now_ms(),
                    );
                    dot.style = dot.style.fg(color);
                }
            }
            LiveSlot::Elapsed(id) => {
                if let Some(elapsed) = spans.last_mut() {
                    let seen = self.running_seen.get(id).copied();
                    elapsed.content = elapsed_label(seen).into();
                }
            }
        }
        Cow::Owned(spans)
    }

    /// Paints one planned transcript line at its row.
    pub(super) fn paint_row(&self, frame: &mut Frame<'_>, area: Rect, painted: &PaintedLine) {
        const HINT: &str = "  (Enter)";
        let Some(row) = self.state.row(painted.row_index) else {
            return;
        };
        let (y, line, focused) = (painted.y, &painted.line, painted.focused);
        let painted_spans = self.painted_spans(line);
        // The selected item's first painted line takes the reference focus
        // treatment: accent text, a marker in the focus slot and an (Enter)
        // hint. The hint is appended only when the whole line plus hint
        // fits the row; otherwise the title is truncated cumulatively to
        // the row width and the hint is omitted.
        let width_limit = usize::from(area.width);
        let rect = Rect::new(area.x, y, area.width, 1);
        if focused {
            let accent = Style::default().fg(margarita_ui::theme::accent());
            let mut spans: Vec<Span<'static>> = painted_spans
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
        let blank = painted_spans
            .iter()
            .all(|span| span.content.trim().is_empty());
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
        for span in painted_spans.iter() {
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

    /// The activity row at `y`: the spinner glyph, its label and its meta.
    pub(super) fn paint_activity(&self, frame: &mut Frame<'_>, area: Rect, y: u16) {
        let Some(facts) = &self.activity else {
            return;
        };
        let now_ms = margarita_ui::throbber::now_ms();
        let resolved = margarita_ui::throbber::describe(facts, now_ms, usize::from(area.width));
        let mut spans = Vec::new();
        // The reference paints a static row dim and an animated row
        // with the accent shimmer. Both keep the same glyph and text.
        // A server error or compaction owns the row: one solid tone replaces
        // the accent shimmer, and the stall fade does not apply to it.
        let glyph_color = if let Some(solid) = facts.tone.solid() {
            solid
        } else if resolved.animated {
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
                let color = if let Some(solid) = facts.tone.solid() {
                    solid
                } else if resolved.animated {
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

    /// Whether a click at this cell hit the `↓ N new` pill.
    #[must_use]
    pub fn pill_at(&self, column: u16, row: u16) -> bool {
        self.pill.is_some_and(|pill| {
            row == pill.y && column >= pill.x && column < pill.x.saturating_add(pill.width)
        })
    }
}

pub(super) fn blend(from: Color, to: Color, weight: u64) -> Color {
    pub(super) fn channel(from: u8, to: u8, weight: u64) -> u8 {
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

pub(super) fn blend_accent(weight: u64) -> Color {
    blend(margarita_ui::theme::accent(), ACCENT_LIGHT, weight)
}

/// Whether a running dot holds still (reduced motion) or pulses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DotPulse {
    Steady,
    Pulsing,
}

/// The status dot's colour at paint. Settled statuses are fixed. A pulsing
/// status alternates every 600 ms on the clock, and holds still under
/// reduced motion.
pub(super) fn dot_color(status: ItemStatus, reduced_motion: DotPulse, now_ms: u128) -> Color {
    let reduced_motion = reduced_motion == crate::paint::DotPulse::Steady;
    blocks::settled_dot(status).unwrap_or({
        if reduced_motion || (now_ms / 600).is_multiple_of(2) {
            margarita_ui::theme::DIM
        } else {
            margarita_ui::theme::TEXT
        }
    })
}

/// Elapsed label for a running shell tail, from its first-seen instant.
pub(super) fn elapsed_label(seen: Option<Instant>) -> String {
    margarita_ui::throbber::format_elapsed(seen.map_or(0, |at| at.elapsed().as_millis()))
}
