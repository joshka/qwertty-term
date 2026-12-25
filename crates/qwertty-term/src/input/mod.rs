//! Input path: macOS keycode mapping, key translation/encoding, and IME preedit
//! state. Lifted from the R5 spike (`spikes/appkit-input/`) into production form.
//!
//! - [`keymap`]: macOS native keycode → `qwertty_term_input::key::Key`.
//! - [`translate`]: raw `NSEvent` data → `KeyEvent` → encoded PTY bytes, plus
//!   option-as-alt handling.
//! - [`events`]: which key events a macOS event becomes.
//! - [`preedit`]: the `NSTextInputClient` marked-text state machine.
//! - [`surrogates`]: joins characters that Unicode Hex Input sends in two halves.
//!
//! All of them are AppKit-free and unit-tested here; the macOS `NSView` that feeds
//! them lives in [`crate::view`].

pub mod events;
pub mod keymap;
pub mod mouse;
pub mod preedit;
pub mod surrogates;
pub mod translate;
