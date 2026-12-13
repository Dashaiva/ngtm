//! ngtm-ui — 6.2 file-lock finder modal ("what is locking this file?").
//!
//! State + pure editing logic, mirroring [`crate::run_dialog`]. The scan itself runs on a
//! background worker (see `processes::ProcessesView`); rendering lives in
//! `processes::ProcessesView::lock_finder_layer`. The caret is always on a char boundary,
//! so UTF-8 paths are safe.

use ngtm_platform::ScanOutcome;

/// State of the lock-finder modal while it is open.
#[derive(Clone, Debug, Default)]
pub struct LockFinder {
    /// The file path being typed.
    pub text: String,
    /// Caret position as a byte offset into [`LockFinder::text`], always on a char boundary.
    pub cursor: usize,
    /// True while a background scan is in flight (the Scan button is disabled then).
    pub scanning: bool,
    /// Last scan failure (e.g. file not found), shown in the modal's error line; cleared
    /// on any edit.
    pub error: Option<String>,
    /// Last completed scan outcome (None until the first scan resolves, cleared on edit).
    pub outcome: Option<ScanOutcome>,
}

impl LockFinder {
    /// True when the path is blank (the Scan button is disabled then).
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Insert `s` at the caret. Any prior error/outcome clears (the user is re-targeting).
    pub fn insert_str(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
        self.error = None;
        self.outcome = None;
    }

    /// Delete the char before the caret (no-op at 0). Whole UTF-8 chars go.
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.text.replace_range(prev..self.cursor, "");
        self.cursor = prev;
        self.error = None;
        self.outcome = None;
    }

    /// Caret one char left (no-op at 0).
    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
        }
    }

    /// Caret one char right (no-op at end).
    pub fn move_right(&mut self) {
        if let Some(ch) = self.text[self.cursor..].chars().next() {
            self.cursor += ch.len_utf8();
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.text.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_backspace_track_the_caret() {
        let mut d = LockFinder::default();
        d.insert_str("abc");
        assert_eq!((d.text.as_str(), d.cursor), ("abc", 3));
        d.backspace();
        assert_eq!((d.text.as_str(), d.cursor), ("ab", 2));
        // Backspace at 0 is a no-op.
        d.move_home();
        d.backspace();
        assert_eq!((d.text.as_str(), d.cursor), ("ab", 0));
    }

    #[test]
    fn insert_at_mid_caret_splits() {
        let mut d = LockFinder::default();
        d.insert_str("ac");
        d.move_home();
        d.move_right(); // caret between a and c
        d.insert_str("t");
        assert_eq!(d.text, "atc");
        assert_eq!(d.cursor, 2);
    }

    #[test]
    fn backspace_respects_utf8_chars() {
        let mut d = LockFinder::default();
        d.insert_str("äb"); // 'ä' = 2 bytes
        assert_eq!(d.cursor, 3);
        d.backspace(); // removes 'b', not half of 'ä'
        assert_eq!(d.text, "ä");
        assert_eq!(d.cursor, 2);
    }

    #[test]
    fn edits_clear_error_and_outcome() {
        let mut d = LockFinder::default();
        d.error = Some("boom".into());
        d.insert_str("x");
        assert!(d.error.is_none());
        // No-op backspace at cursor 0 edits nothing, so the error stays.
        d.move_home();
        d.error = Some("boom".into());
        d.backspace();
        assert!(d.error.is_some(), "no-op edit must not clear the error");
    }

    #[test]
    fn blank_path_is_rejected() {
        let mut d = LockFinder::default();
        assert!(d.is_blank());
        d.insert_str("   ");
        assert!(d.is_blank(), "whitespace-only is blank");
        d.insert_str("C:\\x");
        assert!(!d.is_blank());
    }
}