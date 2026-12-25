//! Closed tabs are freed. Needs a display (Xvfb is enough), and skips without one.
#![cfg(target_os = "linux")]

#[test]
fn closed_tabs_are_freed() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("no DISPLAY/WAYLAND_DISPLAY set; skipping");
        return;
    }
    assert_eq!(qwertty_term_gtk::run_closed_tabs_smoke(), "");
}
