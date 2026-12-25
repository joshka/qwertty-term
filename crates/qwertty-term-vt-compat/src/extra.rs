//! Engine features that libghostty 1.1.0 has no API for.
//!
//! Nothing here exists in libghostty-rs, so a program that uses this module cannot switch back to it.
//! That is why the module needs the `extra` Cargo feature.
//!
//! Events wait until you take them. Each kind has a list of up to 64 MiB, and then the oldest ones
//! are dropped.
//!
//! # Drag and drop
//!
//! Programs ask for drops, and offer drags, with the [Kitty drag and drop protocol]. Turn on the
//! direction you can handle, and take the events after each write:
//!
//! ```
//! use qwertty_term_vt_compat::{Terminal, extra::dnd::{DropEvent, DropInput, Motion, Operations}};
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut terminal = Terminal::new(80, 24)?;
//! terminal.enable_drops(true);
//!
//! // The program accepts dropped text.
//! terminal.vt_write(b"\x1b]72;t=a;text/plain\x1b\\");
//! let events = terminal.take_drop_events();
//! assert!(matches!(events[..], [DropEvent::Registration { accepting: true, .. }]));
//!
//! // The user drops something. The program then asks for its data with a `DataRequest` event.
//! let motion = Motion {
//!     operations: Operations { copy: true, r#move: false },
//!     mimes: vec![b"text/plain".to_vec()],
//!     ..Motion::default()
//! };
//! assert!(terminal.drop_input(DropInput::Drop(motion)).is_ok());
//! # Ok(())
//! # }
//! ```
//!
//! What the terminal sends to the program goes through [`OnPtyWrite`](crate::effect::OnPtyWrite).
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
//! use qwertty_term_vt_compat::{Terminal, extra::notification::NotificationPayload};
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
//! use qwertty_term_vt_compat::{RenderState, Terminal, extra::lend_pane};
//! use qwertty_term_vt_compat::extra::tmux::{Notification, viewer::Action};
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
//! [Kitty drag and drop protocol]: https://sw.kovidgoyal.net/kitty/dnd-protocol/
//! [Kitty notification protocol]: https://sw.kovidgoyal.net/kitty/desktop-notifications/

use crate::Terminal;
use crate::ffi::extra;

#[doc(inline)]
pub use qwertty_term_vt::{apc::glyph, dnd, tmux};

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

/// Drag and drop. See the [module documentation](crate::extra).
impl Terminal<'_> {
    /// Let programs ask for drops. Off by default, and then programs are not answered.
    pub fn enable_drops(&mut self, enabled: bool) {
        extra::extras(self).drops.set(enabled);
    }

    /// Let programs offer drags. Off by default, and then programs are told that it is not
    /// supported.
    pub fn enable_drags(&mut self, enabled: bool) {
        extra::extras(self).drags.set(enabled);
    }

    /// Set how much data a program may send for a drag.
    pub fn set_drag_limits(&mut self, limits: dnd::Limits) {
        extra::with_handler(self, |handler| handler.terminal.dnd_limits = limits);
    }

    /// Take what programs asked for about drops since the last call, oldest first.
    ///
    /// Take them after every write while drops are enabled.
    #[must_use]
    pub fn take_drop_events(&mut self) -> Vec<dnd::DropEvent> {
        extra::extras(self).drop_events.take()
    }

    /// Take what programs asked for about drags since the last call, oldest first.
    ///
    /// Take them after every write while drags are enabled.
    #[must_use]
    pub fn take_drag_events(&mut self) -> Vec<dnd::DragEvent> {
        extra::extras(self).drag_events.take()
    }

    /// Tell the program about something dragged over or dropped on the terminal, or send it the data
    /// that it asked for.
    ///
    /// # Errors
    ///
    /// Returns [`dnd::InputError::Inactive`] if the program does not accept drops. Paste the text
    /// instead.
    pub fn drop_input(&mut self, input: dnd::DropInput) -> Result<(), dnd::InputError> {
        extra::with_handler(self, |handler| handler.drop_input(input))
    }

    /// Tell the program how its drag is going, or that the user wants to start one.
    ///
    /// # Errors
    ///
    /// Returns [`dnd::InputError::Inactive`] if the program does not offer drags.
    pub fn drag_input(&mut self, input: dnd::DragInput) -> Result<(), dnd::InputError> {
        extra::with_handler(self, |handler| handler.drag_input(input))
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
    /// Take them after every write while they are enabled.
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
    /// Take them after every write. If you don't, the oldest are dropped at some point, and a
    /// [`tmux::Viewer`] that misses some shows the wrong thing.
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
