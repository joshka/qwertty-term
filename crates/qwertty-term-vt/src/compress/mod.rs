//! Cold scrollback compression, ported from terminal/compress.
pub(crate) mod lz4;
pub(crate) mod mem;
pub use mem::can_reclaim;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionMode {
    Incremental,
    Full,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionResult {
    Unsupported,
    Pending,
    Complete,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    pub pages: usize,
    pub virtual_bytes: usize,
    pub resident_bytes: usize,
    pub compressed_pages: usize,
    pub compressed_bytes: usize,
}
