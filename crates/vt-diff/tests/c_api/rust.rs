//! The sessions on this engine, through its version of the C API.

mod c {
    pub use libghostty_vt::ffi::*;
}

#[path = "sessions.rs"]
pub mod sessions;
