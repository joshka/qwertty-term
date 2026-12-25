//! An unsafe paste asks before it reaches the shell. Needs a display (Xvfb is enough), and skips
//! without one.
#![cfg(target_os = "linux")]

#[test]
fn unsafe_paste_asks_first() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("no DISPLAY/WAYLAND_DISPLAY set; skipping");
        return;
    }
    assert_eq!(qwertty_term_gtk::run_paste_smoke(), "");
}
