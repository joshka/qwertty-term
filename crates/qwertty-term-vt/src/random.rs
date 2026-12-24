//! The source of secure random bytes, used for one-time clipboard passwords.
//!
//! Port of `random_secure` in `src/terminal/sys.zig` at `vt-1.1.0`.

use std::sync::RwLock;

/// No secure random bytes are available.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntropyUnavailable;

impl std::fmt::Display for EntropyUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no secure random bytes are available")
    }
}

impl std::error::Error for EntropyUnavailable {}

/// Fills a zeroed buffer with cryptographically secure random bytes.
pub type RandomSource = fn(&mut [u8]) -> Result<(), EntropyUnavailable>;

static SOURCE: RwLock<Option<RandomSource>> = RwLock::new(None);

/// Replace the operating system's random source for the whole process. `None`
/// goes back to it. Use this on platforms where the crate has no source.
///
/// If the source fails, so does the operation that needed it. Nothing falls
/// back to weaker randomness.
pub fn set_random_source(source: Option<RandomSource>) {
    *SOURCE.write().unwrap_or_else(|e| e.into_inner()) = source;
}

pub(crate) fn fill(buffer: &mut [u8]) -> Result<(), EntropyUnavailable> {
    let source = *SOURCE.read().unwrap_or_else(|e| e.into_inner());
    source.unwrap_or(platform)(buffer)
}

#[cfg(any(unix, windows))]
fn platform(buffer: &mut [u8]) -> Result<(), EntropyUnavailable> {
    getrandom::fill(buffer).map_err(|_| EntropyUnavailable)
}

#[cfg(not(any(unix, windows)))]
fn platform(_: &mut [u8]) -> Result<(), EntropyUnavailable> {
    Err(EntropyUnavailable)
}
