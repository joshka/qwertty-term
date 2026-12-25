//! Light and dark: telling programs which one the terminal uses.
//!
//! A program asks with `CSI ? 996 n`, or turns on mode 2031 to be told about every change. Ghostty
//! sets `window-theme` for the whole app (`AppDelegate.swift:941`) and reports the appearance that
//! results (`BaseTerminalController.swift:1523`), so `window-theme` counts before the system's
//! setting here too.

use objc2_foundation::{NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration};
use qwertty_term_input::binding::action::WindowTheme as SessionTheme;
use qwertty_term_vt::stream::ColorScheme;

use super::windows::background_is_light;
use super::*;
use crate::config::WindowTheme;

/// The scheme to report for `theme`, a terminal background and the system's scheme.
pub(super) fn color_scheme(
    theme: WindowTheme,
    background: (u8, u8, u8),
    system: ColorScheme,
) -> ColorScheme {
    match theme {
        WindowTheme::Light => ColorScheme::Light,
        WindowTheme::Dark => ColorScheme::Dark,
        WindowTheme::Auto if background_is_light(background) => ColorScheme::Light,
        WindowTheme::Auto => ColorScheme::Dark,
        WindowTheme::System | WindowTheme::Ghostty => system,
    }
}

/// The `window-theme` to use instead of the configured one, if any.
fn session_theme(theme: SessionTheme) -> Option<WindowTheme> {
    match theme {
        SessionTheme::Config => None,
        SessionTheme::System => Some(WindowTheme::System),
        SessionTheme::Light => Some(WindowTheme::Light),
        SessionTheme::Dark => Some(WindowTheme::Dark),
    }
}

/// The system's scheme.
fn system_color_scheme(app: &NSApplication) -> ColorScheme {
    // As upstream's `isDark`: high contrast appearances have "Dark" in their name too.
    let name = app.effectiveAppearance().name().to_string();
    if name.to_lowercase().contains("dark") {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    }
}

impl ControllerState {
    /// The theme that counts: the one chosen with `set_window_theme`, or the configured one.
    pub(super) fn window_theme(&self) -> WindowTheme {
        self.session_window_theme.unwrap_or(self.window_theme)
    }

    /// Give every window the theme that counts.
    pub(super) fn apply_window_theme_to_all(&self) {
        let theme = self.window_theme();
        for tab in self.tabs.values() {
            let bg = tab
                .focused_surface()
                .map_or((0x18, 0x18, 0x18), |s| s.default_bg);
            apply_window_theme(&tab.window, theme, bg);
        }
    }

    /// The scheme that programs are told about.
    pub(super) fn color_scheme(&self) -> ColorScheme {
        let background = self
            .startup_colors
            .background
            .get()
            .map_or((0x18, 0x18, 0x18), |c| (c.r, c.g, c.b));
        color_scheme(self.window_theme(), background, self.system_color_scheme)
    }
}

impl Controller {
    /// Note the system's scheme, and tell the programs that follow it if theirs has changed.
    pub(super) fn update_system_color_scheme(&self, app: &NSApplication) {
        let system = system_color_scheme(app);
        self.change_color_scheme(|state| state.system_color_scheme = system);
    }

    /// Do `set_window_theme`. It lasts until the app quits, and the config isn't changed.
    pub(super) fn set_window_theme(&self, theme: SessionTheme) {
        self.change_color_scheme(|state| state.session_window_theme = session_theme(theme));
        self.0.borrow().apply_window_theme_to_all();
    }

    /// Change something that the scheme depends on, and tell the programs that follow it if that
    /// makes a difference.
    fn change_color_scheme(&self, change: impl FnOnce(&mut ControllerState)) {
        let mut state = self.0.borrow_mut();
        let before = state.color_scheme();
        change(&mut state);
        let scheme = state.color_scheme();
        if scheme == before {
            return;
        }
        for tab in state.tabs.values_mut() {
            for surface in tab.surfaces.values_mut() {
                let report = {
                    let (mut engine, _recovered) = lock_or_recover(&surface.engine);
                    engine.set_color_scheme(scheme);
                    engine.color_scheme_report()
                };
                if let Some(report) = report {
                    surface.send_pty(report);
                }
            }
        }
    }
}

impl AppDelegate {
    /// Follow the system's appearance from now on. Changes arrive in
    /// `observeValueForKeyPath:ofObject:change:context:`.
    pub(super) fn follow_appearance(&self, app: &NSApplication) {
        self.ivars().controller.update_system_color_scheme(app);
        // SAFETY: the delegate implements the observer method and lives as long as the app. No
        // context is used.
        unsafe {
            app.addObserver_forKeyPath_options_context(
                self,
                &NSString::from_str("effectiveAppearance"),
                NSKeyValueObservingOptions::empty(),
                std::ptr::null_mut(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: (u8, u8, u8) = (0, 0, 0);
    const WHITE: (u8, u8, u8) = (255, 255, 255);

    #[test]
    fn window_theme_counts_before_the_system() {
        use ColorScheme::{Dark, Light};
        for (theme, background, system, expected) in [
            (WindowTheme::Light, BLACK, Dark, Light),
            (WindowTheme::Dark, WHITE, Light, Dark),
            (WindowTheme::Auto, WHITE, Dark, Light),
            (WindowTheme::Auto, BLACK, Light, Dark),
            (WindowTheme::System, BLACK, Light, Light),
            (WindowTheme::System, WHITE, Dark, Dark),
            (WindowTheme::Ghostty, WHITE, Dark, Dark),
        ] {
            assert_eq!(
                color_scheme(theme, background, system),
                expected,
                "{theme:?}"
            );
        }
    }
}
