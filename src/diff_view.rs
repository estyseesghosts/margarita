//! The one bounded diff-cell painter shared by the transcript and Changes.
//!
//! Both surfaces paint server-reported patch text. Keeping clip, padding and
//! palette here means a long source line is never reflowed and an add/remove
//! background always reaches exactly the allocated row rectangle.

use projection::DiffLineKind;
use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthChar;
use unicode_width::UnicodeWidthStr;

/// Subdued backgrounds from the reference palette, never saturated blocks.
#[must_use]
pub(crate) fn style(kind: DiffLineKind) -> Style {
    match kind {
        DiffLineKind::Add => Style::default()
            .fg(crate::theme::TEXT_STRONG)
            .bg(crate::theme::DIFF_ADDED_BG),
        DiffLineKind::Remove => Style::default()
            .fg(crate::theme::TEXT_STRONG)
            .bg(crate::theme::DIFF_REMOVED_BG),
        DiffLineKind::Header => Style::default().fg(crate::theme::PERMISSION),
        DiffLineKind::Context => Style::default().fg(crate::theme::DIM),
    }
}

/// Classifies a raw patch line by its unified-diff role. The Changes reviewer
/// receives raw server text, so it needs the same classification the projected
/// `DiffLine` already carries for inline transcript previews.
#[must_use]
pub(crate) fn kind_for_patch_line(line: &str) -> DiffLineKind {
    match line.chars().next() {
        Some('+') => DiffLineKind::Add,
        Some('-') => DiffLineKind::Remove,
        Some('@') => DiffLineKind::Header,
        _ => DiffLineKind::Context,
    }
}

/// Clips already-sanitized patch text to `width` display cells and pads the
/// row so its style covers the whole rectangle. Ellipsis is presentation only;
/// the canonical patch text is never changed.
#[must_use]
pub(crate) fn padded_spans(text: &str, style: Style, width: usize) -> Vec<Span<'static>> {
    let clipped = clip(text, width);
    let used = clipped.width();
    let mut spans = vec![Span::styled(clipped, style)];
    if used < width {
        spans.push(Span::styled(" ".repeat(width - used), style));
    }
    spans
}

fn clip(text: &str, cells: usize) -> String {
    let mut clipped = String::new();
    let mut width = 0;
    let limit = cells.saturating_sub(1);
    let mut omitted = false;
    for character in text.chars() {
        let cells_used = character.width().unwrap_or(0);
        if width + cells_used > limit {
            omitted = true;
            break;
        }
        clipped.push(character);
        width += cells_used;
    }
    if omitted {
        clipped.push('…');
    }
    clipped
}

#[cfg(test)]
mod tests {
    use projection::DiffLineKind;
    use unicode_width::UnicodeWidthStr;

    use super::kind_for_patch_line;
    use super::padded_spans;
    use super::style;

    #[test]
    fn patch_lines_classify_by_their_diff_role() {
        assert_eq!(kind_for_patch_line("+added"), DiffLineKind::Add);
        assert_eq!(kind_for_patch_line("-removed"), DiffLineKind::Remove);
        assert_eq!(kind_for_patch_line("@@ -1 +1 @@"), DiffLineKind::Header);
        assert_eq!(kind_for_patch_line(" context"), DiffLineKind::Context);
    }

    #[test]
    fn a_long_line_fills_exactly_its_allocation_on_one_row() {
        let spans = padded_spans(
            &format!("+{}", "x".repeat(10_000)),
            style(DiffLineKind::Add),
            24,
        );
        let cells: usize = spans.iter().map(|span| span.content.width()).sum();
        assert_eq!(cells, 24, "one bounded, fully painted row");
        assert!(
            spans
                .iter()
                .all(|span| span.style == style(DiffLineKind::Add)),
            "the background covers every cell"
        );
    }
}
