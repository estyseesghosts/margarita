//! Unicode-aware editing primitives for Margarita's persistent composer.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// A multiline prompt with a cursor stored at a UTF-8 byte boundary.
///
/// Cursor movement and deletion treat an extended grapheme cluster as one
/// user-visible character. `home` and `end` move within the current logical
/// line, while inserted text, including newlines, is preserved verbatim.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Editor {
    text: String,
    cursor: usize,
}

/// Which way the cursor moves between wrapped rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerticalStep {
    Down,
    Up,
}

impl Editor {
    /// Creates an empty editor with the cursor at the beginning.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Creates an editor containing `text`, with the cursor at its end.
    pub(crate) fn with_text(text: String) -> Self {
        let cursor = text.len();
        Self { text, cursor }
    }

    /// Returns the current prompt text.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Returns the cursor's UTF-8 byte offset.
    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replaces the prompt and moves the cursor to its end.
    pub(crate) fn set_text(&mut self, text: String) {
        self.cursor = text.len();
        self.text = text;
    }

    /// Inserts text at the cursor and advances past the inserted grapheme.
    ///
    /// Returns `false` when `text` is empty.
    pub(crate) fn insert(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }

        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.cursor = boundary_at_or_after(&self.text, self.cursor);
        true
    }

    /// Removes the grapheme immediately before the cursor.
    ///
    /// Returns `false` when the cursor is at the beginning.
    pub(crate) fn backspace(&mut self) -> bool {
        let Some(previous) = previous_boundary(&self.text, self.cursor) else {
            return false;
        };

        self.text.replace_range(previous..self.cursor, "");
        self.cursor = boundary_at_or_before(&self.text, previous);
        true
    }

    /// Removes the grapheme immediately after the cursor.
    ///
    /// Returns `false` when the cursor is at the end.
    pub(crate) fn delete(&mut self) -> bool {
        let Some(next) = next_boundary(&self.text, self.cursor) else {
            return false;
        };

        self.text.replace_range(self.cursor..next, "");
        self.cursor = boundary_at_or_before(&self.text, self.cursor);
        true
    }

    /// Moves the cursor one grapheme to the left.
    ///
    /// Returns `false` when the cursor is already at the beginning.
    pub(crate) fn move_left(&mut self) -> bool {
        let Some(previous) = previous_boundary(&self.text, self.cursor) else {
            return false;
        };

        self.cursor = previous;
        true
    }

    /// Moves the cursor one grapheme to the right.
    ///
    /// Returns `false` when the cursor is already at the end.
    pub(crate) fn move_right(&mut self) -> bool {
        let Some(next) = next_boundary(&self.text, self.cursor) else {
            return false;
        };

        self.cursor = next;
        true
    }

    /// Moves the cursor to the start of its logical line.
    ///
    /// Returns `false` when the cursor is already at that position.
    pub(crate) fn home(&mut self) -> bool {
        let line_start = self.text[..self.cursor]
            .rfind('\n')
            .map_or(0, |newline| newline + 1);
        let moved = self.cursor != line_start;
        self.cursor = line_start;
        moved
    }

    /// Moves the cursor to the end of its logical line, before its newline.
    ///
    /// Returns `false` when the cursor is already at that position.
    pub(crate) fn end(&mut self) -> bool {
        let line_end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |newline| self.cursor + newline);
        let moved = self.cursor != line_end;
        self.cursor = line_end;
        moved
    }

    /// Deletes from the caret to the end of its logical line (like Ctrl+K).
    pub(crate) fn kill_to_line_end(&mut self) -> bool {
        let line_end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |newline| self.cursor + newline);
        if line_end == self.cursor {
            return false;
        }
        self.text.replace_range(self.cursor..line_end, "");
        self.cursor = boundary_at_or_before(&self.text, self.cursor);
        true
    }

    /// Deletes from the start of the caret's logical line to the caret.
    pub(crate) fn kill_to_line_start(&mut self) -> bool {
        let line_start = self.text[..self.cursor]
            .rfind('\n')
            .map_or(0, |newline| newline + 1);
        if line_start == self.cursor {
            return false;
        }
        self.text.replace_range(line_start..self.cursor, "");
        self.cursor = line_start;
        true
    }

    /// Byte offset of the previous word boundary (UAX #29 word segments,
    /// skipping whitespace segments backwards).
    fn word_left(&self) -> usize {
        let before = &self.text[..self.cursor];
        let segments: Vec<(usize, &str)> = before.split_word_bound_indices().collect();
        let is_word = |segment: &str| {
            !segment.trim().is_empty()
                && segment.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        };
        let mut end = segments.len();
        while end > 0 && !is_word(segments[end - 1].1) {
            end -= 1;
        }
        while end > 0 && is_word(segments[end - 1].1) {
            end -= 1;
        }
        segments.get(end).map_or(0, |(index, _)| *index)
    }

    /// Byte offset of the next word boundary (UAX #29 word segments,
    /// skipping whitespace segments forwards).
    fn word_right(&self) -> usize {
        let after = &self.text[self.cursor..];
        let is_word = |segment: &str| {
            !segment.trim().is_empty()
                && segment.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        };
        let mut seen_word = false;
        for (offset, segment) in after.split_word_bound_indices() {
            if is_word(segment) {
                seen_word = true;
            } else if seen_word {
                return self.cursor + offset;
            }
        }
        self.text.len()
    }

    /// Deletes the word before the caret (like Ctrl+W).
    pub(crate) fn delete_word_before(&mut self) -> bool {
        let start = self.word_left();
        if start == self.cursor {
            return false;
        }
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
        true
    }

    /// Deletes the word after the caret (like Alt+D).
    pub(crate) fn delete_word_after(&mut self) -> bool {
        let end = self.word_right();
        if end == self.cursor {
            return false;
        }
        self.text.replace_range(self.cursor..end, "");
        self.cursor = boundary_at_or_before(&self.text, self.cursor);
        true
    }

    /// Moves the caret to the start of the previous word.
    pub(crate) fn move_word_left(&mut self) -> bool {
        let target = self.word_left();
        let moved = target != self.cursor;
        self.cursor = target;
        moved
    }

    /// Moves the caret to the end of the next word.
    pub(crate) fn move_word_right(&mut self) -> bool {
        let target = self.word_right();
        let moved = target != self.cursor;
        self.cursor = target;
        moved
    }

    /// Snaps `at` to the nearest grapheme boundary at or before it.
    pub(crate) fn set_cursor(&mut self, at: usize) {
        self.cursor = boundary_at_or_before(&self.text, at.min(self.text.len()));
    }

    /// Moves the caret one visual row up or down at `width`, keeping its
    /// column where the target row allows. Returns false at the first (up)
    /// or last (down) row, without moving.
    pub(crate) fn move_vertical(&mut self, down: VerticalStep, width: usize) -> bool {
        let down = down == VerticalStep::Down;
        let width = width.max(1);
        let layout = composer_lines(&self.text, self.cursor, width);
        let target_row = match (down, layout.cursor_row.checked_add(1)) {
            (true, Some(row)) => Some(row),
            (false, _) => layout.cursor_row.checked_sub(1),
            (true, None) => None,
        };
        let Some(target_row) = target_row.filter(|row| *row < layout.lines.len()) else {
            return false;
        };
        let column = layout.cursor_column;
        let mut row = 0usize;
        let mut columns = 0usize;
        let mut row_start = 0usize;
        let mut found: Option<usize> = None;
        for (offset, grapheme) in self.text.grapheme_indices(true) {
            if grapheme == "\n" {
                if row == target_row {
                    found = Some(offset);
                    break;
                }
                row += 1;
                row_start = offset + 1;
                columns = 0;
                continue;
            }
            let printable = if grapheme == "\t" { "    " } else { grapheme };
            let cells = printable.width();
            if columns > 0 && columns + cells > width {
                if row == target_row {
                    found = Some(offset);
                    break;
                }
                row += 1;
                row_start = offset;
                columns = 0;
            }
            if row == target_row && columns >= column {
                found = Some(offset);
                break;
            }
            columns += cells;
        }
        let target = found.unwrap_or_else(|| {
            if target_row == layout.lines.len() - 1 {
                self.text.len()
            } else {
                row_start
            }
        });
        self.cursor = boundary_at_or_before(&self.text, target);
        true
    }
}

/// The composer's wrapped rows and the cursor's cell position within them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ComposerLayout {
    pub(crate) lines: Vec<String>,
    /// Byte offset in the draft where each wrapped row starts (C3-01).
    pub(crate) row_starts: Vec<usize>,
    pub(crate) cursor_row: usize,
    pub(crate) cursor_column: usize,
}

/// Wraps `text` at `width` display cells and locates `cursor`.
pub(crate) fn composer_lines(text: &str, cursor: usize, width: usize) -> ComposerLayout {
    let width = width.max(1);
    let mut lines = vec![String::new()];
    let mut row_starts = vec![0usize];
    let mut columns = 0;
    let mut cursor_position = (0, 0);
    for (offset, grapheme) in text.grapheme_indices(true) {
        if grapheme == "\n" {
            if offset == cursor {
                cursor_position = (lines.len() - 1, columns);
            }
            lines.push(String::new());
            row_starts.push(offset + 1);
            columns = 0;
            continue;
        }
        let printable = if grapheme == "\t" { "    " } else { grapheme };
        let cells = printable.width();
        if columns > 0 && columns + cells > width {
            lines.push(String::new());
            row_starts.push(offset);
            columns = 0;
        }
        if offset == cursor {
            cursor_position = (lines.len() - 1, columns);
        }
        if let Some(line) = lines.last_mut() {
            line.push_str(printable);
        }
        columns += cells;
    }
    if cursor == text.len() {
        cursor_position = (lines.len() - 1, columns);
    }
    ComposerLayout {
        lines,
        row_starts,
        cursor_row: cursor_position.0,
        cursor_column: cursor_position.1,
    }
}

fn previous_boundary(text: &str, cursor: usize) -> Option<usize> {
    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .take_while(|&index| index < cursor)
        .last()
}

fn next_boundary(text: &str, cursor: usize) -> Option<usize> {
    text.grapheme_indices(true)
        .map(|(index, grapheme)| index + grapheme.len())
        .find(|&index| index > cursor)
}

fn boundary_at_or_before(text: &str, offset: usize) -> usize {
    if offset >= text.len() {
        return text.len();
    }

    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .take_while(|&index| index <= offset)
        .last()
        .unwrap_or(0)
}

fn boundary_at_or_after(text: &str, offset: usize) -> usize {
    text.grapheme_indices(true)
        .map(|(index, grapheme)| index + grapheme.len())
        .find(|&index| index >= offset)
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::composer_lines;
    use super::Editor;

    #[test]
    fn row_starts_track_wrapped_rows() {
        let layout = composer_lines("ab\ncd\nef", 0, 80);
        assert_eq!(layout.row_starts, [0, 3, 6]);
        let wrapped = composer_lines("0123456789", 0, 4);
        assert_eq!(wrapped.row_starts, [0, 4, 8]);
    }

    #[test]
    fn move_vertical_walks_wrapped_and_explicit_rows() {
        // Explicit lines at a wide width.
        let mut editor = Editor::with_text("one\ntwo\nthree".to_owned());
        assert!(editor.move_vertical(super::VerticalStep::Up, 80));
        assert_eq!(
            editor.cursor(),
            "one\ntwo".len(),
            "column clamps to the shorter line"
        );
        assert!(editor.move_vertical(super::VerticalStep::Up, 80));
        assert_eq!(editor.cursor(), "one".len());
        assert!(
            !editor.move_vertical(super::VerticalStep::Up, 80),
            "first row: no move"
        );

        // Wrapped line: 10 chars at width 4 -> rows of 4, 4, 2.
        let mut editor = Editor::with_text("0123456789".to_owned());
        assert_eq!(editor.cursor(), 10);
        assert!(editor.move_vertical(super::VerticalStep::Up, 4));
        // Caret was at column 2 of the last row; one row up keeps column 2.
        assert_eq!(editor.cursor(), 6);
        assert!(editor.move_vertical(super::VerticalStep::Up, 4));
        assert_eq!(editor.cursor(), 2, "column 2 of the first row");
        assert!(!editor.move_vertical(super::VerticalStep::Up, 4));

        // Down from the first row, and caret at end of text.
        let mut editor = Editor::with_text("ab\ncd".to_owned());
        editor.set_cursor(0);
        assert!(editor.move_vertical(super::VerticalStep::Down, 80));
        assert_eq!(editor.cursor(), 3);
        assert!(
            !editor.move_vertical(super::VerticalStep::Down, 80),
            "last row: no move"
        );

        // Single-line draft never moves vertically.
        let mut editor = Editor::with_text("only line".to_owned());
        assert!(!editor.move_vertical(super::VerticalStep::Up, 80));
        assert!(!editor.move_vertical(super::VerticalStep::Down, 80));
    }

    #[test]
    fn move_vertical_handles_wide_cjk_and_keeps_the_column() {
        // Each CJK char is 2 cells; width 6 fits three per row.
        let mut editor = Editor::with_text("界界界界界界".to_owned());
        assert_eq!(editor.cursor(), "界界界界界界".len());
        assert!(editor.move_vertical(super::VerticalStep::Up, 6));
        assert_eq!(editor.cursor(), "界界界".len());
        assert!(editor.move_vertical(super::VerticalStep::Up, 6));
        assert_eq!(editor.cursor(), 0);
    }

    #[test]
    fn word_motion_and_kills_follow_word_boundaries() {
        let mut editor = Editor::with_text("hello brave new world".to_owned());
        assert!(editor.move_word_left());
        assert_eq!(editor.cursor(), "hello brave new ".len());
        assert!(editor.move_word_left());
        assert_eq!(editor.cursor(), "hello brave ".len());
        assert!(editor.delete_word_after());
        assert_eq!(
            editor.text(),
            "hello brave  world",
            "Alt+D removes the word, keeping surrounding spaces"
        );
        assert!(editor.move_word_right());
        assert_eq!(editor.cursor(), editor.text().len());
        assert!(!editor.move_word_right());

        let mut editor = Editor::with_text("one\ntwo three".to_owned());
        assert!(editor.kill_to_line_start());
        assert_eq!(editor.text(), "one\n");
        assert!(editor.move_word_left());
        assert_eq!(editor.cursor(), 0);
        assert!(!editor.delete_word_before());
        assert_eq!(editor.text(), "one\n");

        let mut editor = Editor::with_text("keep this".to_owned());
        editor.set_cursor(4);
        assert!(editor.kill_to_line_end());
        assert_eq!(editor.text(), "keep");
        assert!(!editor.kill_to_line_end());
    }

    #[test]
    fn inserts_and_moves_by_grapheme() {
        let mut editor = Editor::with_text("a👩‍💻e\u{301}".to_owned());

        assert!(editor.move_left());
        assert_eq!(editor.cursor(), "a👩‍💻".len());
        assert!(editor.move_left());
        assert_eq!(editor.cursor(), "a".len());
        assert!(editor.insert("界"));
        assert_eq!(editor.text(), "a界👩‍💻e\u{301}");
        assert_eq!(editor.cursor(), "a界".len());
    }

    #[test]
    fn backspace_and_delete_remove_whole_graphemes() {
        let mut editor = Editor::with_text("e\u{301}👨‍👩‍👧‍👦!".to_owned());

        assert!(editor.move_left());
        assert!(editor.backspace());
        assert_eq!(editor.text(), "e\u{301}!");
        assert_eq!(editor.cursor(), "e\u{301}".len());

        assert!(editor.delete());
        assert_eq!(editor.text(), "e\u{301}");
        assert_eq!(editor.cursor(), "e\u{301}".len());
    }

    #[test]
    fn home_and_end_stay_on_the_current_line() {
        let mut editor = Editor::with_text("first\nsecond\nthird".to_owned());

        assert!(editor.move_left());
        assert!(editor.home());
        assert_eq!(editor.cursor(), "first\nsecond\n".len());
        assert!(editor.end());
        assert_eq!(editor.cursor(), "first\nsecond\nthird".len());
    }

    #[test]
    fn empty_and_boundary_operations_are_noops() {
        let mut editor = Editor::new();

        assert!(!editor.backspace());
        assert!(!editor.delete());
        assert!(!editor.move_left());
        assert!(!editor.move_right());
        assert!(!editor.home());
        assert!(!editor.end());
        assert!(!editor.insert(""));
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn preserves_multiline_insertions() {
        let mut editor = Editor::new();

        assert!(editor.insert("one\ntwo"));
        assert_eq!(editor.text(), "one\ntwo");
        assert_eq!(editor.cursor(), "one\ntwo".len());
        assert!(editor.home());
        assert_eq!(editor.cursor(), "one\n".len());
    }
}
