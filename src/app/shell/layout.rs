//! The one pure layout for the conversation screen.
//!
//! `conversation_layout` turns terminal size plus screen facts into
//! rectangles; painting happens in `draw.rs` into those rects. No `Frame`,
//! no painting here.
//!
//! Top to bottom with no overlay: transcript, notice, queued, composer
//! (including its two rules), footer, agents (below the footer).
//!
//! With an overlay open: transcript takes the top, the overlay takes the
//! bottom (`min(overlay_rows, height-2)` rows), and every other area is
//! zero-sized at the overlay's top row.

use ratatui::layout::Rect;

/// What the previous frame showed. Thresholds with hysteresis read it,
/// so a size that oscillates across a threshold does not flip the screen.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) struct LayoutState {
    /// The notice row was reserved last frame.
    pub notice_shown: bool,
    /// The queued preview was shown last frame.
    pub queued_shown: bool,
    /// The changes panel sat beside the conversation last frame.
    pub changes_shown: bool,
    /// Draft rows the composer showed last frame.
    pub composer_rows: u16,
}

/// Whether the threshold was already showing on the previous frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Latch {
    On,
    Off,
}

/// A threshold with hysteresis: turns on at `enter_at` or above, and
/// stays on until the value falls to `leave_at` or below. A value that
/// oscillates between the two never flips the state.
#[must_use]
pub(super) fn hysteresis(value: u16, was_on: Latch, enter_at: u16, leave_at: u16) -> bool {
    let was_on = was_on == Latch::On;
    if was_on {
        value > leave_at
    } else {
        value >= enter_at
    }
}

/// What the screen needs, measured by the caller.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ScreenFacts {
    /// What the previous frame showed; the queue threshold reads it.
    pub previous: LayoutState,
    /// Wrapped draft rows, at least 1.
    pub composer_rows: u16,
    /// Rows the queued preview wants.
    pub queued_rows: u16,
    /// Reserve the notice row (the B18 rule: reserved when the
    /// conversation area is at least 8 rows — the caller folds that in).
    pub notice_row: bool,
    /// Agent list rows wanted. Painted below the footer.
    pub agent_rows: u16,
    /// `Some(h)` when an overlay is open (C1-05); `h` is its total height.
    pub overlay_rows: Option<u16>,
}

/// Where each region lands.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ScreenAreas {
    /// Transcript viewport (everything left).
    pub transcript: Rect,
    /// The single notice row, or zero height.
    pub notice: Rect,
    /// Queued-prompt preview rows, or zero height.
    pub queued: Rect,
    /// Composer including its two rules.
    pub composer: Rect,
    /// The single footer row.
    pub footer: Rect,
    /// Agent list below the footer (C3-04), or zero height.
    pub agents: Rect,
    /// Bottom overlay slot (C1-05), or zero height.
    pub overlay: Rect,
    /// Whether the queue threshold is on this frame; the next frame's
    /// `ScreenFacts::previous` reads it.
    pub queued_on: bool,
    /// Draft rows shown this frame (after steps and the cap); the next
    /// frame's `ScreenFacts::previous` reads it.
    pub composer_draft: u16,
}

/// Draft rows the composer shows for `wanted` rows, given the rows it
/// showed last frame. Steps are one row for a single-line draft, then
/// two rows. The composer grows to the step that fits the draft once the
/// draft passes the shown step, and gives a step back only once the draft
/// is more than two rows short of it, so a draft that wobbles by a row
/// does not move the transcript edge.
fn composer_rows_shown(wanted: u16, previous: u16) -> u16 {
    let step_for = |rows: u16| if rows <= 1 { 1 } else { rows + rows % 2 };
    if previous == 0 || wanted > previous || wanted.saturating_add(2) < previous {
        step_for(wanted)
    } else {
        previous
    }
}

/// Desired agent-list rows for `count` computed rows at a frame
/// height (0 when hidden). Pure count arithmetic over the rows
/// computed once per frame in `render`; it never recomputes them.
pub(super) fn agent_rows_wanted(count: usize, height: u16) -> u16 {
    if count == 0 {
        return 0;
    }
    let capped = u16::try_from(count)
        .unwrap_or(u16::MAX)
        .min((height / 4).max(1))
        .min(7);
    // Keep transcript>=2, composer>=3, footer 1: shrink like layout shrink order.
    let mut agents = capped;
    while agents > 0 && height < 2 + 1 + 3 + 1 + agents {
        agents -= 1;
    }
    agents
}

fn rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
    Rect::new(x, y, width, height)
}

/// Splits `area` per the screen facts. Pure: same inputs, same rects.
///
/// Shrink order when the terminal is too small: agents, queued, notice,
/// then composer draft rows down to 1. Transcript keeps at least 2 rows
/// while the footer can still keep its 1; at heights below 6 the
/// transcript floor yields so the footer survives (heights >= 4), and
/// below that the remaining regions are truncated so every rect stays
/// inside `area` (see the allocation at the end of the function).
#[must_use]
pub(super) fn conversation_layout(area: Rect, facts: &ScreenFacts) -> ScreenAreas {
    if area.is_empty() {
        return ScreenAreas::default();
    }
    let (x, width, top, height) = (area.x, area.width, area.y, area.height);

    if let Some(wanted) = facts.overlay_rows {
        let overlay_height = wanted.min(height.saturating_sub(2));
        let overlay_y = top.saturating_add(height).saturating_sub(overlay_height);
        let empty = |h: u16| rect(x, overlay_y, width, h);
        return ScreenAreas {
            transcript: rect(x, top, width, overlay_y - top),
            notice: empty(0),
            queued: empty(0),
            composer: empty(0),
            footer: empty(0),
            agents: empty(0),
            overlay: rect(x, overlay_y, width, overlay_height),
            queued_on: false,
            composer_draft: facts.previous.composer_rows,
        };
    }

    // Composer cap (spec 01 §13.1): at most max(3, h/2 - 5) draft rows
    // for heights >= 16; the formula yields its 3-row floor below that.
    // h/2 - 5 underflows for h < 10, so compute in i32 and clamp.
    let cap = (i32::from(height) / 2 - 5).max(3);
    let mut composer_draft =
        composer_rows_shown(facts.composer_rows.max(1), facts.previous.composer_rows)
            .min(u16::try_from(cap).unwrap_or(u16::MAX));
    // Queue: on from 7 rows, off only at 4 or fewer (2 rows past 6).
    let queued_on = hysteresis(
        height,
        if facts.previous.queued_shown {
            Latch::On
        } else {
            Latch::Off
        },
        7,
        4,
    );
    let mut queued = if queued_on {
        facts.queued_rows.min(height / 4)
    } else {
        0
    };
    let mut notice: u16 = u16::from(facts.notice_row);
    let mut agents = facts.agent_rows.min(height / 4);

    // Fixed rows that never shrink below their minimums: footer 1,
    // transcript at least 2 (or all rows when the area is smaller).
    let transcript_min = height.min(2);
    let used = |composer_draft: u16, queued: u16, notice: u16, agents: u16| -> u16 {
        transcript_min + notice + queued + composer_draft.saturating_add(2) + 1 + agents
    };
    // Shrink in order: agents, queued, notice, composer draft rows.
    while used(composer_draft, queued, notice, agents) > height && agents > 0 {
        agents -= 1;
    }
    while used(composer_draft, queued, notice, agents) > height && queued > 0 {
        queued -= 1;
    }
    while used(composer_draft, queued, notice, agents) > height && notice > 0 {
        notice -= 1;
    }
    while used(composer_draft, queued, notice, agents) > height && composer_draft > 1 {
        composer_draft -= 1;
    }
    // No transcript floor here: at heights below 6 the floor would
    // starve the footer (transcript 2 + composer 3 leaves it 0 rows
    // at height 5). The shrink loops above already guarantee the
    // floor whenever the area can hold footer + composer minimums.
    let transcript_height = height
        .saturating_sub(notice + queued + composer_draft.saturating_add(2) + 1 + agents)
        .min(height);
    // Invariant: every rect stays inside `area` at every height,
    // including heights too small for the minimums above (0..=8).
    // Regions are allocated top-to-bottom against the rows that
    // remain, so a region the area cannot fit is truncated (to zero
    // when nothing is left) instead of spilling past the bottom.
    // At ordinary heights the shrink loops above already made the
    // regions tile the area exactly, so nothing is truncated.
    let bottom = top.saturating_add(height);
    let mut y = top;
    let mut take = |want: u16| {
        let remaining = bottom.saturating_sub(y);
        let allocated = want.min(remaining);
        let region = rect(x, y, width, allocated);
        y = y.saturating_add(allocated);
        region
    };
    let transcript = take(transcript_height);
    let notice_rect = take(notice);
    let queued_rect = take(queued);
    let composer = take(composer_draft.saturating_add(2));
    let footer = take(1);
    let agents_rect = take(agents);
    ScreenAreas {
        transcript,
        notice: notice_rect,
        queued: queued_rect,
        composer,
        footer,
        agents: agents_rect,
        overlay: rect(x, bottom, width, 0),
        queued_on,
        composer_draft,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::conversation_layout;
    use super::hysteresis;
    use super::LayoutState;
    use super::ScreenFacts;

    fn facts(
        composer_rows: u16,
        queued_rows: u16,
        notice_row: bool,
        overlay_rows: Option<u16>,
    ) -> ScreenFacts {
        ScreenFacts {
            composer_rows,
            queued_rows,
            notice_row,
            agent_rows: 0,
            overlay_rows,
            previous: LayoutState::default(),
        }
    }

    #[test]
    fn notice_threshold_holds_while_the_height_oscillates() {
        // Enter at 8, leave only at 6 or below: 7/8/7/8 keeps the row on.
        let mut on = false;
        let mut seen = Vec::new();
        for height in [7u16, 8, 7, 8, 7, 6, 7] {
            on = hysteresis(
                height,
                if on {
                    super::Latch::On
                } else {
                    super::Latch::Off
                },
                8,
                6,
            );
            seen.push(on);
        }
        assert_eq!(seen, [false, true, true, true, true, false, false]);
    }

    #[test]
    fn composer_grows_in_steps_and_holds_while_the_draft_wobbles() {
        // Regression: the composer grew with every wrapped line, so each
        // keystroke at a step boundary moved the transcript edge. Showing
        // 4 rows holds across 3/4 wobble; 5 steps to 6; 4 holds at 6;
        // only 3 (more than two rows short of 6) gives a step back.
        let mut state = LayoutState::default();
        let mut shown = Vec::new();
        for wanted in [3u16, 4, 3, 4, 5, 4, 3] {
            let f = ScreenFacts {
                composer_rows: wanted,
                previous: state,
                ..facts(1, 0, false, None)
            };
            let a = conversation_layout(Rect::new(0, 0, 40, 40), &f);
            state.composer_rows = a.composer_draft;
            shown.push(a.composer_draft);
        }
        assert_eq!(shown, [4, 4, 4, 4, 6, 6, 4]);
    }

    #[test]
    fn single_line_draft_stays_one_row() {
        let a = areas(40, 40, &facts(1, 0, false, None));
        assert_eq!(a.composer_draft, 1);
    }

    #[test]
    fn changes_panel_threshold_enters_at_112_and_leaves_below_108() {
        let mut on = false;
        let mut seen = Vec::new();
        for width in [111u16, 112, 111, 108, 107, 108, 112] {
            on = hysteresis(
                width,
                if on {
                    super::Latch::On
                } else {
                    super::Latch::Off
                },
                112,
                107,
            );
            seen.push(on);
        }
        assert_eq!(seen, [false, true, true, true, false, false, true]);
    }

    #[test]
    fn queue_keeps_showing_while_the_height_oscillates_across_seven() {
        // Regression: the queue flipped on the single row at height 6/7,
        // moving the transcript edge every time the terminal rocked.
        let mut state = LayoutState::default();
        let mut seen = Vec::new();
        for height in [8u16, 7, 6, 7, 5, 4, 7] {
            let f = ScreenFacts {
                previous: state,
                ..facts(1, 4, false, None)
            };
            let a = conversation_layout(Rect::new(0, 0, 40, height), &f);
            state.queued_shown = a.queued_on;
            seen.push(a.queued_on);
        }
        assert_eq!(seen, [true, true, true, true, true, false, true]);
    }

    fn areas(width: u16, height: u16, f: &ScreenFacts) -> super::ScreenAreas {
        conversation_layout(Rect::new(0, 0, width, height), f)
    }

    #[test]
    fn matrix_no_overlay_one_row_draft() {
        // (w,h) -> transcript heights with queued=2, notice=true, draft=1.
        // composer = 1+2 = 3 rows, footer 1, queued min(2, h/4).
        for (width, height, transcript, queued, composer_y) in [
            (40u16, 12u16, 5u16, 2u16, 8u16), // 5+1+2+3+1 = 12
            (60, 18, 11, 2, 14),              // 11+1+2+3+1 = 18
            (80, 24, 17, 2, 20),
            (100, 30, 23, 2, 26),
            (120, 35, 28, 2, 31),
            (160, 48, 41, 2, 44),
        ] {
            let a = areas(width, height, &facts(1, 2, true, None));
            assert_eq!(
                a.transcript.height, transcript,
                "{width}x{height} transcript"
            );
            assert_eq!(a.queued.height, queued, "{width}x{height} queued");
            assert_eq!(a.notice.height, 1, "{width}x{height} notice");
            assert_eq!(a.composer.height, 3, "{width}x{height} composer");
            assert_eq!(a.composer.y, composer_y, "{width}x{height} composer y");
            assert_eq!(a.footer.y, height - 1, "{width}x{height} footer last");
            assert_eq!(a.footer.height, 1);
            assert_eq!(a.agents.height, 0);
            assert_eq!(a.overlay.height, 0);
            assert_eq!(a.transcript.y, 0);
            assert_eq!(
                a.transcript.y + a.transcript.height + 1 + a.queued.height + a.composer.height + 1,
                height,
                "{width}x{height} regions tile the screen"
            );
        }
    }

    #[test]
    fn matrix_no_overlay_twenty_row_draft_is_capped() {
        // Composer cap: max(3, h/2 - 5); draft capped there (+2 rules).
        for (width, height, composer_draft) in [
            (40u16, 12u16, 3u16), // floor 3
            (60, 18, 4),          // 9-5=4
            (80, 24, 7),          // 12-5=7
            (100, 30, 10),        // 15-5=10
            (120, 35, 12),        // 17-5=12
            (160, 48, 19),        // 24-5=19
        ] {
            let a = areas(width, height, &facts(20, 0, false, None));
            assert_eq!(
                a.composer.height,
                composer_draft + 2,
                "{width}x{height} composer"
            );
            assert_eq!(a.footer.y, height - 1, "{width}x{height} footer");
            assert_eq!(
                a.transcript.height + a.composer.height + a.footer.height,
                height,
                "{width}x{height} tiles"
            );
        }
    }

    #[test]
    fn matrix_overlay_replaces_everything_below_transcript() {
        for (width, height) in [
            (40u16, 12u16),
            (60, 18),
            (80, 24),
            (100, 30),
            (120, 35),
            (160, 48),
        ] {
            for draft in [1u16, 20] {
                let a = areas(width, height, &facts(draft, 3, true, Some(8)));
                let overlay_height = 8u16.min(height - 2);
                assert_eq!(
                    a.overlay.height, overlay_height,
                    "{width}x{height} draft {draft} overlay"
                );
                assert_eq!(
                    a.overlay.y,
                    height - overlay_height,
                    "{width}x{height} overlay y"
                );
                assert_eq!(a.transcript.height + a.overlay.height, height);
                assert_eq!(a.transcript.y, 0);
                for empty in [a.notice, a.queued, a.composer, a.footer, a.agents] {
                    assert_eq!(empty.height, 0, "{width}x{height} draft {draft}");
                    assert_eq!(empty.y, a.overlay.y, "zero-sized at overlay top");
                    assert_eq!(empty.x, a.overlay.x);
                    assert_eq!(empty.width, a.overlay.width);
                }
            }
        }
    }

    #[test]
    fn overlay_height_clamps_to_height_minus_two() {
        let a = areas(80, 24, &facts(1, 0, false, Some(100)));
        assert_eq!(a.overlay.height, 22);
        assert_eq!(a.transcript.height, 2);
        let b = areas(40, 12, &facts(1, 0, false, Some(100)));
        assert_eq!(b.overlay.height, 10);
        assert_eq!(b.transcript.height, 2);
    }

    #[test]
    fn footer_survives_tiny_heights() {
        // At heights 4-5 the transcript floor yields so the footer
        // keeps its row beside the minimum composer.
        for height in [4u16, 5] {
            let a = areas(40, height, &facts(1, 2, true, None));
            assert_eq!(a.footer.height, 1, "height {height} footer");
            assert_eq!(a.footer.y + 1, height, "height {height} footer last");
            assert_eq!(a.composer.height, 3, "height {height} composer");
        }
    }

    #[test]
    fn queued_is_zero_at_height_six_or_below() {
        let a = areas(40, 6, &facts(1, 4, false, None));
        assert_eq!(a.queued.height, 0);
        let b = areas(40, 8, &facts(1, 4, false, None));
        assert_eq!(b.queued.height, 2); // min(4, 8/4)
    }

    #[test]
    fn shrink_order_agents_queued_notice_composer() {
        // Tiny area: everything wanted, transcript keeps 2, footer 1.
        let mut f = facts(20, 5, true, None);
        f.agent_rows = 5;
        let a = areas(40, 12, &f);
        assert_eq!(a.transcript.height, 2, "transcript floor");
        assert_eq!(a.footer.height, 1);
        assert_eq!(a.footer.y, 11);
        assert_eq!(a.agents.height, 0, "agents shrink first");
        // Regions never overlap and stay inside the area vertically.
        let mut cursor = 0u16;
        for region in [
            a.transcript,
            a.notice,
            a.queued,
            a.composer,
            a.footer,
            a.agents,
        ] {
            assert_eq!(region.y, cursor, "contiguous tiling");
            cursor += region.height;
        }
        assert!(cursor <= 12, "fits: {cursor}");
    }

    #[test]
    fn agents_never_exceed_a_quarter_and_sit_below_footer() {
        let mut f = facts(1, 0, false, None);
        f.agent_rows = 99;
        let a = areas(80, 24, &f);
        assert_eq!(a.agents.height, 6); // h/4
        assert_eq!(a.agents.y, a.footer.y + 1);
        assert_eq!(
            a.transcript.height + a.composer.height + 1 + a.agents.height,
            24
        );
    }

    #[test]
    fn empty_area_is_all_default() {
        let a = conversation_layout(Rect::default(), &facts(1, 1, true, None));
        assert_eq!(a, super::ScreenAreas::default());
        let b = conversation_layout(Rect::new(0, 0, 0, 24), &facts(1, 1, true, Some(5)));
        assert_eq!(b, super::ScreenAreas::default());
    }

    #[test]
    fn offset_area_is_respected() {
        let a = conversation_layout(Rect::new(3, 2, 80, 24), &facts(1, 0, false, None));
        assert_eq!(a.transcript.x, 3);
        assert_eq!(a.transcript.y, 2);
        assert_eq!(a.footer.y, 2 + 23);
        let b = conversation_layout(Rect::new(3, 2, 80, 24), &facts(1, 0, false, Some(5)));
        assert_eq!(b.overlay.y, 2 + 19);
        assert_eq!(b.notice.y, b.overlay.y);
    }

    #[test]
    fn every_rect_stays_inside_the_area_at_tiny_heights() {
        // Regression: at heights 0..=8 the transcript/composer minimums
        // overflowed the area and bottom rects spilled past its end.
        for area in [
            Rect::new(0, 0, 40, 0),
            Rect::new(0, 0, 40, 1),
            Rect::new(0, 0, 40, 2),
            Rect::new(0, 0, 40, 3),
            Rect::new(0, 0, 40, 4),
            Rect::new(0, 0, 40, 5),
            Rect::new(0, 0, 40, 6),
            Rect::new(0, 0, 40, 7),
            Rect::new(0, 0, 40, 8),
            Rect::new(3, 2, 40, 5),
            Rect::new(3, 2, 80, 8),
        ] {
            for facts in [
                facts(1, 4, true, None),
                facts(20, 5, true, None),
                facts(1, 0, false, None),
                facts(1, 4, true, Some(3)),
                facts(20, 5, true, Some(100)),
                ScreenFacts {
                    composer_rows: 20,
                    queued_rows: 5,
                    notice_row: true,
                    agent_rows: 9,
                    overlay_rows: None,
                    previous: LayoutState::default(),
                },
                ScreenFacts {
                    composer_rows: 20,
                    queued_rows: 5,
                    notice_row: true,
                    agent_rows: 9,
                    overlay_rows: Some(100),
                    previous: LayoutState::default(),
                },
            ] {
                let a = conversation_layout(area, &facts);
                let bottom = area.y.saturating_add(area.height);
                let right = area.x.saturating_add(area.width);
                for region in [
                    a.transcript,
                    a.notice,
                    a.queued,
                    a.composer,
                    a.footer,
                    a.agents,
                    a.overlay,
                ] {
                    assert!(
                        region.x >= area.x && region.y >= area.y,
                        "{facts:?} in {area:?}: {region:?} starts outside"
                    );
                    assert!(
                        region.x.saturating_add(region.width) <= right,
                        "{facts:?} in {area:?}: {region:?} ends past the right edge"
                    );
                    assert!(
                        region.y.saturating_add(region.height) <= bottom,
                        "{facts:?} in {area:?}: {region:?} ends past the bottom"
                    );
                }
                // Non-overlay regions tile contiguously from the top
                // and never overlap each other.
                if facts.overlay_rows.is_none() && !area.is_empty() {
                    let mut cursor = area.y;
                    for region in [
                        a.transcript,
                        a.notice,
                        a.queued,
                        a.composer,
                        a.footer,
                        a.agents,
                    ] {
                        assert_eq!(region.y, cursor, "{facts:?} in {area:?}: gap/overlap");
                        cursor = cursor.saturating_add(region.height);
                    }
                    assert!(cursor <= bottom, "{facts:?} in {area:?}: overflow");
                }
            }
        }
    }
}
