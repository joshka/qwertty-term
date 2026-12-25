//! The flat tab strip with real windows: clicking, dragging, tearing off and closing tabs, and no
//! tab bar from macOS (ADR 008). See `AppDelegate::run_tab_strip_smoke`.
//!
//! Like the other windowed smokes this needs a logged-in desktop session:
//!
//! ```sh
//! cargo test -p qwertty-term --test tab_strip_smoke -- --ignored --nocapture
//! ```

#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
#[ignore = "needs a GUI (windowserver) session: builds a real NSApplication + Metal renderer + shells"]
fn windowed_tab_strip() {
    let status = Command::new(env!("CARGO_BIN_EXE_qwertty-term"))
        .arg("--window")
        .env("QWERTTY_TERM_SMOKE_TABSTRIP", "1")
        // A shell would set titles of its own.
        .env("QWERTTY_TERM_COMMAND", "sleep 60")
        // Ends the app if the smoke doesn't.
        .env("QWERTTY_TERM_SMOKE_MS", "30000")
        .status()
        .expect("the binary starts");
    assert!(status.success(), "see the FAIL line above: {status}");
}
