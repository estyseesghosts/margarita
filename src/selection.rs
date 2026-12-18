//! Drag selection over the painted screen, as in the reference app: the
//! terminal's own selection is unavailable while the mouse is captured, so
//! the app tracks a linear (row-major) range of cells, highlights it and
//! reads its text back from the last painted frame.

use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

/// A press-and-drag gesture in screen cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Selection {
    anchor: Position,
    head: Position,
    /// Whether the pointer moved after the press: a plain click selects
    /// nothing and keeps its click meaning.
    dragged: bool,
}

impl Selection {
    /// A press at `at`.
    #[must_use]
    pub(crate) const fn begin(at: Position) -> Self {
        Self {
            anchor: at,
            head: at,
            dragged: false,
        }
    }

    /// The pointer moved to `at` with the button held.
    pub(crate) fn drag(&mut self, at: Position) {
        self.dragged |= at != self.anchor;
        self.head = at;
    }

    /// Whether this gesture selects anything (`isDragSelection`).
    #[must_use]
    pub(crate) const fn dragged(&self) -> bool {
        self.dragged
    }

    fn ordered(&self) -> (Position, Position) {
        let key = |at: Position| (at.y, at.x);
        if key(self.anchor) <= key(self.head) {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    fn contains(&self, at: Position) -> bool {
        let (start, end) = self.ordered();
        let key = (at.y, at.x);
        key >= (start.y, start.x) && key <= (end.y, end.x)
    }

    /// Reverses the selected cells so the range is visible.
    pub(crate) fn highlight(&self, buffer: &mut Buffer) {
        if !self.dragged {
            return;
        }
        let area = buffer.area;
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                let at = Position::new(x, y);
                if self.contains(at) {
                    if let Some(cell) = buffer.cell_mut(at) {
                        cell.modifier.insert(Modifier::REVERSED);
                    }
                }
            }
        }
    }

    /// The selected text: rows joined by newlines, trailing blanks trimmed,
    /// wide characters read once.
    #[must_use]
    pub(crate) fn text(&self, buffer: &Buffer) -> String {
        let (start, end) = self.ordered();
        let area = buffer.area;
        let mut rows = Vec::new();
        for y in start.y.max(area.top())..=end.y.min(area.bottom().saturating_sub(1)) {
            let first = if y == start.y { start.x } else { area.left() };
            let last = if y == end.y {
                end.x
            } else {
                area.right().saturating_sub(1)
            };
            let mut row = String::new();
            let mut x = first;
            // A drag can start on a wide glyph's continuation cell:
            // snap back to the lead cell so the glyph is copied, not
            // dropped. A continuation cell is marked skip or carries
            // no symbol, and otherwise sits inside the previous
            // cell's wide glyph span (its lead cell paints a symbol
            // wider than one cell).
            while x > area.left() {
                let Some(cell) = buffer.cell(Position::new(x, y)) else {
                    break;
                };
                if cell.diff_option == ratatui::buffer::CellDiffOption::Skip
                    || cell.symbol().is_empty()
                {
                    x -= 1;
                    continue;
                }
                let Some(previous) = buffer.cell(Position::new(x - 1, y)) else {
                    break;
                };
                if previous.symbol().width() > 1 {
                    x -= 1;
                    continue;
                }
                break;
            }
            while x <= last && x < area.right() {
                let Some(cell) = buffer.cell(Position::new(x, y)) else {
                    break;
                };
                let symbol = cell.symbol();
                row.push_str(symbol);
                x = x.saturating_add(u16::try_from(symbol.width().max(1)).unwrap_or(1));
            }
            rows.push(row.trim_end().to_owned());
        }
        rows.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::*;

    #[test]
    fn a_drag_reads_rows_in_order_and_a_click_selects_nothing() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 3));
        buffer.set_string(0, 0, "hello", ratatui::style::Style::default());
        buffer.set_string(0, 1, "界 wide", ratatui::style::Style::default());
        buffer.set_string(0, 2, "last row", ratatui::style::Style::default());
        let mut selection = Selection::begin(Position::new(3, 2));
        assert!(!selection.dragged());
        selection.drag(Position::new(2, 0));
        assert!(selection.dragged());
        assert_eq!(selection.text(&buffer), "llo\n界 wide\nlast");
        selection.highlight(&mut buffer);
        assert!(buffer[(2, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!buffer[(1, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_drag_starting_on_a_wide_glyph_continuation_still_copies_it() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 2));
        buffer.set_string(0, 0, "界 wide", ratatui::style::Style::default());
        // 界 occupies cells 0 (lead) and 1 (continuation, empty symbol).
        assert_eq!(buffer[(0, 0)].symbol(), "界");
        assert_eq!(buffer[(0, 0)].symbol().width(), 2, "lead cell is wide");
        let mut selection = Selection::begin(Position::new(1, 0));
        selection.drag(Position::new(3, 0));
        assert_eq!(
            selection.text(&buffer),
            "界 w",
            "the wide glyph is not lost when the drag starts on its second cell"
        );
        let mut selection = Selection::begin(Position::new(3, 0));
        selection.drag(Position::new(0, 0));
        assert_eq!(selection.text(&buffer), "界 w");
    }
}
