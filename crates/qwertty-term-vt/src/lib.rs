//! Terminal emulation core, ported from Ghostty (`~/local/ghostty/src/terminal/`).
//!
//! This crate is the crown jewel of the rewrite: parser, stream handler, terminal state
//! machine, screen, and the page-based scrollback memory model. It stays dependency-light,
//! sync, and runtime-free so it can be embedded, fuzzed, and published independently.
//!
//! Port order and design constraints are defined in `docs/rewrite-prompt.md` (Phase 1).
//! The Zig source is the spec; every ported module ports its inline tests.

pub mod apc;
pub(crate) mod base64_stream;
pub mod charsets;
pub mod clipboard;
pub mod color;
pub mod compress;
pub mod csi;
pub mod dcs;
pub mod dnd;
pub mod formatter;
pub mod grid_ref;
pub mod highlight;
#[doc(hidden)]
pub mod inspect;
pub mod kitty;
pub mod log;
pub mod modes;
pub mod osc;
pub mod page;
pub mod pagelist;
pub(crate) mod parse_int;
pub mod parser;
pub mod paste;
pub mod point;
pub mod random;
#[doc(hidden)]
pub mod raw_pin;
pub mod render;
pub mod screen;
pub mod search;
pub mod sgr;
pub mod snapshot;
pub mod snapshot_format;
pub mod stream;
pub mod tabstops;
pub mod terminal;
pub mod terminfo;
pub mod tmux;
pub mod unicode;
pub mod utf8_decoder;

/// Crate version, exposed for the differential harness's report headers.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
