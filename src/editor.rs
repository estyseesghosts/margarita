//! Unicode-aware editing primitives for Margarita's persistent composer.

use unicode_segmentation::UnicodeSegmentation;

/// A multiline prompt with a cursor stored at a UTF-8 byte boundary.
///
/// Cursor movement and deletion treat an extended grapheme cluster as one
/// user-visible character. `home` and `end` move within the current logical
/// line, while inserted text, including newlines, is preserved verbatim.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Editor {
    text: String,
    cursor: usize,
}

impl Editor {
    /// Creates an empty editor with the cursor at the beginning.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an editor containing `text`, with the cursor at its end.
    pub fn with_text(text: String) -> Self {
        let cursor = text.len();
        Self { text, cursor }
    }

    /// Returns the current prompt text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the cursor's UTF-8 byte offset.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replaces the prompt and moves the cursor to its end.
    pub fn set_text(&mut self, text: String) {
        self.cursor = text.len();
        self.text = text;
    }

    /// Inserts text at the cursor and advances past the inserted grapheme.
    ///
    /// Returns `false` when `text` is empty.
    pub fn insert(&mut self, text: &str) -> bool {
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
    pub fn backspace(&mut self) -> bool {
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
    pub fn delete(&mut self) -> bool {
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
    pub fn move_left(&mut self) -> bool {
        let Some(previous) = previous_boundary(&self.text, self.cursor) else {
            return false;
        };

        self.cursor = previous;
        true
    }

    /// Moves the cursor one grapheme to the right.
    ///
    /// Returns `false` when the cursor is already at the end.
    pub fn move_right(&mut self) -> bool {
        let Some(next) = next_boundary(&self.text, self.cursor) else {
            return false;
        };

        self.cursor = next;
        true
    }

    /// Moves the cursor to the start of its logical line.
    ///
    /// Returns `false` when the cursor is already at that position.
    pub fn home(&mut self) -> bool {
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
    pub fn end(&mut self) -> bool {
        let line_end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |newline| self.cursor + newline);
        let moved = self.cursor != line_end;
        self.cursor = line_end;
        moved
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
    use super::Editor;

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
