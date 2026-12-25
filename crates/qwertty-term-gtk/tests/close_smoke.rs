//! Closing a tab or window asks first while a program runs. Needs a display (Xvfb is enough), and skips
//! without one.
#![cfg(target_os = "linux")]

#[test]
fn closing_asks_while_a_program_runs() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("no DISPLAY/WAYLAND_DISPLAY set; skipping");
        return;
    }
    assert_eq!(qwertty_term_gtk::run_close_smoke(), "");
}
