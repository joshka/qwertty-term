//! Engine features that libghostty 1.1.0 has no API for.
//!
//! Nothing here exists in libghostty-rs, so a program that uses this module cannot switch back to it.
//! That is why the module needs the `extra` Cargo feature.
//!
//! # Glyphs
//!
//! [`Terminal::enable_glyph_protocol`] lets programs register outlines for private use codepoints,
//! and tells them that the terminal draws those. Only turn it on if you do: look up the codepoints of
//! each cell with [`Terminal::registered_glyph`], and draw the outline in place of the font's glyph.
//!
//! # Kitty notifications
//!
//! [`Terminal::take_kitty_notifications`] returns each sequence of the [Kitty notification protocol]
//! as the program sent it. You put the parts of a notification together, and answer the program:
//!
//! ```
//! use libghostty_vt::{Terminal, extra::notification::NotificationPayload};
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut terminal = Terminal::new(80, 24)?;
//! terminal.enable_kitty_notifications(true);
//! terminal.vt_write(b"\x1b]99;i=build:d=0;Build\x1b\\\x1b]99;i=build:p=body;Finished\x1b\\");
//! let (mut title, mut body) = (String::new(), String::new());
//! for part in terminal.take_kitty_notifications() {
//!     // Keep the text of each `part.id()` apart, and decode base64 if `part.encoded()`.
//!     match part.payload_type() {
//!         NotificationPayload::Title => title += &part.payload,
//!         NotificationPayload::Body => body += &part.payload,
//!         _ => {}
//!     }
//!     if part.done() {
//!         assert_eq!((&*title, &*body), ("Build", "Finished"));
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # tmux control mode
//!
//! `tmux -CC` sends the windows and panes of a session instead of drawing them. A [`tmux::Viewer`]
//! keeps track of them, with a terminal for each pane:
//!
//! ```
//! use libghostty_vt::{RenderState, Terminal, extra::lend_pane};
//! use libghostty_vt::extra::tmux::{Notification, viewer::Action};
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut terminal = Terminal::new(80, 24)?;
//! terminal.enable_tmux(true);
//! let mut render = RenderState::new()?;
//! let mut viewer = None;
//!
//! // After each write:
//! # terminal.vt_write(b"\x1bP1000p");
//! for notification in terminal.take_tmux_notifications() {
//!     if notification == Notification::Enter {
//!         viewer = Some(terminal.tmux_viewer());
//!     }
//!     let Some(session) = &mut viewer else { continue };
//!     for action in session.next(notification) {
//!         match action {
//!             Action::Command(_bytes) => { /* Write the bytes to tmux. */ }
//!             Action::Exit => { /* Drop the viewer. */ }
//!             _ => {}
//!         }
//!     }
//! }
//!
//! // To draw a window:
//! if let Some(session) = &mut viewer {
//!     let window = session.windows().first().map_or(0, |window| window.id);
//!     for rect in session.pane_rects(window) {
//!         let Some(pane) = session.pane_mut(rect.pane_id) else { continue };
//!         lend_pane(pane, |terminal| render.update(terminal).map(|_frame| { /* Draw it. */ }))??;
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! [Kitty notification protocol]: https://sw.kovidgoyal.net/kitty/desktop-notifications/

use crate::Terminal;
use crate::ffi::extra;

#[doc(inline)]
pub use qwertty_term_vt::{apc::glyph, tmux};

/// A part of a Kitty notification, and what its fields hold.
pub mod notification {
    #[doc(inline)]
    pub use qwertty_term_vt::osc::{
        KittyDesktopNotification, NotificationAction, NotificationOccasion, NotificationPayload,
        NotificationUrgency, Terminator,
    };
}

/// Registered glyphs. See the [module documentation](crate::extra).
impl Terminal<'_> {
    /// The outline that a program registered for a codepoint.
    #[must_use]
    pub fn registered_glyph(&self, codepoint: char) -> Option<&glyph::Entry> {
        extra::glossary(self).get(codepoint.into())
    }

    /// A number that changes whenever the registered glyphs may have changed.
    ///
    /// Cells that show a registered glyph are not marked dirty when its outline changes, so drop
    /// cached drawings and draw every row again when this differs from the last frame.
    #[must_use]
    pub fn glyph_generation(&self) -> u64 {
        extra::glossary(self).generation()
    }
}

/// Kitty notifications. See the [module documentation](crate::extra).
impl Terminal<'_> {
    /// Collect notifications that programs send with OSC 99. Off by default, and then they are
    /// dropped. Those sent with OSC 9 or OSC 777 are an [effect](crate::effect) instead.
    pub fn enable_kitty_notifications(&mut self, enabled: bool) {
        extra::extras(self).notifications.set(enabled);
    }

    /// Take the sequences that programs sent since the last call, oldest first.
    ///
    /// They are kept until they are taken, so take them after every write while they are enabled.
    #[must_use]
    pub fn take_kitty_notifications(&mut self) -> Vec<notification::KittyDesktopNotification> {
        extra::extras(self).notification_events.take()
    }
}

/// tmux control mode. See the [module documentation](crate::extra).
impl Terminal<'_> {
    /// Collect what tmux says in control mode. Off by default, and then it is dropped.
    pub fn enable_tmux(&mut self, enabled: bool) {
        extra::extras(self).tmux.set(enabled);
    }

    /// Take what tmux said since the last call, oldest first.
    ///
    /// Notifications are kept until they are taken, so take them after every write.
    #[must_use]
    pub fn take_tmux_notifications(&mut self) -> Vec<tmux::Notification> {
        extra::extras(self).tmux_events.take()
    }

    /// Start keeping track of a tmux session, on [`tmux::Notification::Enter`]. Panes get the
    /// colors that this terminal has now.
    #[must_use]
    pub fn tmux_viewer(&mut self) -> tmux::Viewer {
        extra::with_handler(self, |handler| {
            tmux::Viewer::new(handler.terminal.colors.clone())
        })
    }
}

/// Use the terminal of a tmux pane like any other, for example to draw it.
///
/// Nothing that refers to the terminal survives the call: a selection gesture in it, for example, is
/// reset. The terminal is lent out read-only, so it can't be searched.
///
/// # Errors
///
/// Fails if no terminal handle can be made.
pub fn lend_pane<R>(
    pane: &mut tmux::viewer::Pane,
    run: impl FnOnce(&Terminal<'_>) -> R,
) -> crate::error::Result<R> {
    extra::lend(pane.terminal_mut(), run)
}
