//! Asking before the app quits while programs run.

use super::*;

use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSAlertStyle};

/// Whether macOS quits the app for a shutdown, a restart or a logout, given the `why?` of the quit
/// event. We don't hold those up (upstream `applicationShouldTerminate`).
fn is_session_end(reason: Option<u32>) -> bool {
    // kAEShutDown, kAERestart and kAEReallyLogOut
    const REASONS: [&[u8; 4]; 3] = [b"shut", b"rest", b"rlgo"];
    reason.is_some_and(|reason| REASONS.iter().any(|r| u32::from_be_bytes(**r) == reason))
}

/// The `why?` of the Apple event being handled, if there is one.
fn quit_reason() -> Option<u32> {
    let keyword = u32::from_be_bytes(*b"why?");
    // SAFETY: these are the documented signatures, a descriptor is an object, and `AEKeyword` and
    // `OSType` are 32-bit integers. This runs on the main thread, which handles Apple events.
    unsafe {
        let manager: Retained<AnyObject> =
            msg_send![objc2::class!(NSAppleEventManager), sharedAppleEventManager];
        let event: Option<Retained<AnyObject>> = msg_send![&manager, currentAppleEvent];
        let why: Option<Retained<AnyObject>> =
            msg_send![&event?, attributeDescriptorForKeyword: keyword];
        Some(msg_send![&why?, typeCodeValue])
    }
}

impl Controller {
    /// The tabs and the quick terminal, if quitting would kill a program that runs in them.
    ///
    /// Tabs of a `tmux -CC` session are left out, since their programs live on in tmux. The surface
    /// that runs `tmux -CC` counts like any other program.
    pub(super) fn tabs_to_confirm_quit(&self) -> Vec<TabId> {
        let mut tabs: Vec<TabId> = self.0.borrow().tabs.keys().copied().collect();
        tabs.sort_by_key(|tab| tab.0);
        tabs.retain(|&tab| !self.is_tmux_managed_tab(tab) && self.tab_needs_confirm_close(tab));
        tabs
    }

    /// Whether the app may quit now. Asks if programs run, as `confirm-close-surface` says.
    pub(super) fn confirm_quit(&self) -> bool {
        if is_session_end(quit_reason()) {
            return true;
        }
        let tabs = self.tabs_to_confirm_quit();
        if tabs.is_empty() {
            return true;
        }
        if let Some(answer) = self.0.borrow().close_confirm_hook {
            return answer;
        }
        let mtm = self.0.borrow().mtm;
        if !background_mode() {
            // A quit from the Dock would otherwise open the alert behind other apps.
            NSApplication::sharedApplication(mtm).activate();
        }
        if let [_] = tabs[..] {
            return confirm_quit_one(mtm);
        }
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(&format!(
            "You have {} windows with running processes. Do you want to review these windows \
             before quitting?",
            tabs.len()
        )));
        alert.setInformativeText(&NSString::from_str(
            "If you don't review your windows, any running processes will be terminated.",
        ));
        for title in ["Review Windows…", "Terminate Processes", "Cancel"] {
            alert.addButtonWithTitle(&NSString::from_str(title));
        }
        match alert.runModal() {
            answer if answer == NSAlertFirstButtonReturn => self.review_tabs(&tabs, mtm),
            answer => answer == NSAlertSecondButtonReturn,
        }
    }

    /// Show each tab and ask about it. Closes those that may go, and stops at the first that may
    /// not. Returns whether the app may quit.
    fn review_tabs(&self, tabs: &[TabId], mtm: MainThreadMarker) -> bool {
        for &tab in tabs {
            // The program may have ended while another alert was open.
            if !self.tab_needs_confirm_close(tab) {
                continue;
            }
            let window = self.0.borrow().tabs.get(&tab).map(|t| t.window.clone());
            if let Some(window) = window {
                window.makeKeyAndOrderFront(None);
            }
            if !confirm_quit_one(mtm) {
                return false;
            }
            self.close_tab(tab);
        }
        true
    }
}

/// Ask whether to quit although a program runs in one window.
fn confirm_quit_one(mtm: MainThreadMarker) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str("Quit qwertty-term?"));
    alert.setInformativeText(&NSString::from_str(
        "The terminal still has a running process. If you quit, the process will be killed.",
    ));
    for title in ["Terminate", "Cancel"] {
        alert.addButtonWithTitle(&NSString::from_str(title));
    }
    alert.runModal() == NSAlertFirstButtonReturn
}

#[cfg(test)]
mod tests {
    use super::{is_session_end, quit_reason};

    #[test]
    fn shutdown_restart_and_logout_are_not_held_up() {
        for reason in [0x7368_7574, 0x7265_7374, 0x726c_676f] {
            assert!(is_session_end(Some(reason)));
        }
        // Cmd-Q has no reason, and "quit all" (`quia`) is a normal quit.
        assert!(!is_session_end(None));
        assert!(!is_session_end(Some(u32::from_be_bytes(*b"quia"))));
    }

    #[test]
    fn there_is_no_reason_outside_an_apple_event() {
        assert_eq!(quit_reason(), None);
    }
}
