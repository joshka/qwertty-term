//! tmux protocol support (control mode). Port of `terminal/tmux/`
//! (Ghostty `2da015cd6`). See ADR 004.
//!
//! - [`control`] parses what tmux sends into [`Notification`]s.
//! - [`layout`] parses window layouts, and [`output`] format variables.
//! - [`viewer`] keeps the windows and panes of a session, with a terminal for each pane, and says
//!   which commands to send. It has no UI: an app maps its windows and panes to tabs and splits.
//!
//! The control mode bytes arrive in a DCS (`crate::dcs`). Take the notifications after each write
//! with `stream::TerminalHandler::take_tmux_notifications`.

pub mod control;
pub mod layout;
pub mod output;
pub mod viewer;

pub use control::{BufferOverflow, ControlParser, Notification, unescape_output};
pub use layout::{Checksum, Content, Layout};
pub use output::{Value, ValueKind, Variable};
pub use viewer::Viewer;

// NOTE: both `layout` and `output` define a `ParseError`; neither is re-exported
// here to avoid a name collision — use `layout::ParseError` / `output::ParseError`.
// (`layout::ParseError` was exported as `tmux::ParseError` in slice 2; that alias
// is intentionally dropped now that a second `ParseError` exists.)
