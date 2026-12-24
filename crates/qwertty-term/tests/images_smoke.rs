//! Windowed image smoke: Kitty images sent to a real surface reach its pixels with the right size
//! and place, before and after a zoom.
//!
//! Like the other windowed smokes this needs a real GUI (windowserver) session, so it is
//! `#[ignore]`d by default. Run it from a logged-in desktop session:
//!
//! ```sh
//! cargo test -p qwertty-term --test images_smoke -- --ignored --nocapture
//! ```

#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
#[ignore = "needs a GUI (windowserver) session: builds a real NSApplication + Metal renderer + child"]
fn windowed_kitty_images() {
    let dir =
        std::env::temp_dir().join(format!("qwertty-term-images-smoke-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp config dir");
    std::fs::write(dir.join("config.toml"), "").expect("write temp config.toml");

    let status = Command::new(env!("CARGO_BIN_EXE_qwertty-term"))
        .arg("--window")
        .env("QWERTTY_TERM_SMOKE_IMAGES", "1")
        .env("QWERTTY_TERM_CONFIG_DIR", &dir)
        .env("QWERTTY_TERM_COMMAND", "cat")
        // Don't hang the suite if the smoke stalls.
        .env("QWERTTY_TERM_SMOKE_MS", "20000")
        .status()
        .expect("failed to launch qwertty-term binary");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        status.success(),
        "windowed image smoke failed (exit {:?}). See the FAIL line in the app's stderr.",
        status.code(),
    );
}
