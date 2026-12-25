//! A program in a hidden tab gets answers, and room for its output. Needs a display (Xvfb is enough), and skips
//! without one.
#![cfg(target_os = "linux")]

#[test]
fn hidden_tab_is_served() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("no DISPLAY/WAYLAND_DISPLAY set; skipping");
        return;
    }
    assert_eq!(qwertty_term_gtk::run_hidden_tab_smoke(), "");
}
