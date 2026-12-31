//! Clipboard-safe text insertion into the foreground application.

use std::time::Duration;

#[derive(Debug, Clone)]
pub struct InsertResult {
    pub ok: bool,
    pub message: String,
}

impl InsertResult {
    fn ok() -> Self {
        Self { ok: true, message: String::new() }
    }
    fn fail(message: &str) -> Self {
        Self { ok: false, message: message.to_string() }
    }
}

/// Insert `text` at the cursor via the clipboard: save clipboard, set text,
/// send Ctrl+V, restore the clipboard after a short delay when insertion worked
/// and the clipboard still holds our text. On failure the transcript stays on
/// the clipboard so the user can paste it manually.
pub fn insert_text(text: &str) -> InsertResult {
    if text.is_empty() {
        return InsertResult::fail("nothing to insert");
    }
    #[cfg(not(target_os = "windows"))]
    {
        return InsertResult::fail("clipboard insertion is only supported on Windows");
    }
    #[cfg(target_os = "windows")]
    {
        use crate::winutil;
        if winutil::foreground_is_elevated() {
            winutil::clipboard_set_text(text);
            return InsertResult::fail("Target app runs as administrator \u{2014} text copied, press Ctrl+V");
        }
        let snapshot = winutil::clipboard_snapshot();
        if !winutil::clipboard_set_text(text) {
            return InsertResult::fail("Clipboard unavailable \u{2014} text not inserted");
        }
        std::thread::sleep(Duration::from_millis(120));
        if !winutil::send_ctrl_v() {
            return InsertResult::fail("Could not send Ctrl+V \u{2014} text copied to clipboard");
        }
        if let Some(snapshot) = snapshot {
            let text_owned = text.to_string();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                if winutil::clipboard_get_text().as_deref() == Some(text_owned.as_str()) {
                    winutil::clipboard_restore(&snapshot);
                }
            });
        }
        let _ = winutil::clipboard_sequence();
        InsertResult::ok()
    }
}
