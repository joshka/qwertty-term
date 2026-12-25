//! Differential-testing harness for the Ghostty Rust rewrite.
//!
//! Feeds identical byte streams to (a) the Zig-built `libghostty-vt`
//! reference terminal and (b) the pure-Rust `qwertty-term-vt` port, then diffs
//! observable state (screen text, cursor). The [`Oracle`] trait is the
//! common interface both sides implement.
//!
//! The reference side requires the `reference` cargo feature and the
//! Zig-built static library; see the crate README.

#[cfg(feature = "reference")]
pub mod encoders;
mod esc;
mod format;
mod input;
pub use esc::{decode_escaped_stream, encode_escaped_stream};

pub mod case;
#[cfg(feature = "reference")]
pub use case::compare;
pub use case::{Case, Difference, Engine, Step, WriteStop, run_rust, shrink};

mod setting;
pub use setting::{Key, Setting};
mod state;
pub use state::{Aspect, State};

pub mod generate;
pub mod ratchet;
pub mod suites;

mod oracle;
pub use oracle::{CursorPos, Oracle, ScreenDump, TermState, normalize_screen_text};

mod rust_engine;
pub use rust_engine::{RustTerminal, set_log};

#[cfg(feature = "reference")]
pub mod ffi;

mod hidden;
#[cfg(feature = "reference")]
mod reference;
mod render;
#[cfg(feature = "reference")]
mod restored;
mod view;
#[cfg(feature = "reference")]
pub use reference::ReferenceTerminal;
