//! Kitty graphics image loading (port of `graphics_image.zig`, commit `58deb5fb9`).
//!
//! [`LoadingImage`] assembles a transmitted image from one or more chunks across the several
//! transmission mediums (direct / file / temporary-file / shared-memory), handling base64
//! (done upstream by the [`command`](super::command) parser), zlib decompression, and PNG
//! decode. [`Image`] is the completed, fully-decoded raw-pixel result.
//!
//! [`Decoder`] handles zlib with an optional PNG callback. Embedders can provide their own
//! [`ImageDecoder`] or use [`NoDecoder`] to disable these formats. File access
//! is opt-in through [`Limits`].

use std::path::Path;
use std::sync::Arc;

use super::command::{self, Compression, Format, Medium, Transmission};
use crate::log::Log;
use crate::pagelist::Pin;

/// Maximum width or height of an image. Taken directly from kitty.
pub const MAX_DIMENSION: u32 = 10000;

/// Maximum size in bytes, taken from kitty (400MB).
pub const MAX_SIZE: usize = 400 * 1024 * 1024;

/// Errors image loading can produce. Port of `Image.Error` plus the loading-path errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InsufficientData,
    InvalidData,
    DecompressionFailed,
    DimensionsRequired,
    DimensionsTooLarge,
    FilePathTooLong,
    TemporaryFileNotInTempDir,
    TemporaryFileNotNamedCorrectly,
    UnsupportedFormat,
    UnsupportedMedium,
    UnsupportedDepth,
    OutOfMemory,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

/// The result of decoding a PNG: raw RGBA pixels plus dimensions. Port of the `decode_png`
/// result struct in `sys.zig`.
pub struct DecodedPng {
    pub width: u32,
    pub height: u32,
    /// RGBA pixel data (`width * height * 4` bytes).
    pub data: Vec<u8>,
}

/// The codec seam: supplies zlib inflation and PNG decode to [`LoadingImage::complete`].
///
/// Implementations must bound temporary allocations and decoded output to [`MAX_SIZE`].
pub trait ImageDecoder {
    /// Inflate zlib-compressed data. `None` means zlib is unsupported by this decoder.
    fn inflate_zlib(&self, data: &[u8], max_size: usize) -> Option<Result<Vec<u8>, Error>>;

    /// Decode PNG bytes to RGBA. `None` means PNG decode is unsupported (mirrors
    /// `sys.decode_png == null`), which makes non-direct PNG transmits fail up front.
    fn decode_png(&self, data: &[u8]) -> Option<Result<DecodedPng, Error>>;

    /// Whether this decoder can decode PNGs. Mirrors upstream's `sys.decode_png != null`
    /// check, letting non-direct PNG transmits fail up front before buffering.
    fn supports_png(&self) -> bool;
}

/// An [`ImageDecoder`] that supports nothing. Zlib payloads and PNGs will fail. Use this when
/// no codec crate is linked. Mirrors upstream's null `sys.decode_png` (and here also no zlib).
pub struct NoDecoder;

impl ImageDecoder for NoDecoder {
    fn inflate_zlib(&self, _data: &[u8], _max_size: usize) -> Option<Result<Vec<u8>, Error>> {
        None
    }
    fn decode_png(&self, _data: &[u8]) -> Option<Result<DecodedPng, Error>> {
        None
    }
    fn supports_png(&self) -> bool {
        false
    }
}

/// Embedder-provided PNG decoder. The decoder must limit its allocations to [`MAX_SIZE`].
pub type PngDecoder = fn(&[u8]) -> Result<DecodedPng, Error>;

/// Zlib with an optional PNG decoder. The default matches libghostty's null PNG hook.
#[derive(Default)]
pub struct Decoder(pub Option<PngDecoder>);

impl ImageDecoder for Decoder {
    fn inflate_zlib(&self, data: &[u8], max_size: usize) -> Option<Result<Vec<u8>, Error>> {
        Some(inflate(data, max_size))
    }

    fn supports_png(&self) -> bool {
        self.0.is_some()
    }

    fn decode_png(&self, data: &[u8]) -> Option<Result<DecodedPng, Error>> {
        self.0.map(|decode| decode(data))
    }
}

fn inflate(data: &[u8], max_size: usize) -> Result<Vec<u8>, Error> {
    use flate2::{Decompress, FlushDecompress, Status};

    let mut decoder = Decompress::new(true);
    let mut output = Vec::new();
    let mut chunk = [0; 16 * 1024];
    loop {
        let start = decoder.total_in() as usize;
        let status = decoder
            .decompress(&data[start..], &mut chunk, FlushDecompress::None)
            .map_err(|_| Error::DecompressionFailed)?;
        let len = decoder.total_out() as usize;
        if len > max_size
            || (len == output.len()
                && decoder.total_in() as usize == start
                && status != Status::StreamEnd)
        {
            return Err(Error::DecompressionFailed);
        }
        let written = len - output.len();
        output
            .try_reserve(written)
            .map_err(|_| Error::OutOfMemory)?;
        output.extend_from_slice(&chunk[..written]);
        if status == Status::StreamEnd {
            // Wuffs requires a single stream consuming the entire payload.
            if decoder.total_in() as usize != data.len() {
                return Err(Error::DecompressionFailed);
            }
            return Ok(output);
        }
    }
}

/// Bounded PNG decoder for embedders that enable PNG support.
pub fn decode_png(data: &[u8]) -> Result<DecodedPng, Error> {
    decode_png_limited(data, MAX_SIZE)
}

fn decode_png_limited(data: &[u8], limit: usize) -> Result<DecodedPng, Error> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    // Reject oversize IHDRs before the decoder or caller allocates a frame.
    let header = decoder.read_header_info().map_err(|_| Error::InvalidData)?;
    let (width, height) = (header.width, header.height);
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|&bytes| bytes <= limit)
        .ok_or(Error::InvalidData)?;
    decoder.set_limits(png::Limits { bytes: limit - len });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let mut reader = decoder.read_info().map_err(|_| Error::InvalidData)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(len)
        .map_err(|_| Error::OutOfMemory)?;
    pixels.resize(len, 0);
    let info = reader
        .next_frame(&mut pixels)
        .map_err(|_| Error::InvalidData)?;
    if info.width != width || info.height != height || info.bit_depth != png::BitDepth::Eight {
        return Err(Error::InvalidData);
    }

    // Expand in reverse so interlaced and ordinary images need only one canvas.
    let channels = info.color_type.samples();
    if channels != 4 {
        for i in (0..len / 4).rev() {
            let src = &pixels[i * channels..];
            let rgba = match info.color_type {
                png::ColorType::Rgb => [src[0], src[1], src[2], 255],
                png::ColorType::Grayscale => [src[0], src[0], src[0], 255],
                png::ColorType::GrayscaleAlpha => [src[0], src[0], src[0], src[1]],
                _ => return Err(Error::InvalidData),
            };
            pixels[i * 4..][..4].copy_from_slice(&rgba);
        }
    }
    Ok(DecodedPng {
        width,
        height,
        data: pixels,
    })
}

/// The limits of the kitty graphics protocol we should allow. Restricts transmission mediums
/// for resource/security reasons. Port of `LoadingImage.Limits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub file: bool,
    /// Enables temporary files in this directory and the protocol’s built-in locations.
    pub temporary_directory: Option<Arc<Path>>,
    pub shared_memory: bool,
}

impl Limits {
    /// Permit all media using the supplied host temporary directory.
    pub fn all_with_temp_dir(directory: impl Into<Arc<Path>>) -> Self {
        Self {
            file: true,
            temporary_directory: Some(directory.into()),
            shared_memory: true,
        }
    }

    /// Only the direct medium permitted (direct is always allowed regardless). Port of
    /// `Limits.direct`.
    pub const DIRECT: Limits = Limits {
        file: false,
        temporary_directory: None,
        shared_memory: false,
    };
}

/// Parameters retained while a frame arrives in multiple chunks.
#[derive(Debug, Clone, Copy)]
pub struct FrameContext {
    pub cmd: command::AnimationFrameLoading,
    pub image_generation: u64,
}

/// An image that is still being loaded. Initialize with [`LoadingImage::init`] on the first
/// chunk, [`LoadingImage::add_data`] for subsequent chunks, then [`LoadingImage::complete`].
/// Port of `graphics_image.LoadingImage`.
#[derive(Debug)]
pub struct LoadingImage {
    /// The in-progress image; metadata comes from the first chunk.
    pub image: Image,
    /// The data being built up (still compressed/encoded until `complete`).
    pub data: Vec<u8>,
    /// Non-null for a transmit-and-display so we display after loading.
    pub display: Option<command::Display>,
    /// Quiet setting from the initial load command.
    pub quiet: command::Quiet,
    /// Preserve initial identifiers even for errors on later chunks.
    pub response: command::Response,
    pub frame: Option<FrameContext>,
}

impl LoadingImage {
    /// Initialize a chunked image from the first transmission chunk. Port of
    /// `LoadingImage.init`.
    ///
    /// The `read_medium` closure loads path-based mediums (file/temporary-file/shared-memory);
    /// it is the Rust seam for the OS-touching parts of upstream's `readFile`/`readSharedMemory`
    /// (which belong to the exec/integration layer). For the direct medium it is never called.
    pub fn init(
        cmd: &command::Command,
        limits: &Limits,
        decoder: &dyn ImageDecoder,
        read_medium: impl FnOnce(command::Medium, Transmission, &[u8]) -> Result<Vec<u8>, Error>,
    ) -> Result<LoadingImage, Error> {
        Self::init_with_log(Log::none(), cmd, limits, decoder, read_medium)
    }

    pub(super) fn init_with_log(
        log: &Log,
        cmd: &command::Command,
        limits: &Limits,
        decoder: &dyn ImageDecoder,
        read_medium: impl FnOnce(command::Medium, Transmission, &[u8]) -> Result<Vec<u8>, Error>,
    ) -> Result<LoadingImage, Error> {
        let t = cmd.transmission().ok_or(Error::InvalidData)?;
        if t.format_unknown {
            return Err(Error::UnsupportedFormat);
        }
        let mut result = LoadingImage {
            image: Image {
                id: t.image_id,
                number: t.image_number,
                width: t.width,
                height: t.height,
                compression: t.compression,
                format: t.format,
                transient: t.usage.transient,
                ..Image::default()
            },
            data: Vec::new(),
            display: cmd.display(),
            quiet: cmd.quiet,
            response: command::Response {
                id: t.image_id,
                image_number: t.image_number,
                placement_id: t.placement_id,
                ..Default::default()
            },
            frame: None,
        };

        // Direct medium: the chunk is added directly (base64 already decoded by the parser).
        if t.medium == command::Medium::Direct {
            result.add_data_with_log(&cmd.data, log)?;
            return Ok(result);
        }

        // Verify capabilities and limits.
        // Special-case: no PNG decoder and a PNG format — fail up front rather than buffering.
        if t.format == Format::Png && !decoder.supports_png() {
            return Err(Error::UnsupportedMedium);
        }
        match t.medium {
            command::Medium::Direct => unreachable!(),
            command::Medium::File => {
                if !limits.file {
                    return Err(Error::UnsupportedMedium);
                }
            }
            command::Medium::TemporaryFile => {
                if limits.temporary_directory.is_none() {
                    return Err(Error::UnsupportedMedium);
                }
            }
            command::Medium::SharedMemory => {
                if !limits.shared_memory {
                    return Err(Error::UnsupportedMedium);
                }
            }
        }

        if cmd.data.contains(&0) {
            warn(log, format_args!("invalid image path: BadPathName"));
            return Err(Error::InvalidData);
        }
        if t.medium == Medium::SharedMemory && !valid_shared_memory_name(&cmd.data, NAME_MAX) {
            warn(log, format_args!("invalid shared memory name"));
            return Err(Error::InvalidData);
        }
        // The reader owns path resolution, validation and unlinking. Enforce
        // the payload limit and exact S even for an embedder's custom reader.
        let data = read_medium(t.medium, t, &cmd.data)?;
        if data.len() > MAX_SIZE || (t.size != 0 && data.len() != t.size as usize) {
            return Err(Error::InvalidData);
        }
        result.data = data;
        Ok(result)
    }

    /// Adds a chunk of data (the `m` continuation parameter). Port of `LoadingImage.addData`.
    pub fn add_data(&mut self, data: &[u8]) -> Result<(), Error> {
        self.add_data_with_log(data, Log::none())
    }

    pub(super) fn add_data_with_log(&mut self, data: &[u8], log: &Log) -> Result<(), Error> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > MAX_SIZE.saturating_sub(self.data.len()) {
            warn(
                log,
                format_args!("image data too large max_size={MAX_SIZE}"),
            );
            return Err(Error::InvalidData);
        }
        self.data
            .try_reserve(data.len())
            .map_err(|_| Error::OutOfMemory)?;
        self.data.extend_from_slice(data);
        Ok(())
    }

    /// Complete the chunked image, returning a finished [`Image`]. Port of
    /// `LoadingImage.complete`.
    pub fn complete(&mut self, decoder: &dyn ImageDecoder) -> Result<Image, Error> {
        self.complete_with_log(decoder, Log::none())
    }

    pub(super) fn complete_with_log(
        &mut self,
        decoder: &dyn ImageDecoder,
        log: &Log,
    ) -> Result<Image, Error> {
        // Decompress if compressed.
        if self.image.compression == Compression::ZlibDeflate {
            let inflated = decoder
                .inflate_zlib(&self.data, MAX_SIZE)
                .ok_or(Error::DecompressionFailed)??;
            if inflated.len() > MAX_SIZE {
                return Err(Error::DecompressionFailed);
            }
            self.data = inflated;
            self.image.compression = Compression::None;
        }

        // Decode PNG if needed (updates dimensions, sets format rgba).
        if self.image.format == Format::Png {
            let decoded = decoder
                .decode_png(&self.data)
                .ok_or(Error::UnsupportedFormat)??;
            if decoded.data.len() > MAX_SIZE {
                let size = decoded.data.len();
                warn(
                    log,
                    format_args!("png image too large size={size} max_size={MAX_SIZE}"),
                );
                return Err(Error::InvalidData);
            }
            self.data = decoded.data;
            self.image.width = decoded.width;
            self.image.height = decoded.height;
            self.image.format = Format::Rgba;
        }

        // Validate dimensions.
        if self.image.width == 0 || self.image.height == 0 {
            return Err(Error::DimensionsRequired);
        }
        if self.image.width > MAX_DIMENSION || self.image.height > MAX_DIMENSION {
            return Err(Error::DimensionsTooLarge);
        }

        // Data length must match.
        let bpp = Transmission::format_bpp(self.image.format) as usize;
        let expected_len = self.image.width as usize * self.image.height as usize * bpp;
        // Upstream uses the unscoped logger for these two.
        let actual_len = self.data.len();
        let Image {
            id, width, height, ..
        } = self.image;
        if self.frame.is_some() {
            if actual_len < expected_len {
                log.warn(
                    "",
                    format_args!(
                        "insufficient frame data image id={id} expected_len={expected_len} actual_len={actual_len}"
                    ),
                );
                return Err(Error::InsufficientData);
            }
            self.data.truncate(expected_len);
        } else if actual_len != expected_len {
            log.warn(
                "",
                format_args!(
                    "unexpected length image id={id} width={width} height={height} bpp={bpp} expected_len={expected_len} actual_len={actual_len}"
                ),
            );
            return Err(Error::InvalidData);
        }

        // Move the data into the completed image.
        let mut result = std::mem::take(&mut self.image);
        // The storage budget charges decoded lengths, not spare capacity
        // accumulated during chunk assembly or inflation.
        self.data.shrink_to_fit();
        result.data = std::mem::take(&mut self.data);
        Ok(result)
    }
}

#[cold]
fn warn(log: &Log, message: std::fmt::Arguments<'_>) {
    log.warn(super::LOG_SCOPE, message);
}

/// The longest shared memory name.
const NAME_MAX: usize = 255;

/// An operating system error as Zig names it, for log messages. Names that a
/// program is unlikely to cause are all `Unexpected`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn zig_error(err: &std::io::Error) -> &'static str {
    match err.raw_os_error() {
        Some(libc::ENOENT) => "error.FileNotFound",
        Some(libc::EACCES) => "error.AccessDenied",
        Some(libc::EPERM) => "error.PermissionDenied",
        Some(libc::ENOTDIR) => "error.NotDir",
        Some(libc::EISDIR) => "error.IsDir",
        Some(libc::ELOOP) => "error.SymLinkLoop",
        Some(libc::ENAMETOOLONG) => "error.NameTooLong",
        Some(libc::ENXIO) => "error.NoDevice",
        _ => "error.Unexpected",
    }
}

/// An `errno` as Zig names it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn errno_name(err: &std::io::Error) -> &'static str {
    match err.raw_os_error() {
        Some(libc::ENOENT) => "NOENT",
        Some(libc::EACCES) => "ACCES",
        Some(libc::EPERM) => "PERM",
        Some(libc::EINVAL) => "INVAL",
        Some(libc::ENAMETOOLONG) => "NAMETOOLONG",
        Some(libc::EMFILE) => "MFILE",
        _ => "unknown",
    }
}

/// A POSIX shm object name is not a filesystem path. Pass it through
/// verbatim, including names such as `TEAMID.group/kitty` on macOS.
fn valid_shared_memory_name(name: &[u8], name_max: usize) -> bool {
    !name.is_empty() && name.len() <= name_max && name != b"/" && !name.contains(&0)
}

#[cfg(any(test, target_os = "linux", target_os = "macos"))]
fn shared_memory_range(t: Transmission, size: usize) -> Result<std::ops::Range<usize>, Error> {
    if t.format != Format::Png && (t.width > MAX_DIMENSION || t.height > MAX_DIMENSION) {
        return Err(Error::DimensionsTooLarge);
    }
    let start = t.offset as usize;
    let available = size.checked_sub(start).ok_or(Error::InvalidData)?;
    let len = if t.size != 0 {
        t.size as usize
    } else if t.compression == Compression::None && t.format != Format::Png {
        // A shared-memory object can be page-padded.
        t.width as usize * t.height as usize * Transmission::format_bpp(t.format) as usize
    } else {
        available
    };
    if len > available || len > MAX_SIZE {
        return Err(Error::InvalidData);
    }
    Ok(start..start + len)
}

/// Local media reader for [`LoadingImage::init`]. Only enable these media
/// for trusted clients. The protocol unlinks temporary files and opened
/// shared-memory objects, including names without a leading slash.
pub fn read_medium(medium: Medium, t: Transmission, payload: &[u8]) -> Result<Vec<u8>, Error> {
    read_medium_in(&std::env::temp_dir(), medium, t, payload)
}

/// Like [`read_medium`], with an explicit host temporary directory.
pub fn read_medium_in(
    dir: &Path,
    medium: Medium,
    t: Transmission,
    payload: &[u8],
) -> Result<Vec<u8>, Error> {
    read_medium_with_log(Log::none(), dir, medium, t, payload)
}

pub(super) fn read_medium_with_log(
    log: &Log,
    dir: &Path,
    medium: Medium,
    t: Transmission,
    payload: &[u8],
) -> Result<Vec<u8>, Error> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::fs::{self, File};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if medium == Medium::SharedMemory {
            return read_shared_memory(log, t, payload);
        }
        if !matches!(medium, Medium::File | Medium::TemporaryFile) {
            return Err(Error::UnsupportedMedium);
        }
        let path = Path::new(std::ffi::OsStr::from_bytes(payload));
        // Open first and check the descriptor's path, so a symlink swap
        // cannot redirect the subsequent read. Do not block opening FIFOs.
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .map_err(|err| {
                let err = zig_error(&err);
                warn(log, format_args!("failed to open image file: {err}"));
                Error::InvalidData
            })?;
        let path = opened_path(&file)?;
        let temporary = medium == Medium::TemporaryFile;
        validate_file_path_in(dir, &path, temporary).inspect_err(|err| {
            if *err == Error::InvalidData {
                warn(
                    log,
                    format_args!("failed to validate image file path: error.InvalidData"),
                );
            }
        })?;
        let stat = file.metadata().map_err(|err| {
            let err = zig_error(&err);
            warn(log, format_args!("failed to stat file: {err}"));
            Error::InvalidData
        })?;
        if !stat.is_file() {
            let kind = file_kind(stat.file_type());
            warn(log, format_args!("file is not a regular file kind=.{kind}"));
            return Err(Error::InvalidData);
        }
        let result = read_file(log, file, t);
        if temporary
            && fs::symlink_metadata(&path)
                .is_ok_and(|s| s.dev() == stat.dev() && s.ino() == stat.ino())
        {
            let _ = fs::remove_file(path);
        }
        result
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (log, dir, medium, t, payload);
        Err(Error::UnsupportedMedium)
    }
}

/// The name of `std.Io.File.Kind` for a file that isn't a regular one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn file_kind(kind: std::fs::FileType) -> &'static str {
    use std::os::unix::fs::FileTypeExt;
    match () {
        () if kind.is_dir() => "directory",
        () if kind.is_char_device() => "character_device",
        () if kind.is_block_device() => "block_device",
        () if kind.is_fifo() => "named_pipe",
        () if kind.is_socket() => "unix_domain_socket",
        () => "unknown",
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn opened_path(file: &std::fs::File) -> Result<std::path::PathBuf, Error> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(|_| Error::InvalidData)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = [0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes to this buffer.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, bytes.as_mut_ptr()) } < 0 {
            return Err(Error::InvalidData);
        }
        let path = std::ffi::CStr::from_bytes_until_nul(&bytes).map_err(|_| Error::InvalidData)?;
        Ok(std::ffi::OsStr::from_bytes(path.to_bytes()).into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_file(log: &Log, mut file: std::fs::File, t: Transmission) -> Result<Vec<u8>, Error> {
    use std::io::{Read, Seek, SeekFrom};
    let size = t.size as usize;
    if size > MAX_SIZE {
        return Err(Error::InvalidData);
    }
    file.seek(SeekFrom::Start(t.offset.into()))
        .map_err(|_| Error::InvalidData)?;
    let mut data = Vec::new();
    let limit = if size == 0 { MAX_SIZE + 1 } else { size };
    file.take(limit as u64)
        .read_to_end(&mut data)
        .map_err(|_| {
            warn(
                log,
                format_args!("failed to read image file: error.ReadFailed"),
            );
            Error::InvalidData
        })?;
    if size != 0 && data.len() != size {
        warn(
            log,
            format_args!("failed to read image file: error.EndOfStream"),
        );
        return Err(Error::InvalidData);
    }
    if data.len() > MAX_SIZE {
        warn(log, format_args!("failed to read image file: null"));
        return Err(Error::InvalidData);
    }
    Ok(data)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_shared_memory(log: &Log, t: Transmission, name: &[u8]) -> Result<Vec<u8>, Error> {
    use std::os::fd::FromRawFd;
    if !valid_shared_memory_name(name, NAME_MAX) {
        warn(log, format_args!("invalid shared memory name"));
        return Err(Error::InvalidData);
    }
    let name = std::ffi::CString::new(name).map_err(|_| Error::InvalidData)?;
    // SAFETY: the name is NUL-terminated for both calls. On success shm_open
    // returns a fresh descriptor which we transfer to File exactly once.
    let file = unsafe {
        let fd = libc::shm_open(name.as_ptr(), libc::O_RDONLY, 0);
        if fd < 0 {
            let err = errno_name(&std::io::Error::last_os_error());
            log.write(crate::log::Level::Warning, super::LOG_SCOPE, |m| {
                m.text(format_args!("unable to open shared memory "));
                m.bytes(name.to_bytes());
                m.text(format_args!(": .{err}"));
            });
            return Err(Error::InvalidData);
        }
        libc::shm_unlink(name.as_ptr());
        std::fs::File::from_raw_fd(fd)
    };
    let size = file.metadata().map_err(|_| Error::InvalidData)?.len();
    if size == 0 {
        return Err(Error::InvalidData);
    }
    let range = shared_memory_range(t, usize::try_from(size).map_err(|_| Error::InvalidData)?)?;
    let mut data = Vec::new();
    data.try_reserve_exact(range.len())
        .map_err(|_| Error::OutOfMemory)?;
    data.resize(range.len(), 0);
    #[cfg(target_os = "linux")]
    {
        // Reading directly avoids SIGBUS if another process truncates the object.
        use std::os::unix::fs::FileExt;
        file.read_exact_at(&mut data, range.start as u64)
            .map_err(|_| Error::InvalidData)?;
    }
    #[cfg(target_os = "macos")]
    {
        // Darwin shm descriptors support mmap but cannot be read with pread.
        use std::os::fd::AsRawFd;
        let len = range.end;
        if !data.is_empty() {
            // SAFETY: the mapping is read-only and covers the checked range;
            // the output is separately allocated and exactly range.len() long.
            unsafe {
                let ptr = libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                );
                if ptr == libc::MAP_FAILED {
                    return Err(Error::InvalidData);
                }
                std::ptr::copy_nonoverlapping(
                    ptr.cast::<u8>().add(range.start),
                    data.as_mut_ptr(),
                    data.len(),
                );
                libc::munmap(ptr, len);
            }
        }
    }
    Ok(data)
}

/// Check complete path components, including macOS's canonical /tmp.
pub fn is_path_in_temp_dir(path: &Path) -> bool {
    in_temp_dir(&std::env::temp_dir(), path)
}

pub(super) fn in_temp_dir(dir: &Path, path: &Path) -> bool {
    path.starts_with("/tmp")
        || path.starts_with("/dev/shm")
        || (cfg!(target_os = "macos") && path.starts_with("/private/tmp"))
        || (!dir.as_os_str().is_empty()
            && (path.starts_with(dir)
                || dir.canonicalize().is_ok_and(|real| path.starts_with(real))))
}

/// Validate a canonical path obtained from the open image descriptor.
pub fn validate_file_path(path: &Path, is_temporary: bool) -> Result<(), Error> {
    validate_file_path_in(&std::env::temp_dir(), path, is_temporary)
}

fn validate_file_path_in(dir: &Path, path: &Path, is_temporary: bool) -> Result<(), Error> {
    if path.starts_with("/proc")
        || path.starts_with("/sys")
        || (path.starts_with("/dev") && !path.starts_with("/dev/shm"))
    {
        return Err(Error::InvalidData);
    }
    if is_temporary {
        if !in_temp_dir(dir, path) {
            return Err(Error::TemporaryFileNotInTempDir);
        }
        if !path.to_string_lossy().contains("tty-graphics-protocol") {
            return Err(Error::TemporaryFileNotNamedCorrectly);
        }
    }
    Ok(())
}

/// A fully loaded image. Post-`complete` invariant: `data` is fully-decoded raw pixels,
/// `compression == None`, `format != Png`, and `data.len() == width * height * bpp`. Port of
/// `graphics_image.Image`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub id: u32,
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub format: Format,
    pub compression: Compression,
    pub data: Vec<u8>,
    /// If set, the decoded byte count reserved for the missing base pixels.
    pub pending_len: Option<usize>,
    pub animation: Option<Box<super::animation::Animation>>,
    pub transient: bool,
    pub placement_count: u32,
    /// Identifies the original transmission across changes of displayed frame.
    pub transmission: u64,
    /// Monotonic content-mutation stamp assigned by [`ImageStorage`](super::storage). Zero
    /// means "never stored".
    pub generation: u64,
    /// True if loaded by a command with no id/number (should not be responded to).
    pub implicit_id: bool,
}

impl Default for Image {
    fn default() -> Self {
        Image {
            id: 0,
            number: 0,
            width: 0,
            height: 0,
            format: Format::Rgb,
            compression: Compression::None,
            data: Vec::new(),
            generation: 0,
            transmission: 0,
            pending_len: None,
            transient: false,
            placement_count: 0,
            animation: None,
            implicit_id: false,
        }
    }
}

impl Image {
    /// Pixels to display, or `None` while the current frame is pending.
    pub fn render_data(&self) -> Option<&[u8]> {
        let index = self.animation.as_ref().map_or(0, |a| a.current_index);
        self.frame_data(index.checked_add(1)?)
    }

    /// Protocol frame numbers are one-based. The root is frame 1.
    pub fn frame_data(&self, number: u32) -> Option<&[u8]> {
        match number {
            0 => None,
            1 => self.pending_len.is_none().then_some(&self.data),
            _ => {
                let frame = self.animation.as_ref()?.frames.get((number - 2) as usize)?;
                (!frame.is_pending()).then_some(&frame.data)
            }
        }
    }

    /// Pending and complete pixels use identical byte reservations.
    pub fn storage_size(&self) -> usize {
        self.pending_len
            .unwrap_or(self.data.len())
            .saturating_add(self.animation.as_ref().map_or(0, |a| a.frame_bytes()))
    }

    /// A copy with data cleared, for logging. Port of `Image.withoutData`.
    pub fn without_data(&self) -> Image {
        Image {
            data: Vec::new(),
            ..self.clone()
        }
    }
}

/// The rect (in grid cells) a placement occupies. Rounded up to whole cells. Port of
/// `graphics_image.Rect`.
///
/// This references [`Pin`] (a `qwertty-term-vt` screen position), which is the one place the image
/// model leaks a qwertty-term-vt type — see the extraction notes in the analysis doc.
#[derive(Debug, Clone, Copy)]
pub struct Rect {
    pub top_left: Pin,
    pub bottom_right: Pin,
}

impl Rect {
    /// # Safety
    /// All three pins must refer to live nodes in the same page list.
    pub(crate) unsafe fn contains(self, mut cell: Pin) -> bool {
        if !(self.top_left.x..=self.bottom_right.x).contains(&cell.x) {
            return false;
        }
        // is_between compares positions in reading order. Check x separately
        // so intermediate rows are constrained to the image's columns too.
        cell.x = self.top_left.x;
        unsafe { cell.is_between(self.top_left, self.bottom_right) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitty::command::{Command, Control, Medium, Quiet};

    const TEST_DECODER: Decoder = Decoder(Some(decode_png));

    fn all_limits() -> Limits {
        Limits::all_with_temp_dir(std::env::temp_dir())
    }

    fn transmit_cmd(t: Transmission, data: &[u8]) -> Command {
        Command {
            control: Control::Transmit(t),
            quiet: Quiet::No,
            data: data.to_vec(),
        }
    }

    #[test]
    fn temporary_file_path_must_be_inside_directory() {
        let dir = Path::new("/custom/tmp/");
        for path in ["/tmp", "/tmp/foo", "/dev/shm/foo", "/custom/tmp/foo"] {
            assert!(in_temp_dir(dir, Path::new(path)));
        }
        for path in ["/tmpX/foo", "/dev/shm-evil/foo", "/custom/tmp-suffix/foo"] {
            assert!(!in_temp_dir(dir, Path::new(path)));
        }
        assert!(!in_temp_dir(Path::new(""), Path::new("/outside")));
    }

    #[test]
    fn shared_memory_names() {
        for name in ["/kitty", "/1234567", "kitty"] {
            assert!(valid_shared_memory_name(name.as_bytes(), 8));
        }
        assert!(valid_shared_memory_name(b"TEAMID.group/kitty", 31));
        assert!(valid_shared_memory_name(b"/kitty/image", 16));
        for name in ["", "/", "/kitty\0a", "kitty\0a", "/12345678"] {
            assert!(!valid_shared_memory_name(name.as_bytes(), 8));
        }
    }

    #[test]
    fn image_load_rejects_shared_memory_names_containing_nul() {
        let cmd = transmit_cmd(
            Transmission {
                medium: Medium::SharedMemory,
                ..Default::default()
            },
            b"/kitty\0image",
        );
        let err = LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, |_, _, _| {
            panic!("must reject before open")
        })
        .unwrap_err();
        assert_eq!(err, Error::InvalidData);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn image_load_accepts_shared_memory_names_without_a_leading_slash() {
        use std::os::fd::FromRawFd;
        let prefix = if cfg!(target_os = "macos") {
            "qt.test/shm-"
        } else {
            "qt-test-shm-"
        };
        let name = std::ffi::CString::new(format!("{prefix}{}", std::process::id())).unwrap();
        // SAFETY: name is terminated, the new descriptor is owned by File,
        // and the three-byte mapping is initialized before being unmapped.
        unsafe {
            let fd = libc::shm_open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                0o600,
            );
            assert!(fd >= 0, "{}", std::io::Error::last_os_error());
            let _file = std::fs::File::from_raw_fd(fd);
            assert_eq!(libc::ftruncate(fd, 3), 0);
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                3,
                libc::PROT_WRITE | libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            );
            assert_ne!(ptr, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(b"rgb".as_ptr(), ptr.cast::<u8>(), 3);
            assert_eq!(libc::munmap(ptr, 3), 0);
        }
        let cmd = transmit_cmd(
            Transmission {
                medium: Medium::SharedMemory,
                width: 1,
                height: 1,
                format: Format::Rgb,
                ..Default::default()
            },
            name.as_bytes(),
        );
        let image = LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap();
        assert_eq!(image.data, b"rgb");
        // SAFETY: name is still alive and NUL-terminated.
        assert_eq!(
            unsafe { libc::shm_open(name.as_ptr(), libc::O_RDONLY, 0) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ENOENT)
        );
    }

    #[test]
    fn shared_memory_range_with_offset_and_size() {
        let mut t = Transmission {
            width: 1,
            height: 1,
            format: Format::Rgb,
            offset: 2,
            size: 3,
            ..Default::default()
        };
        assert_eq!(shared_memory_range(t, 5), Ok(2..5));
        t.size = 0;
        assert_eq!(shared_memory_range(t, 4096), Ok(2..5));
        t.compression = Compression::ZlibDeflate;
        assert_eq!(shared_memory_range(t, 4096), Ok(2..4096));
        t.size = 4095;
        assert_eq!(shared_memory_range(t, 4096), Err(Error::InvalidData));
    }

    #[test]
    fn shared_memory_range_rejects_out_of_bounds_offset() {
        let t = Transmission {
            offset: 4,
            ..Default::default()
        };
        assert_eq!(shared_memory_range(t, 3), Err(Error::InvalidData));
    }

    #[test]
    fn shared_memory_range_validates_dimensions_before_multiplication() {
        let t = Transmission {
            width: u32::MAX,
            height: u32::MAX,
            ..Default::default()
        };
        assert_eq!(shared_memory_range(t, 1), Err(Error::DimensionsTooLarge));
    }

    fn compressed(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut writer =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    #[test]
    fn image_load_rgba_zlib_compressed_inflates_past_the_deflate_window() {
        let raw = vec![255; 256 * 65 * 4];
        let data = compressed(&raw);
        let cmd = transmit_cmd(
            Transmission {
                width: 256,
                height: 65,
                compression: Compression::ZlibDeflate,
                ..Default::default()
            },
            &data,
        );
        let decoder = Decoder::default();
        let mut load = LoadingImage::init(&cmd, &Limits::DIRECT, &decoder, read_medium).unwrap();
        let image = load.complete(&decoder).unwrap();
        assert_eq!(image.data, raw);
        assert_eq!(image.compression, Compression::None);
        assert_eq!(
            inflate(&data, raw.len() - 1),
            Err(Error::DecompressionFailed)
        );
        assert_eq!(
            inflate(&data[..data.len() - 1], raw.len()),
            Err(Error::DecompressionFailed)
        );
    }

    #[test]
    fn zlib_rejects_trailing_input() {
        let mut data = compressed(&[0, 1, 2, 3]);
        data.push(0);
        assert_eq!(inflate(&data, 4), Err(Error::DecompressionFailed));
    }

    #[test]
    fn image_load_temporary_file_outside_directory_prefix_is_rejected() {
        let path = Path::new("/custom/tmp-suffix/tty-graphics-protocol.data");
        assert_eq!(
            validate_file_path_in(Path::new("/custom/tmp"), path, true),
            Err(Error::TemporaryFileNotInTempDir)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn image_load_temporary_file_in_tmp_on_macos() {
        let path = Path::new("/tmp").join(format!("tty-graphics-protocol-{}", std::process::id()));
        use std::io::Write;
        std::fs::File::create_new(&path)
            .unwrap()
            .write_all(b"rgb")
            .unwrap();
        assert_eq!(
            read_medium_in(
                Path::new("/elsewhere"),
                Medium::TemporaryFile,
                Transmission::default(),
                path.as_os_str().as_encoded_bytes()
            )
            .unwrap(),
            b"rgb"
        );
        assert!(!path.exists());
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn image_load_regular_file_size_reads_exactly_requested_bytes() {
        let dir = tempdir_named("kitty-size");
        let file = dir.join("data");
        std::fs::write(&file, b"xxrgbyy").unwrap();
        let cmd = transmit_cmd(
            Transmission {
                medium: Medium::File,
                offset: 2,
                size: 3,
                ..Default::default()
            },
            file.as_os_str().as_encoded_bytes(),
        );
        let load = LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap();
        assert_eq!(load.data, b"rgb");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn image_load_regular_file_size_rejects_short_data() {
        let dir = tempdir_named("kitty-short");
        let file = dir.join("data");
        std::fs::write(&file, b"rgb").unwrap();
        let cmd = transmit_cmd(
            Transmission {
                medium: Medium::File,
                size: 4,
                ..Default::default()
            },
            file.as_os_str().as_encoded_bytes(),
        );
        assert_eq!(
            LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap_err(),
            Error::InvalidData
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn image_load_rgb_not_compressed_relative_regular_file() {
        let path = "src/kitty/testdata/image-rgb-none-20x15-2147483647-raw.data";
        let cmd = transmit_cmd(
            Transmission {
                medium: Medium::File,
                width: 20,
                height: 15,
                format: Format::Rgb,
                ..Default::default()
            },
            path.as_bytes(),
        );
        let mut load = LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap();
        assert_eq!(
            load.complete(&TEST_DECODER).unwrap().data,
            include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data")
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn image_load_blocklist_applies_to_opened_file_after_symlink_swap() {
        use std::fs::{self, File};
        use std::os::unix::fs::symlink;
        let dir = tempdir_named("kitty-swap");
        let path = dir.join("image");
        let safe = dir.join("safe");
        fs::write(&safe, b"rgb").unwrap();
        symlink("/dev/null", &path).unwrap();
        let blocked = File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&safe, &path).unwrap();
        assert_eq!(
            validate_file_path(&opened_path(&blocked).unwrap(), false),
            Err(Error::InvalidData)
        );
        assert_eq!(
            validate_file_path(&opened_path(&File::open(path).unwrap()).unwrap(), false),
            Ok(())
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn image_load_png_zlib_compressed_direct() {
        let png = include_bytes!("testdata/image-png-none-50x76-2147483647-raw.data");
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Png,
                compression: Compression::ZlibDeflate,
                ..Default::default()
            },
            &compressed(png),
        );
        let mut load =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
        let image = load.complete(&TEST_DECODER).unwrap();
        assert_eq!(
            (image.width, image.height, image.format, image.compression),
            (50, 76, Format::Rgba, Compression::None)
        );
        assert_eq!(image.data.len(), 50 * 76 * 4);
        let decoder = Decoder::default();
        let mut load = LoadingImage::init(&cmd, &Limits::DIRECT, &decoder, read_medium).unwrap();
        assert_eq!(load.complete(&decoder), Err(Error::UnsupportedFormat));
    }

    #[test]
    fn png_expands_to_straight_rgba_without_overwriting_later_pixels() {
        use png::ColorType;
        for (color, input, expected) in [
            (
                ColorType::Grayscale,
                &[10, 20][..],
                [10, 10, 10, 255, 20, 20, 20, 255],
            ),
            (
                ColorType::GrayscaleAlpha,
                &[10, 0, 20, 1][..],
                [10, 10, 10, 0, 20, 20, 20, 1],
            ),
            (
                ColorType::Rgb,
                &[1, 2, 3, 4, 5, 6][..],
                [1, 2, 3, 255, 4, 5, 6, 255],
            ),
            (
                ColorType::Rgba,
                &[1, 2, 3, 0, 4, 5, 6, 1][..],
                [1, 2, 3, 0, 4, 5, 6, 1],
            ),
        ] {
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
            encoder.set_color(color);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(input)
                .unwrap();
            assert_eq!(decode_png(&bytes).unwrap().data, expected);
        }
    }

    #[test]
    fn image_load_png_rejects_oversized_decoder_allocation() {
        let png = include_bytes!("testdata/image-png-none-50x76-2147483647-raw.data");
        assert!(matches!(
            decode_png_limited(png, 50 * 76 * 4 - 1),
            Err(Error::InvalidData)
        ));
    }

    #[test]
    fn image_load_png_rejects_oversized_image_before_allocation() {
        let mut png = *include_bytes!("testdata/image-png-none-50x76-2147483647-raw.data");
        png[16..20].copy_from_slice(&32768_u32.to_be_bytes());
        png[20..24].copy_from_slice(&32767_u32.to_be_bytes());
        // CRC32 of the modified IHDR.
        png[29..33].copy_from_slice(&0x8840d0c0_u32.to_be_bytes());
        assert!(matches!(decode_png(&png), Err(Error::InvalidData)));
    }

    // This specifically tests we ALLOW invalid RGB data because kitty documents this works.
    #[test]
    fn image_load_with_invalid_rgb_data() {
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                width: 1,
                height: 1,
                image_id: 31,
                ..Default::default()
            },
            b"AAAA",
        );
        let _loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
    }

    #[test]
    fn image_load_with_image_too_wide() {
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                width: MAX_DIMENSION + 1,
                height: 1,
                image_id: 31,
                ..Default::default()
            },
            b"AAAA",
        );
        let mut loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
        assert_eq!(
            loading.complete(&TEST_DECODER).unwrap_err(),
            Error::DimensionsTooLarge
        );
    }

    #[test]
    fn image_load_with_image_too_tall() {
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                height: MAX_DIMENSION + 1,
                width: 1,
                image_id: 31,
                ..Default::default()
            },
            b"AAAA",
        );
        let mut loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
        assert_eq!(
            loading.complete(&TEST_DECODER).unwrap_err(),
            Error::DimensionsTooLarge
        );
    }

    #[test]
    fn image_load_rgb_zlib_compressed_direct() {
        let data = include_bytes!("testdata/image-rgb-zlib_deflate-128x96-2147483647-raw.data");
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::Direct,
                compression: Compression::ZlibDeflate,
                height: 96,
                width: 128,
                image_id: 31,
                ..Default::default()
            },
            data,
        );
        let mut loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
        let img = loading.complete(&TEST_DECODER).unwrap();
        assert_eq!(img.compression, Compression::None);
    }

    #[test]
    fn image_load_rgb_not_compressed_direct() {
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::Direct,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            data,
        );
        let mut loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
        let img = loading.complete(&TEST_DECODER).unwrap();
        assert_eq!(img.compression, Compression::None);
    }

    #[test]
    fn image_load_rgb_zlib_compressed_direct_chunked() {
        let data = include_bytes!("testdata/image-rgb-zlib_deflate-128x96-2147483647-raw.data");
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::Direct,
                compression: Compression::ZlibDeflate,
                height: 96,
                width: 128,
                image_id: 31,
                more_chunks: true,
                ..Default::default()
            },
            &data[0..1024],
        );
        let mut loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
        for chunk in data[1024..].chunks(1024) {
            loading.add_data(chunk).unwrap();
        }
        let img = loading.complete(&TEST_DECODER).unwrap();
        assert_eq!(img.compression, Compression::None);
    }

    #[test]
    fn image_load_rgb_zlib_compressed_direct_chunked_with_zero_initial_chunk() {
        let data = include_bytes!("testdata/image-rgb-zlib_deflate-128x96-2147483647-raw.data");
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::Direct,
                compression: Compression::ZlibDeflate,
                height: 96,
                width: 128,
                image_id: 31,
                more_chunks: true,
                ..Default::default()
            },
            b"",
        );
        let mut loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
        for chunk in data.chunks(1024) {
            loading.add_data(chunk).unwrap();
        }
        let img = loading.complete(&TEST_DECODER).unwrap();
        assert_eq!(img.compression, Compression::None);
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn image_load_temporary_file_without_correct_path() {
        let dir = tempdir_named("kitty-test-a");
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let file = dir.join("image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::TemporaryFile,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let err = LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap_err();
        assert_eq!(err, Error::TemporaryFileNotNamedCorrectly);
        // File should still be there.
        assert!(path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn image_load_rgb_not_compressed_temporary_file() {
        let dir = tempdir_named("kitty-test-b");
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let file = dir.join("tty-graphics-protocol-image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::TemporaryFile,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let mut loading =
            LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap();
        let img = loading.complete(&TEST_DECODER).unwrap();
        assert_eq!(img.compression, Compression::None);
        // Temporary file should be gone.
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn image_load_rgb_not_compressed_regular_file() {
        let dir = tempdir_named("kitty-test-c");
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let file = dir.join("image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::File,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let mut loading =
            LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap();
        let img = loading.complete(&TEST_DECODER).unwrap();
        assert_eq!(img.compression, Compression::None);
        assert!(path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn image_load_png_not_compressed_regular_file() {
        let dir = tempdir_named("kitty-test-d");
        let data = include_bytes!("testdata/image-png-none-50x76-2147483647-raw.data");
        let file = dir.join("tty-graphics-protocol-image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Png,
                medium: Medium::File,
                compression: Compression::None,
                width: 0,
                height: 0,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let mut loading =
            LoadingImage::init(&cmd, &all_limits(), &TEST_DECODER, read_medium).unwrap();
        let img = loading.complete(&TEST_DECODER).unwrap();
        assert_eq!(img.compression, Compression::None);
        assert_eq!(img.format, Format::Rgba);
        assert!(path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn limits_direct_medium_always_allowed() {
        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::Direct,
                width: 1,
                height: 1,
                image_id: 31,
                ..Default::default()
            },
            b"AAAA",
        );
        // Direct works even with the most restrictive limits.
        let _loading =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap();
    }

    #[test]
    fn limits_file_medium_blocked_by_limits() {
        let dir = tempdir_named("kitty-test-e");
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let file = dir.join("image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::File,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let err =
            LoadingImage::init(&cmd, &Limits::DIRECT, &TEST_DECODER, read_medium).unwrap_err();
        assert_eq!(err, Error::UnsupportedMedium);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn limits_file_medium_allowed_by_limits() {
        let dir = tempdir_named("kitty-test-f");
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let file = dir.join("image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::File,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let _loading = LoadingImage::init(
            &cmd,
            &Limits {
                file: true,
                temporary_directory: None,
                shared_memory: false,
            },
            &TEST_DECODER,
            read_medium,
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn limits_temporary_file_medium_blocked_by_limits() {
        let dir = tempdir_named("kitty-test-g");
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let file = dir.join("tty-graphics-protocol-image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::TemporaryFile,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let err = LoadingImage::init(
            &cmd,
            &Limits {
                file: true,
                temporary_directory: None,
                shared_memory: true,
            },
            &TEST_DECODER,
            read_medium,
        )
        .unwrap_err();
        assert_eq!(err, Error::UnsupportedMedium);
        // File should still exist since we blocked before reading.
        assert!(path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        ignore = "loads a file"
    )]
    fn limits_temporary_file_medium_allowed_by_limits() {
        let dir = tempdir_named("kitty-test-h");
        let data = include_bytes!("testdata/image-rgb-none-20x15-2147483647-raw.data");
        let file = dir.join("tty-graphics-protocol-image.data");
        std::fs::write(&file, data).unwrap();
        let path = std::fs::canonicalize(&file).unwrap();

        let cmd = transmit_cmd(
            Transmission {
                format: Format::Rgb,
                medium: Medium::TemporaryFile,
                compression: Compression::None,
                width: 20,
                height: 15,
                image_id: 31,
                ..Default::default()
            },
            path.to_string_lossy().as_bytes(),
        );
        let _loading = LoadingImage::init(
            &cmd,
            &Limits {
                file: false,
                temporary_directory: Some(std::env::temp_dir().into()),
                shared_memory: false,
            },
            &TEST_DECODER,
            read_medium,
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Make a fresh temp subdir under the OS temp dir. Named uniquely per test to avoid
    /// collisions when tests run in parallel.
    fn tempdir_named(name: &str) -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        dir.push(format!("qwertty-term-vt-{name}-{pid}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
