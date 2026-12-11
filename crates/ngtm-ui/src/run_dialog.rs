//! Run new task dialog — state + pure editing logic (chunk 2.4b).
//!
//! The rendering lives in `processes::ProcessesView::run_dialog_layer` (it follows the
//! context-menu floating-panel pattern: dismiss layer + centered panel); this module keeps the
//! state machine, caret math, and submit flow testable without gpui.
//!
//! Editing model: a simple line editor — insert at the caret, backspace, arrow/Home/End
//! movement. No selection, no paste, no IME in v1 (documented polish candidates); the caret
//! is always on a char boundary, so UTF-8 text is safe.

use ngtm_platform::{run_new_task, LaunchResult};

/// State of the "Run new task" dialog while it is open.
#[derive(Clone, Debug, Default)]
pub struct RunDialog {
    /// The command line being typed (program name + optional arguments).
    pub text: String,
    /// Caret position as a byte offset into [`RunDialog::text`], always on a char boundary.
    pub cursor: usize,
    /// "Run with administrative privileges" checkbox (ShellExecuteW `runas` → UAC).
    pub elevated: bool,
    /// Last submit failure, shown in the dialog's error line; cleared on any edit.
    pub error: Option<String>,
}

impl RunDialog {
    /// True when the command line is blank (the Run button is disabled then).
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Insert `s` at the caret. Any prior error clears (the user is fixing it).
    pub fn insert_str(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
        self.error = None;
    }

    /// Delete the char before the caret (no-op at position 0). Whole UTF-8 chars go.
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

    pub fn toggle_elevated(&mut self) {
        self.elevated = !self.elevated;
    }

    /// Validate + launch. `Ok` → the caller closes the dialog and reports via
    /// [`RunDialog::success_message`]; `Err` → the caller keeps the dialog open and shows
    /// the message in the error line.
    pub fn submit(&self) -> Result<LaunchResult, String> {
        if self.is_blank() {
            return Err("Enter a program name or command.".to_string());
        }
        run_new_task(&self.text, self.elevated)
    }

    /// Status-bar description of a successful launch ("Started notepad (pid 1234)").
    pub fn success_message(text: &str, result: &LaunchResult) -> String {
        let elev = if result.elevated { ", elevated" } else { "" };
        match result.pid {
            Some(pid) => format!("Started {} (pid {pid}{elev})", text.trim()),
            None => format!("Started {}{elev}", text.trim()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_backspace_track_the_caret() {
        let mut d = RunDialog::default();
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
        let mut d = RunDialog::default();
        d.insert_str("ac");
        d.move_home();
        d.move_right(); // caret between a and c
        d.insert_str("t");
        assert_eq!(d.text, "atc");
        assert_eq!(d.cursor, 2);
    }

    #[test]
    fn backspace_and_cursor_respect_utf8_chars() {
        let mut d = RunDialog::default();
        d.insert_str("äb"); // 'ä' = 2 bytes
        assert_eq!(d.cursor, 3);
        d.backspace(); // removes 'b', not half of 'ä'
        assert_eq!(d.text, "ä");
        assert_eq!(d.cursor, 2);
        d.move_left(); // caret to 0 (whole char)
        assert_eq!(d.cursor, 0);
        d.move_right();
        assert_eq!(d.cursor, 2);
        d.move_end();
        assert_eq!(d.cursor, 2);
    }

    #[test]
    fn edits_clear_the_error_line() {
        let mut d = RunDialog::default();
        d.error = Some("boom".into());
        d.insert_str("x");
        assert!(d.error.is_none());
        // No-op backspace at cursor 0 edits nothing, so the error stays.
        d.move_home();
        d.error = Some("boom".into());
        d.backspace();
        assert!(d.error.is_some(), "no-op edit must not clear the error");
        d.insert_str("y");
        assert!(d.error.is_none());
    }

    #[test]
    fn blank_submit_is_rejected_without_touching_the_os() {
        let mut d = RunDialog::default();
        assert!(d.is_blank());
        let e = d.submit().unwrap_err();
        assert!(e.contains("Enter a program"), "got: {e}");
        d.insert_str("   ");
        assert!(d.is_blank(), "whitespace-only is blank");
    }

    #[test]
    fn submit_reports_os_failure_in_dialog_text() {
        // Hermetic: no process is created; the OS "cannot find" path returns Err.
        let mut d = RunDialog::default();
        d.insert_str("ngtm-no-such-program-xyz.exe");
        let e = d.submit().unwrap_err();
        assert!(e.contains("cannot find"), "got: {e}");
    }

    #[test]
    fn success_message_formats_pid_and_elevation() {
        let plain = LaunchResult {
            pid: Some(4242),
            elevated: false,
        };
        assert_eq!(
            RunDialog::success_message("notepad", &plain),
            "Started notepad (pid 4242)"
        );
        let elev = LaunchResult {
            pid: Some(7),
            elevated: true,
        };
        assert_eq!(
            RunDialog::success_message("cmd ", &elev),
            "Started cmd (pid 7, elevated)"
        );
        let no_pid = LaunchResult {
            pid: None,
            elevated: true,
        };
        assert_eq!(
            RunDialog::success_message("app.exe", &no_pid),
            "Started app.exe, elevated"
        );
    }

    #[test]
    fn toggle_elevated_flips() {
        let mut d = RunDialog::default();
        assert!(!d.elevated);
        d.toggle_elevated();
        assert!(d.elevated);
        d.toggle_elevated();
        assert!(!d.elevated);
    }
}