//! Stream dispatch layer: bytes in, terminal state out.
//!
//! Port of `src/terminal/stream.zig` + `src/terminal/stream_terminal.zig`
//! (commit `2da015cd6`). This composes the [`Utf8Decoder`] and [`Parser`]
//! and dispatches every parser action onto a [`Handler`], mirroring
//! ghostty's `Stream(Handler)` + `stream_terminal.Handler`.
//!
//! # Design: comptime handler interface -> Rust trait
//!
//! Ghostty's `Stream` is generic over a `comptime Handler` type and calls a
//! single `handler.vt(comptime action, value)` method, where `Action.Tag`
//! selects (at comptime) both the operation and the value type. Zig
//! monomorphizes this into a giant switch. Rust has no comptime-tag-indexed
//! value types, so we split that single `vt` into one trait method per
//! operation family, keeping the *same routing* (`csiDispatch`/`escDispatch`/
//! `oscDispatch`/`execute`) in the stream itself and letting the handler
//! implement the terminal-modifying effects. `stream_terminal.Handler`
//! becomes [`TerminalHandler`], the concrete impl over a [`Terminal`].
//!
//! By default, [`TerminalHandler`] collects replies and pending events for the
//! app to drain. Embedders can install synchronous [`Effects`] callbacks with
//! [`TerminalHandler::set_effects`] to observe each event at the byte where it
//! occurs. For example, a render hold can capture the completed frame even
//! when the same input buffer contains the start of the next frame.
//!
//! [`Stream::feed`] and [`Stream::feed_until`] share bulk text, CSI and
//! control-string paths. [`Stream::next`] performs a single byte operation.

mod boundary;
pub use boundary::{Boundaries, EndReason, Introducer, Stop, StringEnd, StringKind, StringStart};

use std::fmt::Write as _;

use crate::apc;
use crate::color::Rgb;
use crate::csi::{EraseDisplay, EraseLine, TabClear};
use crate::dcs;
use crate::kitty;
use crate::log::{Ascii, Level, List, Log};
use crate::modes::{self, Mode};
use crate::osc;
use crate::parser::{Action, Csi, Dropped, MAX_INTERMEDIATE, MAX_PARAMS, Parser, State};
use crate::screen::kitty_key;
use crate::sgr;
use crate::terminal::{MouseShape, SwitchScreenMode, Terminal};
use crate::tmux::Notification;
use crate::utf8_decoder::Utf8Decoder;

mod dnd;
mod effects;
pub use effects::*;

mod clipboard;

mod checksum;
pub use checksum::ChecksumRequest;

/// A device-status-report / device-attributes / DECRQSS reply, collected in
/// order so a caller (or the pty layer) can drain them.
pub type Reply = Vec<u8>;

/// Owned CSI dispatch payload (a copy of [`Csi`] so the parser borrow can be
/// released before handler dispatch).
///
/// The parser's intermediates/params are small, fixed-capacity arrays
/// (`MAX_INTERMEDIATE` / `MAX_PARAMS`), so this copies them into inline arrays
/// rather than heap `Vec`s. That keeps the dispatch hot path allocation-free —
/// which matters for control-sequence-dense streams (SGR, cursor-heavy), where
/// a per-sequence `Vec` allocation dominated the dispatch cost (see
/// `docs/analysis/perf.md`). Behavior is identical to the previous `Vec` copy.
struct CsiOwned {
    intermediates: [u8; MAX_INTERMEDIATE],
    intermediates_len: u8,
    params: [u16; MAX_PARAMS],
    params_len: u8,
    params_sep: crate::parser::SepList,
    final_byte: u8,
}

impl CsiOwned {
    fn borrow(&self) -> Csi<'_> {
        Csi {
            intermediates: &self.intermediates[..self.intermediates_len as usize],
            params: &self.params[..self.params_len as usize],
            params_sep: self.params_sep,
            final_byte: self.final_byte,
        }
    }
}

/// Owned ESC dispatch payload. See [`CsiOwned`] for the inline-array rationale.
struct EscOwned {
    intermediates: [u8; MAX_INTERMEDIATE],
    intermediates_len: u8,
    final_byte: u8,
}

impl EscOwned {
    #[inline]
    fn intermediates(&self) -> &[u8] {
        &self.intermediates[..self.intermediates_len as usize]
    }
}

/// The sequence as libghostty shows it in log messages. `ESC::format` in `Parser.zig`.
impl std::fmt::Display for EscOwned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let intermediates = Ascii(self.intermediates());
        write!(f, "ESC {intermediates} {}", char::from(self.final_byte))
    }
}

/// Owned DCS hook payload. See [`CsiOwned`] for the inline-array rationale.
struct DcsOwned {
    intermediates: [u8; MAX_INTERMEDIATE],
    intermediates_len: u8,
    params: [u16; MAX_PARAMS],
    params_len: u8,
    final_byte: u8,
}

impl DcsOwned {
    #[inline]
    fn intermediates(&self) -> &[u8] {
        &self.intermediates[..self.intermediates_len as usize]
    }
    #[inline]
    fn params(&self) -> &[u16] {
        &self.params[..self.params_len as usize]
    }
}

/// Copy a bounded slice into a fixed-capacity array, returning the array and
/// the length. The source is guaranteed by the parser to fit within `N`.
#[inline]
fn copy_bounded<T: Copy + Default, const N: usize>(src: &[T]) -> ([T; N], u8) {
    let mut arr = [T::default(); N];
    let n = src.len();
    debug_assert!(n <= N);
    arr[..n].copy_from_slice(src);
    (arr, n as u8)
}

/// C0 and decoded C1 occupy 0x00..=0x1f and 0x80..=0x9f (stream.zig:1445).
#[inline]
fn is_ground_control(cp: u32) -> bool {
    cp & !0x9f == 0
}

/// The number of leading codepoints that are no controls, checked in blocks so
/// that the check vectorizes.
#[inline]
fn printable_len(cps: &[u32]) -> usize {
    let mut n = 0;
    for block in cps.chunks_exact(8) {
        if block
            .iter()
            .fold(false, |any, cp| any | is_ground_control(*cp))
        {
            break;
        }
        n += block.len();
    }
    let rest = cps[n..].iter();
    n + rest.take_while(|cp| !is_ground_control(**cp)).count()
}

/// Scan printable ASCII runs or OSC payload bytes (which allow high bytes).
/// Subtracting 0x20 sets the high bit of a C0 lane. A borrow may affect
/// later lanes, but never the first match in little-endian order.
#[inline]
fn payload_len<const ASCII: bool>(input: &[u8]) -> usize {
    let mut offset = 0;
    for bytes in input.as_chunks::<8>().0 {
        let word = u64::from_le_bytes(*bytes);
        let low = word.wrapping_sub(0x2020_2020_2020_2020);
        let stop = if ASCII { low | word } else { low & !word };
        let mask = stop & 0x8080_8080_8080_8080;
        if mask != 0 {
            return offset + mask.trailing_zeros() as usize / 8;
        }
        offset += 8;
    }
    offset
        + input[offset..]
            .iter()
            .take_while(|&&b| b >= 0x20 && (!ASCII || b < 0x80))
            .count()
}

#[inline]
fn is_cont(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

/// Decode one *complete, well-formed* multi-byte UTF-8 sequence at the start of
/// `input` (`input[0]` is already known to be `>= 0x80`). Returns
/// `Some((codepoint, byte_len))` for a valid 2/3/4-byte sequence, or `None` for
/// anything the strict [`Utf8Decoder`] must handle instead: a stray
/// continuation byte, an over-long/out-of-range/surrogate encoding, an ill-
/// formed continuation, or a sequence truncated by the end of `input`.
///
/// The accepted byte patterns are exactly Unicode Table 3-7 (the same
/// well-formedness the Hoehrmann DFA enforces), so for every sequence this
/// returns `Some` for, `Utf8Decoder::next` fed the same bytes yields the
/// identical codepoint — this is a pure fast path, semantics unchanged. Every
/// rejected case falls back to the DFA, which owns error-replacement and the
/// cross-chunk partial-sequence state. Scalar analogue of the bulk decode in
/// upstream's `simd.vt.utf8DecodeUntilControlSeq`.
#[inline]
fn decode_wellformed_multibyte(input: &[u8]) -> Option<(u32, usize)> {
    let b0 = *input.first()?;
    match b0 {
        // 2-byte: C2..=DF 80..=BF. (C0/C1 are always over-long -> reject.)
        0xC2..=0xDF => {
            let b1 = *input.get(1)?;
            if !is_cont(b1) {
                return None;
            }
            let cp = ((b0 as u32 & 0x1F) << 6) | (b1 as u32 & 0x3F);
            Some((cp, 2))
        }
        // 3-byte: E0..=EF, with the E0/ED lead-specific second-byte ranges
        // that exclude over-longs and UTF-16 surrogates.
        0xE0..=0xEF => {
            let b1 = *input.get(1)?;
            let b2 = *input.get(2)?;
            let b1_ok = match b0 {
                0xE0 => (0xA0..=0xBF).contains(&b1),
                0xED => (0x80..=0x9F).contains(&b1),
                _ => is_cont(b1),
            };
            if !b1_ok || !is_cont(b2) {
                return None;
            }
            let cp = ((b0 as u32 & 0x0F) << 12) | ((b1 as u32 & 0x3F) << 6) | (b2 as u32 & 0x3F);
            Some((cp, 3))
        }
        // 4-byte: F0..=F4, with the F0/F4 lead-specific second-byte ranges that
        // exclude over-longs and code points above U+10FFFF.
        0xF0..=0xF4 => {
            let b1 = *input.get(1)?;
            let b2 = *input.get(2)?;
            let b3 = *input.get(3)?;
            let b1_ok = match b0 {
                0xF0 => (0x90..=0xBF).contains(&b1),
                0xF4 => (0x80..=0x8F).contains(&b1),
                _ => is_cont(b1),
            };
            if !b1_ok || !is_cont(b2) || !is_cont(b3) {
                return None;
            }
            let cp = ((b0 as u32 & 0x07) << 18)
                | ((b1 as u32 & 0x3F) << 12)
                | ((b2 as u32 & 0x3F) << 6)
                | (b3 as u32 & 0x3F);
            Some((cp, 4))
        }
        // Stray continuation byte, C0/C1, or F5..=FF: never well-formed.
        _ => None,
    }
}

/// Bounds-check-free variant of [`decode_wellformed_multibyte`] for the hot
/// interior of a non-ASCII run: identical acceptance logic (Unicode Table 3-7),
/// but reads `input[i..i+len]` via unchecked indexing. The validation and the
/// returned `(codepoint, len)` are bit-identical to the checked version, so it
/// stays a pure, differential-exact fast path.
///
/// # Safety
///
/// `i + 4 <= input.len()` must hold: a well-formed sequence is at most 4 bytes,
/// and this reads up to `input[i + 3]` before validating length, so the caller
/// must guarantee four readable bytes. (Shorter sequences read fewer bytes; the
/// four-byte margin conservatively covers every branch.)
#[inline]
unsafe fn decode_wellformed_multibyte_unchecked(input: &[u8], i: usize) -> Option<(u32, usize)> {
    debug_assert!(i + 4 <= input.len());
    // SAFETY: `i + 4 <= input.len()` per the caller contract, so indices
    // `i..=i+3` are all in bounds.
    unsafe {
        let b0 = *input.get_unchecked(i);
        match b0 {
            0xC2..=0xDF => {
                let b1 = *input.get_unchecked(i + 1);
                if !is_cont(b1) {
                    return None;
                }
                Some((((b0 as u32 & 0x1F) << 6) | (b1 as u32 & 0x3F), 2))
            }
            0xE0..=0xEF => {
                let b1 = *input.get_unchecked(i + 1);
                let b2 = *input.get_unchecked(i + 2);
                let b1_ok = match b0 {
                    0xE0 => (0xA0..=0xBF).contains(&b1),
                    0xED => (0x80..=0x9F).contains(&b1),
                    _ => is_cont(b1),
                };
                if !b1_ok || !is_cont(b2) {
                    return None;
                }
                Some((
                    ((b0 as u32 & 0x0F) << 12) | ((b1 as u32 & 0x3F) << 6) | (b2 as u32 & 0x3F),
                    3,
                ))
            }
            0xF0..=0xF4 => {
                let b1 = *input.get_unchecked(i + 1);
                let b2 = *input.get_unchecked(i + 2);
                let b3 = *input.get_unchecked(i + 3);
                let b1_ok = match b0 {
                    0xF0 => (0x90..=0xBF).contains(&b1),
                    0xF4 => (0x80..=0x8F).contains(&b1),
                    _ => is_cont(b1),
                };
                if !b1_ok || !is_cont(b2) || !is_cont(b3) {
                    return None;
                }
                Some((
                    ((b0 as u32 & 0x07) << 18)
                        | ((b1 as u32 & 0x3F) << 12)
                        | ((b2 as u32 & 0x3F) << 6)
                        | (b3 as u32 & 0x3F),
                    4,
                ))
            }
            _ => None,
        }
    }
}

/// The codepoint of a well-formed three-byte sequence, or `None` for anything
/// else.
#[inline(always)]
fn decode_three_bytes([b0, b1, b2]: [u8; 3]) -> Option<u32> {
    let bits = u32::from(b0) << 16 | u32::from(b1) << 8 | u32::from(b2);
    let cp = (bits >> 4 & 0xF000) | (bits >> 2 & 0xFC0) | (bits & 0x3F);
    // Below 0x800 the encoding is over-long, and 0xD800..=0xDFFF are surrogates.
    let ok = (bits & 0xF0_C0C0 == 0xE0_8080) & (cp >= 0x800) & (cp & 0xF800 != 0xD800);
    ok.then_some(cp)
}

/// An owned copy of one [`Action`], detached from the parser borrow.
enum Emitted {
    Print(char),
    Execute(u8),
    Csi(CsiOwned),
    Esc(EscOwned),
    OscStart,
    OscPut(u8),
    OscEnd(u8),
    DcsHook(DcsOwned),
    DcsPut(u8),
    DcsUnhook,
    ApcStart,
    ApcPut(u8),
    ApcEnd,
}

impl Emitted {
    fn from_action(a: Action<'_>) -> Emitted {
        match a {
            Action::Print(c) => Emitted::Print(c),
            Action::Execute(c) => Emitted::Execute(c),
            Action::CsiDispatch(csi) => {
                let (intermediates, intermediates_len) = copy_bounded(csi.intermediates);
                let (params, params_len) = copy_bounded(csi.params);
                Emitted::Csi(CsiOwned {
                    intermediates,
                    intermediates_len,
                    params,
                    params_len,
                    params_sep: csi.params_sep,
                    final_byte: csi.final_byte,
                })
            }
            Action::EscDispatch(esc) => {
                let (intermediates, intermediates_len) = copy_bounded(esc.intermediates);
                Emitted::Esc(EscOwned {
                    intermediates,
                    intermediates_len,
                    final_byte: esc.final_byte,
                })
            }
            Action::OscStart => Emitted::OscStart,
            Action::OscPut(b) => Emitted::OscPut(b),
            Action::OscEnd(b) => Emitted::OscEnd(b),
            Action::DcsHook(d) => {
                let (intermediates, intermediates_len) = copy_bounded(d.intermediates);
                let (params, params_len) = copy_bounded(d.params);
                Emitted::DcsHook(DcsOwned {
                    intermediates,
                    intermediates_len,
                    params,
                    params_len,
                    final_byte: d.final_byte,
                })
            }
            Action::DcsPut(b) => Emitted::DcsPut(b),
            Action::DcsUnhook => Emitted::DcsUnhook,
            Action::ApcStart => Emitted::ApcStart,
            Action::ApcPut(b) => Emitted::ApcPut(b),
            Action::ApcEnd => Emitted::ApcEnd,
        }
    }
}

/// An OSC 133 shell-integration command boundary the app observes to time and
/// notify on command completion (`notify-on-command-finish`). Emitted by the
/// concrete handler as it processes semantic-prompt marks; drained by the app
/// via [`TerminalHandler::take_command_boundaries`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandBoundary {
    /// `OSC 133 ; C` — end of prompt input, start of command output. The app
    /// starts its per-surface command timer here.
    OutputStart,
    /// `OSC 133 ; D [; exit]` — the command finished. `exit_code` is the
    /// positional exit status when the shell reported one (`None` for a bare
    /// `133;D`). The app computes elapsed time from the matching `OutputStart`.
    End { exit_code: Option<i32> },
}

/// SIMD prescan for [`Stream::consume_apc_string`]: advance over apc_put bytes a
/// whole vector at a time, stopping at the first vector that contains a
/// non-apc_put byte — CAN (`0x18`), SUB (`0x1A`), ESC (`0x1B`), or `>= 0x80`.
/// Returns the number of leading bytes proven to be apc_put (a multiple of the
/// vector width); the caller's scalar loop resumes there and finds the exact
/// boundary. Returns 0 on targets without a vector implementation, leaving the
/// scalar loop to do all the work. Port of upstream `8c523ed03`.
#[inline]
fn apc_scan_prefix(input: &[u8]) -> usize {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    {
        // SAFETY: Advanced SIMD (NEON) is mandatory in the ARMv8-A baseline, so
        // the intrinsics are always available on aarch64 — no runtime feature
        // detection needed. All loads are bounded by the `end + 16 <= len`
        // guard inside the function. Excluded under Miri, which does not model
        // these intrinsics; the scalar loop covers the same bytes there.
        unsafe { apc_scan_prefix_neon(input) }
    }
    #[cfg(not(all(target_arch = "aarch64", not(miri))))]
    {
        let _ = input;
        0
    }
}

/// NEON implementation of [`apc_scan_prefix`]. Processes 16 bytes per iteration.
///
/// # Safety
///
/// Requires the `neon` target feature, which is guaranteed on all `aarch64`
/// targets (mandatory in ARMv8-A). Reads only within `input` (each load is
/// guarded by `end + 16 <= input.len()`).
#[cfg(all(target_arch = "aarch64", not(miri)))]
#[target_feature(enable = "neon")]
unsafe fn apc_scan_prefix_neon(input: &[u8]) -> usize {
    use std::arch::aarch64::*;

    let mut end = 0;
    let len = input.len();
    // Splatted comparands: the three abort/exit control bytes and the C1 floor.
    let can = vdupq_n_u8(0x18);
    let sub = vdupq_n_u8(0x1A);
    let esc = vdupq_n_u8(0x1B);
    let c1 = vdupq_n_u8(0x80);

    while end + 16 <= len {
        // SAFETY: `end + 16 <= len` guarantees 16 readable bytes at `end`.
        let bytes = unsafe { vld1q_u8(input.as_ptr().add(end)) };
        // A lane is "invalid" (not an apc_put byte) if it equals CAN/SUB/ESC or
        // is >= 0x80. Each comparison yields 0xFF for matching lanes, 0x00 else.
        let invalid = vorrq_u8(
            vorrq_u8(vceqq_u8(bytes, can), vceqq_u8(bytes, sub)),
            vorrq_u8(vceqq_u8(bytes, esc), vcgeq_u8(bytes, c1)),
        );
        // Horizontal max: non-zero iff any lane was invalid. Stop the prescan on
        // that vector and let the scalar loop pinpoint the boundary within it.
        if vmaxvq_u8(invalid) != 0 {
            break;
        }
        end += 16;
    }
    end
}

/// The handler interface the [`Stream`] dispatches parser actions onto.
///
/// This is the Rust analogue of ghostty's `comptime Handler` with its
/// `vt(action, value)` method — split into one method per operation so Rust
/// can type the values. Every method has a default no-op body so a partial
/// handler (e.g. a test spy) only overrides what it needs.
#[allow(unused_variables)]
pub trait Handler {
    /// Where to send messages about input that is ignored.
    fn log(&self) -> &Log {
        Log::none()
    }

    // ---- printing -------------------------------------------------------
    fn print(&mut self, cp: u32) {}

    /// Print a run of already-decoded printable codepoints at once. The
    /// default loops [`Handler::print`]; the concrete [`TerminalHandler`]
    /// overrides it with the batched [`Terminal::print_slice`] fast path. This
    /// is the sink for the stream's decode-until-control-seq bulk-print path.
    fn print_slice(&mut self, cps: &[u32]) {
        for &cp in cps {
            self.print(cp);
        }
    }

    /// A printable ASCII run borrowed directly from the input. Handlers
    /// without a byte-oriented sink still receive ordinary print slices.
    fn print_ascii(&mut self, bytes: &[u8]) {
        let mut widened = [0; 256];
        for chunk in bytes.chunks(widened.len()) {
            for (cp, &byte) in widened.iter_mut().zip(chunk) {
                *cp = u32::from(byte);
            }
            self.print_slice(&widened[..chunk.len()]);
        }
    }

    // ---- C0 / simple motion --------------------------------------------
    fn backspace(&mut self) {}
    fn carriage_return(&mut self) {}
    fn linefeed(&mut self) {}
    fn index(&mut self) {}
    fn next_line(&mut self) {}
    fn reverse_index(&mut self) {}
    fn back_index(&mut self) {}
    fn forward_index(&mut self) {}
    fn bell(&mut self) {}
    fn enquiry(&mut self) {}

    // ---- cursor moves ---------------------------------------------------
    fn cursor_up(&mut self, count: u16) {}
    fn cursor_down(&mut self, count: u16) {}
    fn cursor_left(&mut self, count: u16) {}
    fn cursor_right(&mut self, count: u16) {}
    /// 1-indexed row/col (already resolved from params).
    fn cursor_pos(&mut self, row: u16, col: u16) {}
    fn cursor_col(&mut self, col: u16) {}
    fn cursor_row(&mut self, row: u16) {}
    fn cursor_col_relative(&mut self, count: u16) {}
    fn cursor_row_relative(&mut self, count: u16) {}
    fn save_cursor(&mut self) {}
    fn restore_cursor(&mut self) {}

    // ---- tabs -----------------------------------------------------------
    fn horizontal_tab(&mut self, count: u16) {}
    fn horizontal_tab_back(&mut self, count: u16) {}
    fn tab_clear(&mut self, cmd: TabClear) {}
    fn tab_set(&mut self) {}
    fn tab_reset(&mut self) {}

    // ---- erase / scroll / edit -----------------------------------------
    fn erase_display(&mut self, mode: EraseDisplay, protected: bool) {}
    fn erase_line(&mut self, mode: EraseLine, protected: bool) {}
    fn delete_chars(&mut self, count: u16) {}
    fn erase_chars(&mut self, count: u16) {}
    fn insert_lines(&mut self, count: u16) {}
    fn insert_blanks(&mut self, count: u16) {}
    fn delete_lines(&mut self, count: u16) {}
    fn insert_columns(&mut self, count: u16) {}
    fn delete_columns(&mut self, count: u16) {}
    fn scroll_up(&mut self, count: u16) {}
    fn scroll_down(&mut self, count: u16) {}

    // ---- modes / margins ------------------------------------------------
    fn set_mode(&mut self, mode: Mode, enabled: bool) {}
    fn save_mode(&mut self, mode: Mode) {}
    fn restore_mode(&mut self, mode: Mode) {}
    fn top_and_bottom_margin(&mut self, top: u16, bottom: u16) {}
    fn left_and_right_margin(&mut self, left: u16, right: u16) {}
    fn left_and_right_margin_ambiguous(&mut self) {}

    // ---- charset --------------------------------------------------------
    fn configure_charset(&mut self, intermediates: &[u8], set: crate::charsets::Charset) {}
    fn invoke_charset(
        &mut self,
        active: crate::charsets::ActiveSlot,
        slot: crate::charsets::Slots,
        single: bool,
    ) {
    }

    // ---- SGR / attributes ----------------------------------------------
    /// Process one complete SGR sequence. Handlers may intern its final style once.
    fn set_attributes(&mut self, mut attrs: sgr::Parser<'_>) {
        while let Some(attr) = attrs.next() {
            self.set_attribute(attr);
        }
    }
    fn set_attribute(&mut self, attr: sgr::Attribute) {}

    // ---- protected mode / status ---------------------------------------
    fn protected_mode(&mut self, mode: crate::terminal::ProtectedMode) {}
    fn active_status_display(&mut self, display: crate::terminal::StatusDisplay) {}

    // ---- reset / alignment ---------------------------------------------
    fn decaln(&mut self) {}
    fn full_reset(&mut self) {}
    fn soft_reset(&mut self) {}

    // ---- REP (repeat previous char, CSI b) ------------------------------
    /// Repeat the previously printed character `count` times. Port of
    /// `Terminal::printRepeat` dispatch (`.print_repeat`).
    fn print_repeat(&mut self, count: u16) {}

    // ---- kitty keyboard protocol (CSI … u) ------------------------------
    /// `CSI ? u` — report the current kitty keyboard flags.
    fn kitty_keyboard_query(&mut self) {}
    /// `CSI > flags u` — push flags onto the stack.
    fn kitty_keyboard_push(&mut self, flags: crate::screen::kitty_key::Flags) {}
    /// `CSI < count u` — pop `count` entries off the stack.
    fn kitty_keyboard_pop(&mut self, count: u16) {}
    /// `CSI = flags ; mode u` — set/or/not the current flags.
    fn kitty_keyboard_set(
        &mut self,
        mode: crate::screen::kitty_key::SetMode,
        flags: crate::screen::kitty_key::Flags,
    ) {
    }

    // ---- XTWINOPS (CSI t) title stack -----------------------------------
    /// `CSI 22 ; Ps [ ; index ] t` — push the current window title onto the
    /// title stack. `index` defaults to 0. Port of `.title_push`. Upstream's
    /// concrete handler treats this as a no-op (the title stack lives in the
    /// apprt/surface layer, not the terminal core); the dispatch is kept so an
    /// embedder can wire it.
    fn title_push(&mut self, index: u16) {}
    /// `CSI 23 ; Ps [ ; index ] t` — pop a window title off the title stack.
    /// Port of `.title_pop`.
    fn title_pop(&mut self, index: u16) {}

    // ---- XTSHIFTESCAPE / mouse-tracking setters (state only) ------------
    /// `CSI > Ps s` — set whether the terminal captures shift for mouse
    /// events. State only; the input layer interprets it. Port of
    /// `.mouse_shift_capture`.
    fn mouse_shift_capture(&mut self, capture: bool) {}

    // ---- cursor style ---------------------------------------------------
    fn cursor_style(&mut self, style: CursorStyle) {}

    // ---- OSC-driven -----------------------------------------------------
    fn window_title(&mut self, title: &str) {}
    fn report_pwd(&mut self, url: &[u8]) {}
    fn semantic_prompt(&mut self, cmd: &osc::SemanticPrompt) {}
    /// OSC 8 hyperlink start (`ESC ] 8 ; params ; uri ST`). `uri` is the link
    /// target; `id` is the optional `id=` param that lets multiple
    /// non-contiguous runs form one logical link. Port of
    /// `stream_terminal.Handler.startHyperlink`.
    fn start_hyperlink(&mut self, uri: &[u8], id: Option<&[u8]>) {}
    /// OSC 8 hyperlink end (`ESC ] 8 ; ; ST`). Port of `endHyperlink`.
    fn end_hyperlink(&mut self) {}
    /// OSC 4/5/10-19/104/105/110-119 color set/reset/query. `terminator` is
    /// the request's own terminator, echoed on any query reply.
    fn color_operation(&mut self, requests: &osc::ColorList, terminator: osc::Terminator) {}
    fn kitty_color(&mut self, cmd: &osc::KittyColorProtocol) {}
    fn mouse_shape(&mut self, value: &str) {}
    /// OSC 52 clipboard get/set. `kind` is the clipboard-selection char
    /// (`'c'` standard, `'s'` selection, `'p'` primary; upstream ignores the
    /// distinction and always uses the standard clipboard, but the value is
    /// preserved for a future policy). `data` is the raw OSC body: either
    /// `"?"` (a read request) or a base64 payload (write; empty means
    /// clear). Port of `stream_terminal.Handler.clipboardContents` — upstream
    /// hands this raw, undecoded data up to the apprt surface and lets *that*
    /// layer decode base64 / perform the actual clipboard I/O; this trait
    /// method is the same seam.
    fn clipboard(&mut self, kind: u8, data: &str, terminator: osc::Terminator) {}
    /// OSC 5522, the kitty clipboard protocol.
    fn kitty_clipboard(&mut self, cmd: &osc::KittyClipboardProtocol) {}
    /// OSC 72 drag and drop.
    fn kitty_dnd(&mut self, cmd: &osc::KittyDndProtocol) {}
    /// OSC 9 / OSC 777 desktop notification (`ESC ] 9 ; body ST` iTerm2-style,
    /// or `ESC ] 777 ; notify ; title ; body ST` rxvt-style). Upstream hands
    /// the parsed `title`/`body` up to the apprt surface, which rate-limits and
    /// delivers the OS notification (gated by `desktop-notifications`); this
    /// trait method is the same seam. `title` is empty for the OSC 9 form.
    fn show_desktop_notification(&mut self, title: &[u8], body: &[u8]) {}
    /// OSC 99, a Kitty desktop notification.
    fn kitty_notification(&mut self, notification: &osc::KittyDesktopNotification) {}
    /// OSC 9;4 ConEmu progress report (`ESC ] 9 ; 4 ; state ; progress ST`).
    /// Upstream surfaces this to the apprt, which renders an in-surface progress
    /// bar (gated by `progress-style`); this trait method is the same seam.
    fn progress_report(&mut self, report: osc::ProgressReport) {}
    /// OSC 7501 query or report.
    fn program_status(&mut self, status: &osc::ProgramStatus) {}
    /// An unrecognized OSC retained by the parser.
    fn unknown_osc(&mut self, sequence: &osc::UnknownOsc) {}

    /// A tmux control-mode notification arrived on the DCS `1000p` seam
    /// (ADR 004 slice 4): the enter/exit lifecycle or a decoded control-mode line
    /// (`%output`, `%begin`/`%end` blocks, `%window-add`, …). Upstream feeds these
    /// straight into the `?*Viewer` (`stream_handler.zig:393`); the Viewer is
    /// app-side (slice 5), so the default is a no-op and `TerminalHandler` queues
    /// them for [`TerminalHandler::take_tmux_notifications`].
    fn tmux(&mut self, notification: Notification) {}

    // ---- reports (queue-emitting) --------------------------------------
    fn device_attributes(&mut self, req: DeviceAttributesReq) {}
    fn device_status(&mut self, req: DeviceStatusReq) {}
    fn request_mode(&mut self, mode: Mode) {}
    /// DECRQCRA (CSI Pi ; Pg ; Pt ; Pl ; Pb ; Pr * y).
    fn request_xt_checksum(&mut self, request: ChecksumRequest) {}
    /// XTCHECKSUM (CSI Ps # y). Only the low five bits are significant.
    fn xt_checksum_extension(&mut self, flags: u8) {}
    fn request_mode_unknown(&mut self, mode_raw: u16, ansi: bool) {}
    fn decrqss(&mut self, setting: dcs::Decrqss) {}
    fn xtversion(&mut self) {}
    fn xtgettcap(&mut self, cmd: &mut dcs::XtGetTcap) {}

    // ---- APC ------------------------------------------------------------
    fn apc_start(&mut self) {}
    fn apc_put(&mut self, byte: u8) {}
    /// Feed a run of consecutive APC-string payload bytes at once. The default
    /// loops [`Handler::apc_put`]; the concrete [`TerminalHandler`] overrides it
    /// with the batched [`apc::Handler::feed_slice`] fast path. This is the sink
    /// for the stream's bulk APC-string path ([`Stream::consume_apc_string`]),
    /// which spares megabyte-scale kitty-graphics payloads the per-byte VT state
    /// machine + dispatch. Port of upstream's `apc_put_slice` action (f6f79acce).
    fn apc_put_slice(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.apc_put(byte);
        }
    }
    fn apc_end(&mut self) {}
    /// Discard the pending APC on CAN, SUB or an interrupting C1 control.
    fn apc_cancel(&mut self) {}

    // ---- DCS ------------------------------------------------------------
    fn dcs_hook(&mut self, dcs: crate::parser::Dcs) {}
    fn dcs_put(&mut self, byte: u8) {}
    fn dcs_unhook(&mut self) {}

    // ---- XTWINOPS size reports (CSI 14/16/18/19/21 t) ----------------------
    fn size_report(&mut self, style: SizeReportStyle) {}
    fn resize_window(&mut self, request: ResizeWindow) {}

    // ---- XTMODKEYS (CSI > Pp ; Pv m) ------------------------------------
    fn modify_key_format(&mut self, format: ModifyKeyFormat) {}
    fn modify_key_query(&mut self) {}
}

/// DECSCUSR cursor styles (`CSI Ps SP q`). Port of `ansi.CursorStyle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorStyle {
    Default,
    BlinkingBlock,
    SteadyBlock,
    BlinkingUnderline,
    SteadyUnderline,
    BlinkingBar,
    SteadyBar,
}

/// Device-attributes request kind (`CSI c`). Port of `device_attributes.Req`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceAttributesReq {
    Primary,
    Secondary,
    Tertiary,
}

/// Device-status request (`CSI n`). Port of `device_status.Request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceStatusReq {
    OperatingStatus,
    CursorPosition,
    ExtendedCursorPosition,
    Printer,
    UserDefinedKeys,
    Keyboard,
    Locator,
    LocatorType,
    MacroSpace,
    MemoryChecksum(u16),
    DataIntegrity,
    MultipleSessions,
    Visibility,
    /// `CSI ? 996 n` — report the current light/dark color scheme (mode 2031
    /// family). The `?` prefix is required.
    ColorScheme,
}

impl DeviceStatusReq {
    fn from_params(params: &[u16], private: bool) -> Option<Self> {
        Some(match (params, private) {
            ([5], false) => Self::OperatingStatus,
            ([6], false) => Self::CursorPosition,
            ([6], true) => Self::ExtendedCursorPosition,
            ([15], true) => Self::Printer,
            ([25], true) => Self::UserDefinedKeys,
            ([26], true) => Self::Keyboard,
            ([55], true) => Self::Locator,
            ([56], true) => Self::LocatorType,
            ([62], true) => Self::MacroSpace,
            ([63], true) => Self::MemoryChecksum(0),
            ([63, id], true) => Self::MemoryChecksum(*id),
            ([75], true) => Self::DataIntegrity,
            ([85], true) => Self::MultipleSessions,
            ([996], true) => Self::ColorScheme,
            ([998], true) => Self::Visibility,
            _ => return None,
        })
    }
}

/// The OS color scheme, reported in response to `CSI ? 996 n` (and mode 2031
/// change notifications). Port of `device_status.ColorScheme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorScheme {
    Light,
    Dark,
}

/// XTMODKEYS key-modifier format (`CSI > Pp ; Pv m`). Port of
/// `ansi.ModifyKeyFormat`. Only `OtherKeysNumeric` has a terminal-state effect
/// in this port (it drives `flags.modify_other_keys_2`); the rest are tracked
/// so the dispatch is faithful and future subparams can hang off them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifyKeyFormat {
    Legacy,
    CursorKeys,
    FunctionKeys,
    OtherKeysNone,
    OtherKeysNumericExcept,
    OtherKeysNumeric,
}

/// Resolve `CSI > Pp ; Pv m` params into a [`ModifyKeyFormat`], or `None` if
/// the request is invalid (unknown resource, or 3+ params). Port of the inline
/// switch in `stream.zig`'s modify_key_format branch.
fn modify_key_format_from_params(params: &[u16]) -> Option<ModifyKeyFormat> {
    // No params → reset to legacy.
    if params.is_empty() {
        return Some(ModifyKeyFormat::Legacy);
    }
    if params.len() > 2 {
        return None;
    }
    let mut format = match params[0] {
        0 => ModifyKeyFormat::Legacy,
        1 => ModifyKeyFormat::CursorKeys,
        2 => ModifyKeyFormat::FunctionKeys,
        4 => ModifyKeyFormat::OtherKeysNone,
        _ => return None,
    };
    // The only supported subparam is `other_keys` = 2 → numeric.
    if params.len() == 2 && format == ModifyKeyFormat::OtherKeysNone && params[1] == 2 {
        format = ModifyKeyFormat::OtherKeysNumeric;
    }
    Some(format)
}

/// XTWINOPS size-report style (`CSI 14/16/18/19/21 t`). Port of
/// `csi.SizeReportStyle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeReportStyle {
    /// `CSI 14 t` — text-area size in pixels.
    Csi14t,
    /// `CSI 16 t` — cell size in pixels.
    Csi16t,
    /// `CSI 18 t` — text-area size in characters.
    Csi18t,
    /// Screen size in characters, approximated by the text area.
    Csi19t,
    /// `CSI 21 t` — window title report.
    Csi21t,
}

/// Cell dimensions in pixels, supplied by the embedder for XTWINOPS pixel/cell
/// size reports (`CSI 14/16/18/19 t`). The terminal derives the text-area pixel
/// size as `columns × width` / `rows × height`. Port of the `cell_width`/
/// `cell_height` fields of `size_report.Size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub width: u32,
    pub height: u32,
}

impl Size {
    fn height_px(self) -> u64 {
        u64::from(self.rows) * u64::from(self.cell_height)
    }

    fn width_px(self) -> u64 {
        u64::from(self.columns) * u64::from(self.cell_width)
    }

    fn in_band(self) -> String {
        format!(
            "\x1b[48;{};{};{};{}t",
            self.rows,
            self.columns,
            self.height_px(),
            self.width_px()
        )
    }
}

/// The stream: composes decoder + parser and routes parser actions to a
/// [`Handler`]. Port of `Stream(Handler)`.
pub struct Stream<H: Handler> {
    pub handler: H,
    parser: Parser,
    utf8: Utf8Decoder,
    /// The structured OSC parser (fed by the raw OscStart/OscPut/OscEnd
    /// events; see `docs/analysis/osc.md`).
    osc: osc::Parser,
    /// DCS handler (hook/put/unhook -> Command).
    dcs: dcs::Handler,
    /// Scratch codepoint buffer for the decode-until-control-seq bulk path
    /// (`feed`). Sized like upstream's 4096-codepoint `cp_buf`.
    cp_buf: Box<[u32; CP_BUF_LEN]>,
    continuation: crate::saved_state::Tracker,
}

/// Bulk-decode codepoint buffer length (matches upstream's `cp_buf` in
/// `nextSlice`). Boxed so the `Stream` struct stays small on the stack.
const CP_BUF_LEN: usize = 4096;

/// ASCII runs at least this long are printed as bytes even next to other text.
/// Shorter ones are decoded together with it, because every print call has a
/// fixed cost and `print_slice` handles changing widths itself.
const ASCII_RUN_MIN: usize = 16;

impl Stream<TerminalHandler> {
    /// Opt into glyph APCs. Disabling releases all session registrations,
    /// but an already identified request can still complete. Change this
    /// setting between sequences. As in the C library, disabling updates the
    /// glossary generation without setting the terminal redraw flag.
    pub fn set_glyph_protocol(&mut self, enabled: bool) {
        self.handler
            .apc_handler
            .enable(apc::Protocol::Glyph, enabled);
        if !enabled {
            self.handler.terminal.glyph_glossary.clear();
        }
    }

    /// Capture at most this many bytes of each unrecognized OSC or APC.
    /// Zero disables capture for that family. Set before starting a sequence.
    pub fn set_unknown_limits(&mut self, osc: usize, apc: usize) {
        self.osc.unknown_max_bytes = osc;
        self.handler.apc_handler.unknown_max_bytes = apc;
    }

    /// Drop APC sequences for `protocol` with a longer payload than this. `None` restores the
    /// default.
    pub fn set_apc_max_bytes(&mut self, protocol: apc::Protocol, limit: Option<usize>) {
        let limit = limit.unwrap_or(protocol.default_max_bytes());
        self.handler.apc_handler.set_max_bytes(protocol, limit);
    }
}

impl<H: Handler> Stream<H> {
    pub fn new(handler: H) -> Self {
        Self {
            handler,
            parser: Parser::new(),
            utf8: Utf8Decoder::new(),
            // Allocator-permitting parser so OSC 4/52/… don't spuriously
            // invalidate (matches ghostty's `osc.Parser` with an allocator).
            osc: osc::Parser::with_allocator(),
            dcs: dcs::Handler::new(),
            cp_buf: Box::new([0u32; CP_BUF_LEN]),
            continuation: Default::default(),
        }
    }

    /// Feed a slice of bytes. Printable ASCII borrows the input, while
    /// multibyte text is decoded into a reusable buffer. Partial UTF-8
    /// and VT sequences resume on the next call.
    pub fn feed(&mut self, input: &[u8]) {
        self.feed_inner::<false>(input, Boundaries::empty());
        self.track_input(input);
    }

    pub fn set_continuation_max_bytes(&mut self, limit: usize) {
        self.continuation.configure(limit, self.is_ground());
    }
    pub fn continuation_max_bytes(&self) -> usize {
        self.continuation.max_bytes
    }
    pub fn continuation(&self) -> Result<Vec<u8>, crate::saved_state::ContinuationError> {
        self.continuation.continuation()
    }
    #[inline]
    fn track_input(&mut self, input: &[u8]) {
        if self.continuation.max_bytes != 0 {
            self.continuation.track(
                input,
                (self.parser.state() != State::Ground, self.utf8.is_partial()),
            );
        }
    }

    /// Feed input that isn't part of the stream, such as the contents of a restored screen. It is
    /// parsed on its own, so it can't mix with a sequence that the stream is in the middle of.
    pub fn feed_separate(&mut self, input: &[u8]) {
        let parser = std::mem::take(&mut self.parser);
        let utf8 = std::mem::replace(&mut self.utf8, Utf8Decoder::new());
        let osc = std::mem::replace(&mut self.osc, osc::Parser::with_allocator());
        let dcs = std::mem::take(&mut self.dcs);
        self.feed(input);
        (self.parser, self.utf8, self.osc, self.dcs) = (parser, utf8, osc, dcs);
    }

    /// Compile boundary tracking out of the ordinary feed path.
    fn feed_inner<const UNTIL: bool>(
        &mut self,
        input: &[u8],
        boundaries: Boundaries,
    ) -> Option<Stop> {
        let mut offset = 0;

        while offset < input.len() {
            // Drain any partial UTF-8 sequence carried across a previous call
            // or run: process byte-at-a-time until the decoder is idle.
            while self.utf8.is_partial() {
                if offset >= input.len() {
                    return None;
                }
                self.next_utf8(input[offset]);
                offset += 1;
            }

            // If we're not in ground state (mid control sequence), process
            // per-byte until we return to ground.
            while self.parser.state() != State::Ground {
                if offset >= input.len() {
                    return None;
                }

                // Fast path: "ESC [" is by far the most common escape prefix,
                // so handle the '[' inline rather than paying a `next_non_utf8`
                // call to advance Escape -> CsiEntry. Port of the inline "ESC ["
                // match in upstream `consumeUntilGround` (300f42c7a).
                if self.parser.state() == State::Escape && input[offset] == b'[' {
                    self.parser.enter_csi_entry();
                    offset += 1;
                    continue;
                }

                // Fast path for the single byte in CsiEntry (right after
                // "ESC ["): a digit, private marker, empty param, or a
                // parameterless final. Dispatches finals directly without
                // materializing the parser's `[Option<Action>; 3]` return.
                // Port of upstream `csiEntryByte` (1a88f3622 + 300f42c7a).
                if self.parser.state() == State::CsiEntry {
                    let (handled, action) = self.parser.csi_entry_byte(input[offset]);
                    if handled {
                        offset += 1;
                        if let Some(Action::CsiDispatch(csi)) = action {
                            Self::csi_dispatch(&mut self.handler, &csi);
                        }
                        continue;
                    }
                    // Not a fast-path byte: fall through to the per-byte path.
                }

                // Bulk-consume CSI parameter bytes (digits/separators and the
                // final byte) without stepping the parser byte-by-byte. This is
                // the hot path for control-dense streams (SGR params, cursor
                // moves). Port of `consumeUntilGround`'s `consumeCsiParams`
                // call. On the final byte it yields the CSI dispatch directly.
                if self.parser.state() == State::CsiParam {
                    let (consumed, action) = self.parser.bulk_consume_csi_params(&input[offset..]);
                    if let Some(action) = action {
                        offset += consumed;
                        if let Action::CsiDispatch(csi) = action {
                            Self::csi_dispatch(&mut self.handler, &csi);
                        }
                        continue;
                    }
                    offset += consumed;
                    // Two ways to reach here with no action:
                    //  - stopped at a non-parameter byte, still in CsiParam:
                    //    fall through to the per-byte path to handle it;
                    //  - a final byte that was DROPPED (e.g. a colon separator
                    //    with a non-'m' final) was consumed, returning to
                    //    Ground: the next byte is a ground byte and MUST go
                    //    through the UTF-8 decoder, not `next_non_utf8`
                    //    (`Parser::next`) — so re-enter the outer loop and let
                    //    the ground path take it. Missing this routed non-ASCII
                    //    ground bytes through the parser (found by the feed-vs-
                    //    state-machine differential fuzz).
                    if self.parser.state() == State::Ground {
                        if let Some(dropped) = self.parser.take_dropped() {
                            self.log_dropped(dropped);
                        }
                        continue;
                    }
                    if offset >= input.len() {
                        return None;
                    }
                }

                // Bulk-consume APC-string payload bytes into a single
                // `apc_put_slice`. APC payloads (e.g. kitty graphics images) can
                // be megabytes of base64, so per-byte dispatch through the VT
                // state machine + handler is far too slow. Port of upstream's
                // `sos_pm_apc_string` fast path in `consumeUntilGround`
                // (f6f79acce). Unlike upstream this is unguarded: our `Handler`
                // has no per-byte `vtRaw`/inspector hook (the CSI fast paths
                // above are likewise unconditional), so batching is transparent.
                if self.parser.state() == State::SosPmApcString {
                    offset += self.consume_apc_string(&input[offset..]);
                    if offset >= input.len() {
                        return None;
                    }
                    // For boundary requests, keep the terminating byte
                    // on the common transition path below.
                    if !UNTIL && matches!(input[offset], 0x1b | 0x9c) {
                        if input[offset] == 0x1b {
                            self.parser.clear();
                            self.parser.set_state(State::Escape);
                        } else {
                            self.parser.set_state(State::Ground);
                        }
                        self.handler.apc_end();
                        offset += 1;
                        continue;
                    }
                }

                if self.parser.state() == State::OscString {
                    // OSC carries raw UTF-8, including high bytes that resemble
                    // C1 controls. Only a C0 requires the transition table.
                    let len = payload_len::<false>(&input[offset..]);
                    self.osc.next_slice(&input[offset..offset + len]);
                    offset += len;
                    if offset == input.len() {
                        return None;
                    }
                }

                let before = self.parser.state();
                let byte = input[offset];
                self.next_non_utf8(byte);
                offset += 1;
                if UNTIL
                    && before != self.parser.state()
                    && let Some(stop) =
                        Stop::transition(boundaries, before, self.parser.state(), byte, offset)
                {
                    return Some(stop);
                }
            }

            // Both inner loops have drained. This also catches CSI fast
            // paths, including a final dropped for malformed parameters.
            if UNTIL && boundaries.contains(Boundaries::GROUND) {
                return Some(Stop::ground(offset));
            }

            // Text and control characters other than ESC stay in ground, so go on
            // here without the checks above until something can leave it.
            while let Some(&byte) = input.get(offset) {
                // Printable ASCII goes straight from the input to the sink.
                // The control and high-byte cases never call the run scanner.
                match byte {
                    0x00..=0x1f => {
                        self.handle_codepoint(char::from(byte));
                        offset += 1;
                        if byte == 0x1b {
                            break;
                        }
                    }
                    0x20..=0x7f => {
                        let run = payload_len::<true>(&input[offset..]);
                        let end = offset + run;
                        if run < ASCII_RUN_MIN && input.get(end).is_some_and(|b| *b >= 0x80) {
                            let (consumed, decoded) = self.decode_run(&input[offset..]);
                            self.dispatch_ground_run(decoded);
                            offset += consumed;
                            // The run can end inside a UTF-8 sequence.
                            break;
                        }
                        self.handler.print_ascii(&input[offset..end]);
                        offset = end;
                    }
                    _ => {
                        let (consumed, decoded) = self.decode_run(&input[offset..]);
                        self.dispatch_ground_run(decoded);
                        offset += consumed;
                        break;
                    }
                }
                // Boundaries are reported after each step.
                if UNTIL {
                    break;
                }
            }
        }
        None
    }

    /// Bulk-consume APC-string payload bytes and dispatch them as a single
    /// [`Handler::apc_put_slice`]. Returns the number of bytes consumed. Stops
    /// at the first byte that is not an apc_put byte in the parse table, leaving
    /// it for the caller to process through the state machine: CAN (0x18), SUB
    /// (0x1A), ESC (0x1B) exit or abort the string state, and 0x80..=0xFF are
    /// ignored by the table (not payload), so none can be bulk-consumed. This is
    /// the exact complement of the `SosPmApcString` `ApcPut` transitions in
    /// `parser::table` (0x00..=0x17, 0x19, 0x1C..=0x7F). Port of upstream
    /// `consumeApcString` (f6f79acce; SIMD scan added in 8c523ed03).
    ///
    /// The parser state is intentionally *not* stepped for the consumed run:
    /// apc_put bytes are `SosPmApcString -> SosPmApcString` self-transitions with
    /// no collect/param side effects, so scanning + one slice dispatch is
    /// byte-for-byte equivalent to feeding each through `Parser::next`.
    fn consume_apc_string(&mut self, input: &[u8]) -> usize {
        debug_assert_eq!(self.parser.state(), State::SosPmApcString);

        // SIMD prescan advances over whole vectors of apc_put bytes; the scalar
        // loop then finds the exact boundary in the (partial) vector where a
        // non-apc_put byte first appears. On targets without a vector path the
        // prescan returns 0 and the scalar loop does all the work.
        let mut end = apc_scan_prefix(input);
        while end < input.len() {
            match input[end] {
                // Not apc_put bytes: CAN/SUB/ESC and most C1 exit or abort the
                // state; 0x80..=0xFF are ignored by the table.
                0x18 | 0x1A | 0x1B | 0x80..=0xFF => break,
                // Everything else is an apc_put byte.
                _ => end += 1,
            }
        }

        if end > 0 {
            self.handler.apc_put_slice(&input[..end]);
        }
        end
    }

    /// Decode text up to a C0 control or an ASCII run of [`ASCII_RUN_MIN`]
    /// bytes, which the input must not start with. Returns the bytes consumed
    /// and the codepoints decoded. An incomplete sequence stays in the DFA
    /// across feeds.
    fn decode_run(&mut self, input: &[u8]) -> (usize, usize) {
        debug_assert!(!self.utf8.is_partial() && input[0] >= 0x20);
        let cap = self.cp_buf.len();
        let mut n = 0;
        let mut i = 0;
        while i < input.len() && n < cap {
            let byte = input[i];
            if byte < 0x80 && !self.utf8.is_partial() {
                let run = payload_len::<true>(&input[i..]);
                if run == 0 || run >= ASCII_RUN_MIN {
                    break;
                }
                let run = run.min(cap - n);
                for (cp, b) in self.cp_buf[n..n + run].iter_mut().zip(&input[i..]) {
                    *cp = u32::from(*b);
                }
                n += run;
                i += run;
                continue;
            }
            if !self.utf8.is_partial() {
                let mut advanced = false;
                // `input[i] >= 0x80` holds on entry (we are past the ASCII run
                // and not partial); the guard is for subsequent iterations.
                //
                // Interior fast region: while at least 4 bytes remain, a
                // well-formed sequence is fully in bounds, so decode without
                // per-byte bounds checks. Same acceptance logic as the checked
                // path, so behavior is identical.
                // Runs of three-byte sequences first: most CJK text is only those.
                let (seqs, _) = input[i..].as_chunks::<3>();
                for (cp, seq) in self.cp_buf[n..].iter_mut().zip(seqs) {
                    let Some(c) = decode_three_bytes(*seq) else {
                        break;
                    };
                    *cp = c;
                    n += 1;
                    i += 3;
                    advanced = true;
                }
                while n < cap && i + 4 <= input.len() && input[i] >= 0x80 {
                    // SAFETY: `i + 4 <= input.len()` guaranteed by the loop
                    // condition.
                    match unsafe { decode_wellformed_multibyte_unchecked(input, i) } {
                        Some((cp, len)) => {
                            self.cp_buf[n] = cp;
                            n += 1;
                            i += len;
                            advanced = true;
                        }
                        None => break,
                    }
                }
                // Tail: fewer than 4 bytes remain (or cap reached). The checked
                // variant handles the end of the buffer, where a sequence may be
                // truncated (→ defers to the DFA for cross-chunk partial state).
                while n < cap && i < input.len() && input[i] >= 0x80 {
                    match decode_wellformed_multibyte(&input[i..]) {
                        Some((cp, len)) => {
                            self.cp_buf[n] = cp;
                            n += 1;
                            i += len;
                            advanced = true;
                        }
                        None => break,
                    }
                }
                if advanced {
                    continue;
                }
            }

            let (cp, consumed) = self.utf8.next(byte);
            if consumed {
                i += 1;
            }
            match cp {
                Some(c) => {
                    self.cp_buf[n] = c as u32;
                    n += 1;
                }
                None => {
                    // Mid-sequence. If the input ended mid-sequence, stop; the
                    // decoder keeps its partial state and feed's drain loop
                    // finishes it next call. Otherwise keep decoding.
                    if i >= input.len() {
                        break;
                    }
                }
            }
        }
        (i, n)
    }

    /// Dispatch the first `cp_count` codepoints of `self.cp_buf` produced by
    /// [`Self::decode_run`]: execute C0, ignore UTF-8-decoded
    /// C1, and hand each maximal run of printable codepoints to
    /// `Handler::print_slice` in one call. Port of the inner emit loop of
    /// `nextSliceCapped`.
    fn dispatch_ground_run(&mut self, cp_count: usize) {
        let mut i = 0;
        while i < cp_count {
            let cp = self.cp_buf[i];
            if is_ground_control(cp) {
                if cp <= 0x1f {
                    self.execute(cp as u8);
                } else {
                    self.ignore_c1(cp);
                }
                i += 1;
                continue;
            }
            let end = i + printable_len(&self.cp_buf[i..cp_count]);
            // Disjoint borrow: `cp_buf` and `handler` are separate fields, so
            // split the struct borrow to hand the run slice to the handler.
            let Self {
                cp_buf, handler, ..
            } = self;
            handler.print_slice(&cp_buf[i..end]);
            i = end;
        }
    }

    /// Feed one byte. Port of `next`.
    pub fn next(&mut self, c: u8) {
        if self.parser.state() == State::Ground {
            self.next_utf8(c);
        } else {
            self.next_non_utf8(c);
        }
        self.track_input(&[c]);
    }

    /// Ground-state byte: run the UTF-8 decoder. Port of `nextUtf8`.
    fn next_utf8(&mut self, c: u8) {
        let (cp, consumed) = self.utf8.next(c);
        if let Some(cp) = cp {
            self.handle_codepoint(cp);
        }
        if !consumed {
            let (cp, consumed) = self.utf8.next(c);
            debug_assert!(consumed, "decoder must consume on retry");
            if let Some(cp) = cp {
                self.handle_codepoint(cp);
            }
        }
    }

    /// A decoded codepoint in ground state. Port of `handleCodepoint`.
    fn handle_codepoint(&mut self, c: char) {
        let cp = c as u32;
        if is_ground_control(cp) {
            match cp {
                0x1b => {
                    self.parser.set_state(State::Escape);
                    self.parser.clear();
                }
                0x00..=0x1f => self.execute(cp as u8),
                _ => self.ignore_c1(cp),
            }
            return;
        }
        self.handler.print(cp);
    }

    /// Report a C1 control decoded from UTF-8, which is ignored, as in xterm.
    #[cold]
    #[inline(never)]
    fn ignore_c1(&self, cp: u32) {
        self.handler.log().once(0x80, |m| {
            m.text(format_args!(
                "ignoring UTF-8-decoded C1 controls, first: 0x{cp:x}"
            ));
        });
    }

    /// Report input that the parser dropped.
    #[cold]
    #[inline(never)]
    fn log_dropped(&self, dropped: Dropped) {
        let log = self.handler.log();
        match dropped {
            Dropped::Intermediate => {
                log.warn("parser", format_args!("invalid intermediates count"));
            }
            Dropped::Csi {
                final_byte,
                in_stream,
            } => {
                let scope = if in_stream { "stream" } else { "parser" };
                let csi = self.parser.csi(final_byte);
                log.warn(
                    scope,
                    format_args!(
                        "CSI colon or mixed separators only allowed for 'm' command, got: {csi}"
                    ),
                );
            }
        }
    }

    /// A non-ground-state byte goes through the parser. Port of the general
    /// `nextNonUtf8` path (the CSI fast paths are omitted; see module docs).
    fn next_non_utf8(&mut self, c: u8) {
        // Convert the three borrowed actions into owned `Emitted` values so
        // the parser borrow ends before we call `&mut self` handler methods.
        // The parser's slices are stable until the next `next()`, so copying
        // them here is behavior-equivalent to Zig's borrow-until-next-call
        // contract — we just make the copy explicit for the borrow checker.
        let emitted: [Option<Emitted>; 3] = {
            let actions = self.parser.next(c);
            actions.map(|a| a.map(Emitted::from_action))
        };
        if let Some(dropped) = self.parser.take_dropped() {
            self.log_dropped(dropped);
        }

        for e in emitted {
            let Some(e) = e else { continue };
            match e {
                Emitted::Print(p) => self.handler.print(p as u32),
                Emitted::Execute(code) => self.execute(code),
                Emitted::Csi(csi) => Self::csi_dispatch(&mut self.handler, &csi.borrow()),
                Emitted::Esc(esc) => self.esc_dispatch(&esc),

                Emitted::OscStart => self.osc.reset(),
                Emitted::OscPut(b) => self.osc.next(b),
                Emitted::OscEnd(term) => {
                    if matches!(term, 0x18 | 0x1a) {
                        self.osc.reset();
                    } else if let Some(cmd) = self.osc.end_with_log(Some(term), self.handler.log())
                    {
                        self.osc_dispatch(cmd);
                    }
                }

                Emitted::DcsHook(d) => {
                    let hook = crate::parser::Dcs {
                        intermediates: d.intermediates(),
                        params: d.params(),
                        final_byte: d.final_byte,
                    };
                    if let Some(cmd) = self.dcs.hook_with_log(hook, self.handler.log()) {
                        self.dcs_command(cmd);
                    }
                }
                Emitted::DcsPut(b) => {
                    if let Some(cmd) = self.dcs.put_with_log(b, self.handler.log()) {
                        self.dcs_command(cmd);
                    }
                }
                Emitted::DcsUnhook => {
                    if let Some(cmd) = self.dcs.unhook() {
                        self.dcs_command(cmd);
                    }
                }

                Emitted::ApcStart => self.handler.apc_start(),
                Emitted::ApcPut(b) => self.handler.apc_put(b),
                Emitted::ApcEnd if matches!(c, 0x1b | 0x9c) => self.handler.apc_end(),
                Emitted::ApcEnd => self.handler.apc_cancel(),
            }
        }
    }

    fn dcs_command(&mut self, cmd: dcs::Command) {
        match cmd {
            dcs::Command::Decrqss(setting) => self.handler.decrqss(setting),
            dcs::Command::XtGetTcap(mut cmd) => self.handler.xtgettcap(&mut cmd),
            // tmux control-mode notifications are queued for the app-tails Viewer
            // (ADR 004 slice 5) to drain via `take_tmux_notifications`. Upstream
            // dispatches these to the `?*Viewer` in `stream_handler.zig:393`; the
            // Viewer is app-side, so the engine just surfaces the stream.
            dcs::Command::Tmux(n) => self.handler.tmux(n),
        }
    }

    // ---- C0 execute (port of `execute`) --------------------------------
    fn execute(&mut self, c: u8) {
        // C1 (8-bit) controls are equivalent to ESC + (c - 0x40).
        if c > 0x7F {
            return self.execute_c1(c);
        }

        match c {
            // NUL/SOH/STX ignored.
            0x00..=0x02 => {}
            0x05 => self.handler.enquiry(),         // ENQ
            0x07 => self.handler.bell(),            // BEL
            0x08 => self.handler.backspace(),       // BS
            0x09 => self.handler.horizontal_tab(1), // HT
            0x0A..=0x0C => self.handler.linefeed(), // LF/VT/FF
            0x0D => self.handler.carriage_return(), // CR
            0x0E => self.handler.invoke_charset(
                crate::charsets::ActiveSlot::Gl,
                crate::charsets::Slots::G1,
                false,
            ), // SO
            0x0F => self.handler.invoke_charset(
                crate::charsets::ActiveSlot::Gl,
                crate::charsets::Slots::G0,
                false,
            ), // SI
            _ => self.ignore_c0(c),
        }
    }

    #[cold]
    #[inline(never)]
    fn execute_c1(&mut self, c: u8) {
        let escape = char::from(c - 0x40);
        self.handler.log().info(
            "stream",
            format_args!("executing C1 0x{c:x} as ESC {escape}"),
        );
        self.esc_dispatch(&EscOwned {
            intermediates: [0; MAX_INTERMEDIATE],
            intermediates_len: 0,
            final_byte: c - 0x40,
        });
    }

    #[cold]
    #[inline(never)]
    fn ignore_c0(&self, c: u8) {
        self.handler.log().once(c.into(), |m| {
            m.text(format_args!("invalid C0 character, ignoring: 0x{c:x}"));
        });
    }
}

// -------------------------------------------------------------------------
// CSI / ESC / OSC dispatch (port of csiDispatch / escDispatch / oscDispatch)
// -------------------------------------------------------------------------

impl<H: Handler> Stream<H> {
    /// Port of `csiDispatch`. Routes on the final byte + intermediates. The
    /// messages, including those that name another command, are upstream's.
    fn csi_dispatch(handler: &mut H, input: &Csi<'_>) {
        let params: &[u16] = input.params;
        let intermediates: &[u8] = input.intermediates;

        // The commands that take one count, 1 if omitted, and nothing else. The
        // arguments are the names of the command in upstream's messages.
        macro_rules! count {
            ($name:literal, $command:literal) => {
                match (intermediates, params) {
                    (b"", []) => 1,
                    (b"", [v]) => *v,
                    (b"", _) => {
                        return warn(
                            handler,
                            format_args!(concat!("invalid ", $command, " command: {}"), input),
                        );
                    }
                    _ => return unimplemented_csi(handler, $name, input),
                }
            };
        }

        match input.final_byte {
            // CUU
            b'A' | b'k' => handler.cursor_up(count!('A', "cursor up")),
            // CUD
            b'B' => handler.cursor_down(count!('B', "cursor down")),
            // CUF
            b'C' => handler.cursor_right(count!('C', "cursor right")),
            // CUB
            b'D' | b'j' => handler.cursor_left(count!('D', "cursor left")),
            // CNL
            b'E' => {
                handler.cursor_down(count!('E', "cursor up"));
                handler.carriage_return();
            }
            // CPL
            b'F' => {
                handler.cursor_up(count!('F', "cursor down"));
                handler.carriage_return();
            }
            // HPA
            b'G' | b'`' => handler.cursor_col(count!('G', "HPA")),
            // CUP
            b'H' | b'f' => match (intermediates, params) {
                (b"", []) => handler.cursor_pos(1, 1),
                (b"", [row]) => handler.cursor_pos(*row, 1),
                (b"", [row, col]) => handler.cursor_pos(*row, *col),
                (b"", _) => warn(handler, format_args!("invalid CUP command: {input}")),
                _ => unimplemented_csi(handler, 'H', input),
            },
            // CHT
            b'I' => handler.horizontal_tab(count!('I', "horizontal tab")),
            // ED
            b'J' => {
                let mode = match params {
                    [] => Some(EraseDisplay::Below),
                    [mode] => erase_display_from_param(*mode),
                    _ => None,
                };
                match (mode, protected_from_intermediates(intermediates)) {
                    (Some(mode), Some(protected)) => handler.erase_display(mode, protected),
                    _ => warn(
                        handler,
                        format_args!("invalid erase display command: {input}"),
                    ),
                }
            }
            // EL
            b'K' => {
                let mode = match params {
                    [] => Some(EraseLine::Right),
                    [mode @ 0..3] => Some(EraseLine::from_param(*mode as u8)),
                    _ => None,
                };
                match (mode, protected_from_intermediates(intermediates)) {
                    (Some(mode), Some(protected)) => handler.erase_line(mode, protected),
                    _ => warn(handler, format_args!("invalid erase line command: {input}")),
                }
            }
            // IL
            b'L' => handler.insert_lines(count!('L', "IL")),
            // DL
            b'M' => handler.delete_lines(count!('M', "DL")),
            // DCH
            b'P' => handler.delete_chars(count!('P', "delete characters")),
            // SU
            b'S' => handler.scroll_up(count!('S', "scroll up")),
            // SD
            b'T' => handler.scroll_down(count!('T', "scroll down")),
            // CTC (tab set/clear/reset)
            b'W' => match (intermediates, params) {
                (b"", [] | [0]) => handler.tab_set(),
                (b"", _) => {
                    match params {
                        [2] => handler.tab_clear(TabClear::Current),
                        [5] => handler.tab_clear(TabClear::All),
                        _ => {}
                    }
                    // Upstream sends this for the valid commands above as well.
                    warn(
                        handler,
                        format_args!("invalid cursor tabulation control: {input}"),
                    );
                }
                (b"?", [5]) => handler.tab_reset(),
                ([_], _) => warn(
                    handler,
                    format_args!("invalid cursor tabulation control: {input}"),
                ),
                _ => unimplemented_csi(handler, 'W', input),
            },
            // ECH
            b'X' => handler.erase_chars(count!('X', "erase characters")),
            // CBT
            b'Z' => handler.horizontal_tab_back(count!('Z', "horizontal tab back")),
            // HPR
            b'a' => handler.cursor_col_relative(count!('a', "HPR")),
            // REP (repeat previous char). Port of the `'b'` prong.
            b'b' => handler.print_repeat(count!('b', "print repeat")),
            // DA
            b'c' => match intermediates {
                b"" => handler.device_attributes(DeviceAttributesReq::Primary),
                b">" => handler.device_attributes(DeviceAttributesReq::Secondary),
                b"=" => handler.device_attributes(DeviceAttributesReq::Tertiary),
                _ => {
                    let key = params.first().copied().unwrap_or_default();
                    handler.log().once(key, |m| {
                        m.text(format_args!("invalid device attributes command: {input}"));
                    });
                }
            },
            // VPA
            b'd' => handler.cursor_row(count!('d', "VPA")),
            // VPR
            b'e' => handler.cursor_row_relative(count!('e', "VPR")),
            // TBC
            b'g' => match (intermediates, params) {
                (b"", [] | [0]) => handler.tab_clear(TabClear::Current),
                (b"", [3]) => handler.tab_clear(TabClear::All),
                (b"", [mode @ 0..=0xff]) => {
                    // This is how Zig prints an enum value that has no name.
                    let mode = format_args!("@fromBackingInt({mode})");
                    warn(handler, format_args!("unknown tab clear mode: {mode}"));
                }
                (b"", [mode]) => warn(handler, format_args!("invalid tab clear mode: {mode}")),
                (b"", _) => warn(handler, format_args!("invalid tab clear command: {input}")),
                _ => unimplemented_csi(handler, 'g', input),
            },
            // SM / RM
            b'h' | b'l' => {
                let Some(ansi) = mode_ansi(intermediates) else {
                    return warn(handler, format_args!("invalid set mode command: {input}"));
                };
                for &m in params {
                    match modes::mode_from_int(m, ansi) {
                        Some(mode) => handler.set_mode(mode, input.final_byte == b'h'),
                        None => handler.log().once(m, |message| {
                            message.text(format_args!("unimplemented mode: {m}"));
                        }),
                    }
                }
            }
            // SGR / XTMODKEYS
            b'm' => match intermediates {
                b"" => handler.set_attributes(sgr::Parser {
                    params,
                    params_sep: input.params_sep,
                    idx: 0,
                }),
                // XTMODKEYS `CSI > Pp ; Pv m`. No params resets to legacy;
                // otherwise params[0] selects the resource. Only the
                // `other_keys` numeric form (`CSI > 4 ; 2 m`) has a
                // terminal-state effect. Port of `stream.zig`'s `'>'`
                // modify_key_format branch.
                b">" => match modify_key_format_from_params(params) {
                    Some(format) => handler.modify_key_format(format),
                    None => warn(handler, format_args!("invalid setModifyKeyFormat: {input}")),
                },
                b"?" => match params {
                    [4] => handler.modify_key_query(),
                    [resource] => handler.log().once(*resource, |m| {
                        m.text(format_args!("unsupported XTQMODKEYS resource: {input}"));
                    }),
                    _ => warn(handler, format_args!("invalid XTQMODKEYS: {input}")),
                },
                [byte] => handler.log().once(u16::from(*byte), |m| {
                    m.text(format_args!("unknown CSI m with intermediate: {byte}"));
                }),
                _ => unimplemented_csi(handler, 'm', input),
            },
            // Only DECCKSR accepts a second parameter.
            b'n' => match intermediates {
                [] | [b'?', ..] => {
                    if params.is_empty() || params.len() > 2 || intermediates.len() < 2 {
                        match DeviceStatusReq::from_params(params, intermediates == b"?") {
                            Some(req) => handler.device_status(req),
                            None => warn(
                                handler,
                                format_args!("invalid device status report command: {input}"),
                            ),
                        }
                    } else {
                        warn(handler, format_args!("invalid set mode command: {input}"));
                    }
                }
                b">" => handler.modify_key_format(ModifyKeyFormat::OtherKeysNumericExcept),
                [byte] => warn(
                    handler,
                    format_args!("unknown CSI n with intermediate: {byte}"),
                ),
                _ => unimplemented_csi(handler, 'n', input),
            },
            b'p' => match (intermediates, params) {
                // DECSTR
                (b"!", []) => handler.soft_reset(),
                (b"!", _) => warn(handler, format_args!("invalid DECSTR command: {input}")),
                // DECRQM. Retain all 16 bits even for an unknown mode.
                (b"$" | b"?$", [raw]) => {
                    let ansi = intermediates == b"$";
                    match modes::mode_from_int(*raw, ansi) {
                        Some(m) => handler.request_mode(m),
                        None => handler.request_mode_unknown(*raw, ansi),
                    }
                }
                (b"$" | b"?$", _) => {
                    warn(handler, format_args!("invalid DECRQM command: {input}"));
                }
                _ => unimplemented_csi(handler, 'p', input),
            },
            // DECSCUSR / DECSCA / XTVERSION
            b'q' => match intermediates {
                b" " => match params {
                    [] => handler.cursor_style(CursorStyle::Default),
                    [style] => match cursor_style_from_param(*style) {
                        Some(style) => handler.cursor_style(style),
                        None => {
                            warn(handler, format_args!("invalid cursor style value: {style}"));
                        }
                    },
                    _ => warn(
                        handler,
                        format_args!("invalid set cursor style command: {input}"),
                    ),
                },
                b"\"" => match params {
                    [] | [0 | 2] => handler.protected_mode(crate::terminal::ProtectedMode::Off),
                    [1] => handler.protected_mode(crate::terminal::ProtectedMode::Dec),
                    _ => warn(
                        handler,
                        format_args!("invalid set protected mode command: {input}"),
                    ),
                },
                b">" => handler.xtversion(),
                [_] => unimplemented_csi(handler, 'q', input),
                _ => unimplemented_csi(handler, 'p', input),
            },
            // DECSTBM / DECRSM
            b'r' => match (intermediates, params) {
                (b"", []) => handler.top_and_bottom_margin(0, 0),
                (b"", [top]) => handler.top_and_bottom_margin(*top, 0),
                (b"", [top, bottom]) => handler.top_and_bottom_margin(*top, *bottom),
                (b"", _) => warn(handler, format_args!("invalid DECSTBM command: {input}")),
                (b"?", _) => {
                    for &m in params {
                        match modes::mode_from_int(m, false) {
                            Some(mode) => handler.restore_mode(mode),
                            None => warn(handler, format_args!("unimplemented restore mode: {m}")),
                        }
                    }
                }
                _ => unknown_csi_s(handler, input),
            },
            // DECSLRM / DECSC-save-mode / XTSHIFTESCAPE
            b's' => match (intermediates, params) {
                (b"", []) => handler.left_and_right_margin_ambiguous(),
                (b"", [left]) => handler.left_and_right_margin(*left, 0),
                (b"", [left, right]) => handler.left_and_right_margin(*left, *right),
                (b"", _) => warn(handler, format_args!("invalid DECSLRM command: {input}")),
                (b"?", _) => {
                    for &m in params {
                        match modes::mode_from_int(m, false) {
                            Some(mode) => handler.save_mode(mode),
                            None => warn(handler, format_args!("unimplemented save mode: {m}")),
                        }
                    }
                }
                // XTSHIFTESCAPE (`CSI > Ps s`). State only; interpreted by the
                // input layer. Port of the `'>'` capture prong.
                (b">", [] | [0]) => handler.mouse_shift_capture(false),
                (b">", [1]) => handler.mouse_shift_capture(true),
                (b">", _) => warn(
                    handler,
                    format_args!("invalid XTSHIFTESCAPE command: {input}"),
                ),
                _ => unknown_csi_s(handler, input),
            },
            // XTWINOPS (`CSI … t`). Size reports (14/16/18/19/21) + title push/pop
            // (22/23). Port of the `'t'` prong.
            b't' => match (intermediates, params) {
                (b"", []) => handler.log().write(Level::Error, "stream", |m| {
                    m.text(format_args!("ignoring CSI t with no parameters: {input}"));
                }),
                // A resize request can omit either dimension. Reports
                // take exactly one parameter, the operation number.
                (b"", [8] | [8, _] | [8, _, _]) => handler.resize_window(ResizeWindow::Grid {
                    rows: params.get(1).copied().unwrap_or_default(),
                    columns: params.get(2).copied().unwrap_or_default(),
                }),
                (b"", [14]) => handler.size_report(SizeReportStyle::Csi14t),
                (b"", [16]) => handler.size_report(SizeReportStyle::Csi16t),
                (b"", [18]) => handler.size_report(SizeReportStyle::Csi18t),
                (b"", [19]) => handler.size_report(SizeReportStyle::Csi19t),
                (b"", [21]) => handler.size_report(SizeReportStyle::Csi21t),
                (b"", [n @ (8 | 14 | 16 | 18 | 19 | 21), ..]) => warn(
                    handler,
                    format_args!("ignoring CSI {n} t with extra parameters: {input}"),
                ),
                // 22/23: push/pop title. We only support window title
                // (param[1] must be 0 or 2); when present, param[2] is
                // the stack index. Port of the inline `22, 23 => …`
                // block.
                (b"", [n @ (22 | 23), 0 | 2] | [n @ (22 | 23), 0 | 2, _]) => {
                    let index = params.get(2).copied().unwrap_or_default();
                    if *n == 22 {
                        handler.title_push(index);
                    } else {
                        handler.title_pop(index);
                    }
                }
                (b"", [n @ (22 | 23), ..]) => handler.log().once(*n, |m| {
                    m.text(format_args!(
                        "ignoring CSI 22/23 t with extra parameters: {input}"
                    ));
                }),
                (b"", [n, ..]) => handler.log().once(*n, |m| {
                    m.text(format_args!(
                        "ignoring CSI t with unimplemented parameter: {input}"
                    ));
                }),
                _ => warn(
                    handler,
                    format_args!("ignoring unimplemented CSI t with intermediates: {input}"),
                ),
            },
            // DECRC (u, no intermediate) / kitty keyboard protocol (`? > < =`)
            b'u' => match (intermediates, params) {
                (b"", _) => handler.restore_cursor(),
                // Query current flags.
                (b"?", _) => handler.kitty_keyboard_query(),
                // Push flags (a u5). As upstream, only a lone parameter counts.
                (b">", [0x20..=u16::MAX]) => {
                    warn(
                        handler,
                        format_args!("invalid pushKittyKeyboard command: {input}"),
                    );
                }
                (b">", _) => {
                    let flags = if let [flags] = params { *flags } else { 0 };
                    handler.kitty_keyboard_push(kitty_key::Flags::from_int(flags as u8));
                }
                // Pop `count` entries (default 1).
                (b"<", _) => {
                    let count = if let [count] = params { *count } else { 1 };
                    handler.kitty_keyboard_pop(count);
                }
                // Set flags with a mode (1=set, 2=or, 3=not; default set).
                (b"=", _) => {
                    let flags = params.first().copied().unwrap_or_default();
                    let mode = match params.get(1) {
                        None | Some(1) => Some(kitty_key::SetMode::Set),
                        Some(2) => Some(kitty_key::SetMode::Or),
                        Some(3) => Some(kitty_key::SetMode::Not),
                        _ => None,
                    };
                    match mode {
                        Some(mode) if flags < 0x20 => handler
                            .kitty_keyboard_set(mode, kitty_key::Flags::from_int(flags as u8)),
                        _ => warn(
                            handler,
                            format_args!("invalid setKittyKeyboard command: {input}"),
                        ),
                    }
                }
                ([_], _) => warn(
                    handler,
                    format_args!("unknown CSI s with intermediate: {input}"),
                ),
                _ => warn(
                    handler,
                    format_args!("ignoring unimplemented CSI u: {input}"),
                ),
            },
            b'y' => checksum::dispatch(handler, input),
            // ICH
            b'@' => match (intermediates, params) {
                (b"", []) => handler.insert_blanks(1),
                (b"", [count]) => handler.insert_blanks((*count).max(1)),
                (b"", _) => warn(handler, format_args!("invalid ICH command: {input}")),
                _ => warn(
                    handler,
                    format_args!("ignoring unimplemented CSI @: {input}"),
                ),
            },
            // DECIC / DECSASD
            b'}' => match (intermediates, params) {
                (b"'", []) => handler.insert_columns(1),
                (b"'", [count]) => handler.insert_columns((*count).max(1)),
                (b"'", _) => warn(handler, format_args!("invalid DECIC command: {input}")),
                (b"$", [0]) => handler.active_status_display(crate::terminal::StatusDisplay::Main),
                (b"$", [1]) => {
                    handler.active_status_display(crate::terminal::StatusDisplay::StatusLine);
                }
                _ => warn(handler, format_args!("unimplemented CSI callback: {input}")),
            },
            // DECDC
            b'~' if intermediates == b"'" => match params {
                [] => handler.delete_columns(1),
                [count] => handler.delete_columns((*count).max(1)),
                _ => warn(handler, format_args!("invalid DECDC command: {input}")),
            },
            _ => warn(handler, format_args!("unimplemented CSI action: {input}")),
        }
    }

    /// Port of `escDispatch`.
    fn esc_dispatch(&mut self, action: &EscOwned) {
        use crate::charsets::{ActiveSlot, Charset, Slots};
        let intermediates: &[u8] = action.intermediates();
        let handler = &mut self.handler;
        let charset = match action.final_byte {
            b'B' => Some(Charset::Ascii),
            b'A' => Some(Charset::British),
            b'0' => Some(Charset::DecSpecial),
            _ => None,
        };
        if let Some(charset) = charset {
            if !matches!(intermediates, [b'(' | b')' | b'*' | b'+']) {
                let list = List(intermediates);
                warn(
                    handler,
                    format_args!("invalid charset intermediate: {list}"),
                );
            }
            return handler.configure_charset(intermediates, charset);
        }
        if intermediates == b"#" && action.final_byte == b'8' {
            return handler.decaln();
        }
        // Nothing else takes intermediates. What upstream says about them
        // depends on the command.
        let invalid = |handler: &H, message: &str| {
            warn(handler, format_args!("{message}: {action}"));
        };
        let gl = |handler: &mut H, slot, locking| {
            handler.invoke_charset(ActiveSlot::Gl, slot, locking);
        };
        let gr = |handler: &mut H, slot| handler.invoke_charset(ActiveSlot::Gr, slot, false);
        let plain = intermediates.is_empty();
        match action.final_byte {
            // DECSC / DECRC
            b'7' if plain => handler.save_cursor(),
            b'7' => invalid(handler, "invalid command"),
            b'8' if plain => handler.restore_cursor(),
            // DECBI / DECFI
            b'6' if plain => handler.back_index(),
            b'6' => invalid(handler, "invalid back index command"),
            b'9' if plain => handler.forward_index(),
            b'9' => invalid(handler, "invalid forward index command"),
            // IND
            b'D' if plain => handler.index(),
            b'D' => invalid(handler, "invalid index command"),
            // NEL
            b'E' if plain => handler.next_line(),
            b'E' => invalid(handler, "invalid next line command"),
            // HTS
            b'H' if plain => handler.tab_set(),
            b'H' => invalid(handler, "invalid tab set command"),
            // RI
            b'M' if plain => handler.reverse_index(),
            b'M' => invalid(handler, "invalid reverse index command"),
            // SS2 / SS3
            b'N' if plain => gl(handler, Slots::G2, true),
            b'O' if plain => gl(handler, Slots::G3, true),
            // LS2 / LS3
            b'n' if plain => gl(handler, Slots::G2, false),
            b'o' if plain => gl(handler, Slots::G3, false),
            b'N' | b'n' => invalid(handler, "invalid single shift 2 command"),
            b'O' | b'o' => invalid(handler, "invalid single shift 3 command"),
            // SPA / EPA
            b'V' if plain => handler.protected_mode(crate::terminal::ProtectedMode::Iso),
            b'W' if plain => handler.protected_mode(crate::terminal::ProtectedMode::Off),
            // DECID
            b'Z' if plain => handler.device_attributes(DeviceAttributesReq::Primary),
            b'V' | b'W' | b'Z' => invalid(handler, "unimplemented ESC callback"),
            // RIS
            b'c' if plain => handler.full_reset(),
            b'c' => invalid(handler, "invalid full reset command"),
            // LS1R / LS2R / LS3R
            b'~' if plain => gr(handler, Slots::G1),
            b'~' => invalid(handler, "invalid locking shift 1 right command"),
            b'}' if plain => gr(handler, Slots::G2),
            b'}' => invalid(handler, "invalid locking shift 2 right command"),
            b'|' if plain => gr(handler, Slots::G3),
            b'|' => invalid(handler, "invalid locking shift 3 right command"),
            // Application/normal keypad.
            b'=' if plain => handler.set_mode(Mode::KeypadKeys, true),
            b'>' if plain => handler.set_mode(Mode::KeypadKeys, false),
            b'=' | b'>' => invalid(handler, "unimplemented setMode"),
            // ST: nothing to do.
            b'\\' => {}
            byte => handler.log().once(byte.into(), |m| {
                m.text(format_args!("unimplemented ESC action: {action}"));
            }),
        }
    }

    /// Port of `oscDispatch`.
    fn osc_dispatch(&mut self, cmd: osc::Command) {
        use osc::Command as C;
        match cmd {
            C::SemanticPrompt(sp) => self.handler.semantic_prompt(&sp),
            C::ChangeWindowTitle(title) => {
                // As upstream, ignore a title that is not UTF-8.
                if let Ok(title) = std::str::from_utf8(&title) {
                    self.handler.window_title(title);
                } else {
                    let message = "change title request: invalid utf-8, ignoring request";
                    warn(&self.handler, format_args!("{message}"));
                }
            }
            C::ChangeWindowIcon(icon) => self.handler.log().once(0, |m| {
                m.text(format_args!(
                    "OSC 1 (change icon) received and ignored icon="
                ));
                m.bytes(&icon);
            }),
            C::ReportPwd { value } => self.handler.report_pwd(&value),
            C::MouseShape { value } => {
                // No shape name has other characters.
                let name = std::str::from_utf8(&value).ok();
                if !value.is_empty() && name.and_then(MouseShape::from_name).is_none() {
                    self.handler.log().write(Level::Warning, "stream", |m| {
                        m.text(format_args!("unknown cursor shape: "));
                        m.bytes(&value);
                    });
                }
                if let Some(name) = name {
                    self.handler.mouse_shape(name);
                }
            }
            C::ColorOperation {
                requests,
                terminator,
            } => self.handler.color_operation(&requests, terminator),
            C::KittyDndProtocol(cmd) => self.handler.kitty_dnd(&cmd),
            C::KittyColorProtocol(k) => self.handler.kitty_color(&k),
            C::ClipboardContents {
                kind,
                data,
                terminator,
            } => self.handler.clipboard(kind, &data, terminator),
            C::KittyClipboardProtocol(cmd) => self.handler.kitty_clipboard(&cmd),
            C::HyperlinkStart { id, uri } => self.handler.start_hyperlink(&uri, id.as_deref()),
            C::HyperlinkEnd => self.handler.end_hyperlink(),
            C::ShowDesktopNotification { title, body } => {
                self.handler.show_desktop_notification(&title, &body);
            }
            C::KittyDesktopNotification(n) => self.handler.kitty_notification(&n),
            C::ConemuProgressReport(report) => self.handler.progress_report(report),
            C::ProgramStatus(status) => self.handler.program_status(&status),
            C::Unknown(sequence) => self.handler.unknown_osc(&sequence),
            // Everything else has no terminal-modifying effect (other conemu
            // ops, kitty text, hierarchical context).
            _ => {}
        }
    }
}

/// Log a warning about ignored input.
#[cold]
#[inline(never)]
fn warn(handler: &impl Handler, message: std::fmt::Arguments<'_>) {
    handler.log().warn("stream", message);
}

#[cold]
#[inline(never)]
fn unimplemented_csi(handler: &impl Handler, name: char, input: &Csi<'_>) {
    let intermediates = Ascii(input.intermediates);
    warn(
        handler,
        format_args!("ignoring unimplemented CSI {name} with intermediates: {intermediates}"),
    );
}

/// DECSTBM and DECSLRM with intermediates. Upstream calls both of them `s`.
#[cold]
#[inline(never)]
fn unknown_csi_s(handler: &impl Handler, input: &Csi<'_>) {
    if input.intermediates.len() == 1 {
        warn(
            handler,
            format_args!("unknown CSI s with intermediate: {input}"),
        );
    } else {
        warn(
            handler,
            format_args!("ignoring unimplemented CSI s with intermediates: {input}"),
        );
    }
}

// ---- small pure helpers (port of the inline switch bodies) --------------

fn protected_from_intermediates(intermediates: &[u8]) -> Option<bool> {
    match intermediates.len() {
        0 => Some(false),
        1 if intermediates[0] == b'?' => Some(true),
        _ => None,
    }
}

fn erase_display_from_param(param: u16) -> Option<EraseDisplay> {
    match param {
        0 => Some(EraseDisplay::Below),
        1 => Some(EraseDisplay::Above),
        2 => Some(EraseDisplay::Complete),
        3 => Some(EraseDisplay::Scrollback),
        22 => Some(EraseDisplay::ScrollComplete),
        _ => None,
    }
}

fn mode_ansi(intermediates: &[u8]) -> Option<bool> {
    match intermediates.len() {
        0 => Some(true),
        1 if intermediates[0] == b'?' => Some(false),
        _ => None,
    }
}

fn cursor_style_from_param(param: u16) -> Option<CursorStyle> {
    Some(match param {
        0 => CursorStyle::Default,
        1 => CursorStyle::BlinkingBlock,
        2 => CursorStyle::SteadyBlock,
        3 => CursorStyle::BlinkingUnderline,
        4 => CursorStyle::SteadyUnderline,
        5 => CursorStyle::BlinkingBar,
        6 => CursorStyle::SteadyBar,
        _ => return None,
    })
}

// -------------------------------------------------------------------------
// TerminalHandler: the concrete handler over a `Terminal`, with a reply queue.
// Port of `stream_terminal.Handler`.
// -------------------------------------------------------------------------

/// Drives a [`Terminal`] and routes its effects to the app queues or an
/// embedder's [`Effects`] implementation. See [`Self::set_effects`].
pub struct TerminalHandler {
    effects: Option<Box<dyn Effects + Send>>,
    dnd_events: Option<std::collections::VecDeque<crate::dnd::Event>>,
    pub terminal: Terminal,
    /// Accumulated replies destined for the pty, in order.
    pub output: Reply,
    /// A fallible terminal update failed. Stays set across RIS so a replay
    /// consumer can reject a partial result even after later input succeeds.
    pub semantic_failure: bool,
    write_pty_enabled: bool,
    synchronized_output_starts: u64,
    /// The most recent OSC 52 write that hasn't been drained, as the selector
    /// and the undecoded data. Only used without [`Effects`].
    pending_clipboard: Option<(u8, String)>,
    /// Clipboard passwords and the OSC 5522 write in progress.
    clipboard: clipboard::Session,
    /// Set when a BEL (`0x07`) has been received since the last
    /// [`TerminalHandler::take_bell`] drain. A latched flag (not a count):
    /// the apprt only needs to know a bell happened this frame to fire its
    /// `bell-features`, so a rapid burst coalesces to one — matching the
    /// "latest-wins UI side effect" policy of `pending_clipboard`. Upstream
    /// surfaces the bell via the apprt `ring_bell` action; the app drains this
    /// on its pace tick. The `bell()` handler was previously a no-op.
    pending_bell: bool,
    /// The window size that a program has asked for (`CSI 8 t`) since the last
    /// [`TerminalHandler::take_resize_window`].
    pending_resize_window: Option<ResizeWindow>,
    /// The most recent OSC 9 / OSC 777 desktop notification received since the
    /// last [`TerminalHandler::take_notification`] drain, as `(title, body)`.
    /// Latest-wins (like `pending_clipboard`): a burst within one frame
    /// coalesces to the last one — the apprt applies its own rate-limit + dedup
    /// policy on drain. `None` until one arrives. The
    /// [`TerminalHandler::show_desktop_notification`] handler was a no-op.
    pending_notification: Option<(String, String)>,
    /// OSC 133 command boundaries (`C`/`D`) observed since the last
    /// [`TerminalHandler::take_command_boundaries`] drain, in order. Unlike the
    /// latched bell/notification, this is an ordered queue: the app pairs each
    /// `OutputStart` with the following `End` to time the command, so a burst
    /// must not coalesce. Usually empty (an empty `Vec` doesn't allocate), so
    /// the per-tick drain is cheap. The `semantic_prompt` handler already ran
    /// for row tagging; this is the additional app-observable signal.
    pending_command_boundaries: Vec<CommandBoundary>,
    /// The most recent OSC 9;4 ConEmu progress report since the last
    /// [`TerminalHandler::take_progress_report`] drain. Latest-wins (each report
    /// supersedes the prior progress state — including a `Remove` that clears
    /// it), so the app reads only the final state per frame. `None` until one
    /// arrives. The [`TerminalHandler::progress_report`] handler was a no-op.
    pending_progress: Option<osc::ProgressReport>,
    /// tmux control-mode notifications observed since the last
    /// [`TerminalHandler::take_tmux_notifications`] drain, in order. Populated by
    /// the DCS `1000p` seam (ADR 004 slice 4) via [`TerminalHandler::tmux`]: the
    /// enter/exit lifecycle plus every decoded control-mode line. Unlike the
    /// latched bell/notification, this is an ordered queue — the app-tails Viewer
    /// (slice 5) replays them to create/tear-down surfaces, so a burst must not
    /// coalesce. Usually empty (an empty `Vec` doesn't allocate). Until the Viewer
    /// lands, tmux control mode is not app-observable; the parsers are proven by
    /// unit tests.
    pending_tmux: Vec<Notification>,
    /// The APC sub-protocol handler (kitty graphics / glyph).
    /// Completed requests execute against the terminal and may emit replies.
    apc_handler: apc::Handler,
    /// The current OS light/dark color scheme, if the embedder has told us one
    /// via [`TerminalHandler::set_color_scheme`]. `None` until then. Consumed
    /// by the `CSI ? 996 n` (DSR color-scheme) reply: upstream answers this
    /// query via a `color_scheme` effect callback that returns `null` when the
    /// scheme is unknown, in which case it stays silent — we mirror that with
    /// `None` → no reply. (The apprt/embedder is the source of truth for the
    /// OS theme; the terminal core just relays it.)
    color_scheme: Option<ColorScheme>,
    /// The cell dimensions in pixels, if the embedder has provided them via
    /// [`TerminalHandler::set_cell_size`]. Consumed by the `CSI 14/16/18/19 t`
    /// XTWINOPS size reports; `None` until set, in which case those reports
    /// stay silent (mirroring the lib layer's null `size` effect).
    cell_size: Option<CellSize>,
    /// The ENQ (0x05) answerback string, set via config (`enquiry-response`).
    /// Empty by default, in which case ENQ produces no reply (matching the lib
    /// layer's null `enquiry` effect).
    enquiry_response: Vec<u8>,
    /// The format for OSC color-query replies (`none`/`8-bit`/`16-bit`), set via
    /// config (`osc-color-report-format`). Defaults to 16-bit (the xterm form
    /// the lib layer uses); `None` suppresses color-query replies entirely.
    osc_color_report_format: OscColorReportFormat,
    /// The name reported in the XTVERSION (`CSI > q`) reply. Defaults to
    /// `qwertty-term` (our product identity — deliberately NOT `ghostty`, per
    /// trademark; this diverges from upstream's `libghostty`, see the SKIP on
    /// `corpus/real_apps/tmux_session`). The app should set its full version
    /// string (e.g. `qwertty-term 0.1.0`) via [`set_xtversion`].
    xtversion: String,
    /// Optional XTGETTCAP TN value, kept separate from XTVERSION.
    terminfo_name: Vec<u8>,
    /// Allow CSI 21 t title readback only when the embedder opts in.
    title_reporting: bool,
    xt_checksum_reporting: bool,
    /// When set, ground-state printing (`print`/`print_slice`/`print_repeat`) is
    /// dropped instead of painting the grid — everything else (control
    /// sequences, DCS/tmux interception, replies) is unaffected. The app enables
    /// this on a `tmux -CC` **control surface** while its session is live: tmux's
    /// control-mode `tmux%` readline prompt and stray `%…` status lines arrive
    /// *outside* the DCS wrapper and would otherwise paint the control surface's
    /// real grid, flashing into view whenever that (normally hidden) surface is
    /// momentarily shown (ADR 006 gap 5 — the exit-flash). Cleared on `%exit` so
    /// the underlying shell repaints normally.
    suppress_print: bool,
}

/// OSC color-query reply format. Port of `configpkg.Config.OSCColorReportFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OscColorReportFormat {
    /// Suppress color-query replies.
    None,
    /// `rgb:RR/GG/BB` (8 bits per channel).
    Bit8,
    /// `rgb:RRRR/GGGG/BBBB` (16 bits per channel) — the default.
    #[default]
    Bit16,
}

/// Shortcuts for the common `Stream<TerminalHandler>` pairing, so embedders
/// write `stream.terminal()` instead of reaching through
/// `stream.handler.terminal`.
///
/// ```
/// use qwertty_term_vt::stream::Stream;
/// use qwertty_term_vt::terminal::{CellSize, Options, TerminalResize};
///
/// let mut stream = Stream::with_options(Options { cols: 80, rows: 24, ..Default::default() }).unwrap();
/// // The program asks to hear about resizes.
/// stream.feed(b"\x1b[?2048h");
/// stream.resize(TerminalResize {
///     cols: 100,
///     rows: 30,
///     cell_size_px: Some(CellSize { width: 8, height: 16 }),
/// })?;
/// assert_eq!(stream.take_output(), b"\x1b[48;30;100;480;800t");
/// # Ok::<(), qwertty_term_vt::terminal::ResizeError>(())
/// ```
impl Stream<TerminalHandler> {
    /// A stream that drives a new [`Terminal`]. For other settings of the
    /// handler, change [`handler`](Self::handler), or use [`Stream::new`].
    ///
    /// # Errors
    ///
    /// Fails if either dimension is zero, like [`Terminal::new`].
    pub fn with_options(
        options: crate::terminal::Options,
    ) -> Result<Self, crate::terminal::ResizeError> {
        Ok(Stream::new(TerminalHandler::new(Terminal::new(options)?)))
    }

    /// Resize the terminal, and tell the program if it asked for that. See
    /// [`TerminalHandler::resize`].
    ///
    /// # Errors
    ///
    /// Fails, and changes nothing, if either dimension is zero.
    pub fn resize(
        &mut self,
        size: crate::terminal::TerminalResize,
    ) -> Result<(), crate::terminal::ResizeError> {
        self.handler.resize(size)
    }

    /// Take the replies for the program, which belong on its input. See
    /// [`TerminalHandler::take_output`].
    pub fn take_output(&mut self) -> Reply {
        self.handler.take_output()
    }

    /// The [`Terminal`] this stream drives.
    ///
    /// ```
    /// use qwertty_term_vt::stream::{Stream, TerminalHandler};
    /// use qwertty_term_vt::terminal::{Options, Terminal};
    ///
    /// let terminal = Terminal::new(Options { cols: 10, rows: 2, ..Default::default() }).unwrap();
    /// let mut stream = Stream::new(TerminalHandler::new(terminal));
    /// stream.feed(b"hello");
    /// assert_eq!(stream.terminal().plain_string(), "hello");
    /// ```
    pub fn terminal(&self) -> &Terminal {
        &self.handler.terminal
    }

    /// Mutable access to the [`Terminal`] this stream drives (dirty tracking,
    /// snapshotting paths that need `&mut`). To resize, use
    /// [`resize`](Self::resize), so that the program hears about it.
    pub fn terminal_mut(&mut self) -> &mut Terminal {
        &mut self.handler.terminal
    }

    /// Consume the stream and take ownership of its [`Terminal`].
    pub fn into_terminal(self) -> Terminal {
        self.handler.terminal
    }
}

impl TerminalHandler {
    pub fn new(terminal: Terminal) -> Self {
        let mut apc_handler = apc::Handler::new();
        apc_handler.enable(apc::Protocol::Glyph, false);
        Self {
            terminal,
            output: Vec::new(),
            semantic_failure: false,
            write_pty_enabled: true,
            synchronized_output_starts: 0,
            pending_clipboard: None,
            clipboard: clipboard::Session::default(),
            effects: None,
            dnd_events: None,
            pending_bell: false,
            pending_resize_window: None,
            pending_notification: None,
            pending_command_boundaries: Vec::new(),
            pending_progress: None,
            pending_tmux: Vec::new(),
            apc_handler,
            color_scheme: None,
            cell_size: None,
            enquiry_response: Vec::new(),
            osc_color_report_format: OscColorReportFormat::Bit16,
            xtversion: String::from("qwertty-term"),
            terminfo_name: Vec::new(),
            title_reporting: false,
            suppress_print: false,
            xt_checksum_reporting: false,
        }
    }

    /// Whether ground-state printing is currently suppressed.
    pub fn suppress_print(&self) -> bool {
        self.suppress_print
    }

    /// Enable/disable dropping ground-state printing (see [`suppress_print`]).
    /// The app toggles this on a `tmux -CC` control surface: `true` on the
    /// control-mode `Enter`, `false` on `%exit`. Control sequences, DCS/tmux
    /// interception, and replies are unaffected — only grid painting is dropped.
    pub fn set_suppress_print(&mut self, suppress: bool) {
        self.suppress_print = suppress;
    }

    /// Provide the cell dimensions in pixels so `CSI 14/16/18/19 t` XTWINOPS size
    /// reports can be answered. Until set, those reports stay silent (the app
    /// should set this on startup and on font-size / DPI changes).
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        self.cell_size = Some(CellSize { width, height });
    }

    /// Set the ENQ (0x05) answerback string (config `enquiry-response`). An
    /// empty response (the default) makes ENQ produce no reply.
    pub fn set_enquiry_response(&mut self, response: &[u8]) {
        self.enquiry_response = response.to_vec();
    }

    /// Set the OSC color-query reply format (config `osc-color-report-format`).
    pub fn set_osc_color_report_format(&mut self, format: OscColorReportFormat) {
        self.osc_color_report_format = format;
    }

    /// Enable or disable answering the window-title report query (`CSI 21 t`),
    /// per config title-report. Disabled by default to prevent title readback.
    pub fn set_title_reporting(&mut self, enabled: bool) {
        self.title_reporting = enabled;
    }

    /// Allow DECRQCRA and XTCHECKSUM. Disabled by default because single-cell
    /// checksums let a program read the contents of the screen.
    pub fn set_xt_checksum_reporting(&mut self, enabled: bool) {
        self.xt_checksum_reporting = enabled;
    }

    /// Configure the name reported for XTGETTCAP `TN`. By default, or if the
    /// name is empty or exceeds 128 bytes, this query receives no reply.
    pub fn set_terminfo_name(&mut self, name: &[u8]) {
        self.terminfo_name.clear();
        if name.len() <= 128 {
            self.terminfo_name.extend_from_slice(name);
        }
    }

    /// Set the XTVERSION (`CSI > q`) reply name. The app should pass its full
    /// version string (e.g. `qwertty-term 0.1.0`). Must never be `ghostty`.
    pub fn set_xtversion(&mut self, version: &str) {
        self.xtversion = version.to_string();
    }

    /// Tell the terminal the current OS light/dark color scheme, so a
    /// `CSI ? 996 n` (DSR color-scheme) query can be answered. Until this is
    /// set the query is answered with silence (matching upstream's `null`
    /// effect). The embedder should call this on startup and whenever the OS
    /// theme changes (upstream also re-reports live under mode 2031).
    pub fn set_color_scheme(&mut self, scheme: ColorScheme) {
        self.color_scheme = Some(scheme);
    }

    /// Drain the accumulated reply bytes.
    pub fn take_output(&mut self) -> Reply {
        std::mem::take(&mut self.output)
    }

    /// Discard what is waiting for [`take_output`](Self::take_output),
    /// [`take_command_boundaries`](Self::take_command_boundaries),
    /// [`take_tmux_notifications`](Self::take_tmux_notifications) and
    /// [`take_clipboard`](Self::take_clipboard). An embedder that uses callbacks instead can call
    /// this after each write, so that nothing accumulates. It is cheap if nothing is waiting.
    #[inline]
    pub fn discard_pending(&mut self) {
        if !self.output.is_empty() {
            self.output = Vec::new();
        }
        if !self.pending_command_boundaries.is_empty() {
            self.pending_command_boundaries = Vec::new();
        }
        if !self.pending_tmux.is_empty() {
            self.pending_tmux = Vec::new();
        }
        if self.pending_clipboard.is_some() {
            self.pending_clipboard = None;
        }
    }

    /// Drain the most recent OSC 52 clipboard write request, if any. Returns
    /// `(kind, raw_data)` where `raw_data` is the still-base64-encoded OSC
    /// body (empty string means "clear the clipboard"), matching upstream's
    /// policy of not decoding at the terminal-core layer. Only the most
    /// recent write is kept (matches how a reply queue would coalesce a
    /// rapid burst into "latest wins" for a UI-facing side effect; screen
    /// text and query replies are unaffected).
    pub fn take_clipboard(&mut self) -> Option<(u8, String)> {
        self.pending_clipboard.take()
    }

    /// Take (and clear) the pending-bell flag: `true` if a BEL was received
    /// since the last drain. The apprt polls this each frame to fire its
    /// configured `bell-features` (audible/attention/title). See
    /// [`TerminalHandler::pending_bell`].
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.pending_bell)
    }

    /// Take the window size that a program has asked for (`CSI 8 t`), if any. A
    /// zero dimension should stay as it is. The embedder decides whether to do it.
    pub fn take_resize_window(&mut self) -> Option<ResizeWindow> {
        self.pending_resize_window.take()
    }

    /// Take (and clear) the most recent pending desktop notification as
    /// `(title, body)`, if any arrived since the last drain. The apprt polls
    /// this each frame and applies its `desktop-notifications` gate + rate-limit
    /// before delivering the OS notification. See
    /// [`TerminalHandler::pending_notification`].
    pub fn take_notification(&mut self) -> Option<(String, String)> {
        self.pending_notification.take()
    }

    /// Take (and clear) the tmux control-mode notifications observed since the last
    /// drain, in order (enter/exit lifecycle + decoded control-mode lines). The
    /// app-tails Viewer polls this to create/update/tear-down native surfaces. See
    /// [`TerminalHandler::pending_tmux`].
    pub fn take_tmux_notifications(&mut self) -> Vec<Notification> {
        std::mem::take(&mut self.pending_tmux)
    }

    /// Take (and clear) the OSC 133 command boundaries observed since the last
    /// drain, in order. The app pairs each `OutputStart` with the following
    /// `End` to time the command for `notify-on-command-finish`. See
    /// [`TerminalHandler::pending_command_boundaries`].
    pub fn take_command_boundaries(&mut self) -> Vec<CommandBoundary> {
        std::mem::take(&mut self.pending_command_boundaries)
    }

    /// Take (and clear) the most recent OSC 9;4 progress report, if one arrived
    /// since the last drain. The app renders it as an in-surface progress bar
    /// (gated by `progress-style`). See [`TerminalHandler::pending_progress`].
    pub fn take_progress_report(&mut self) -> Option<osc::ProgressReport> {
        self.pending_progress.take()
    }

    /// Suppress replies for a read-only terminal, or for a host that has nowhere
    /// to send them. Pasting then fails with [`PasteError::NoWritePty`].
    ///
    /// [`PasteError::NoWritePty`]: crate::paste::PasteError::NoWritePty
    pub fn set_write_pty_enabled(&mut self, enabled: bool) {
        self.write_pty_enabled = enabled;
    }

    /// How many times the program has turned on synchronized output (mode 2026).
    /// A host that polls the mode can tell a new update from a stuck one.
    pub fn synchronized_output_starts(&self) -> u64 {
        self.synchronized_output_starts
    }

    fn write_pty(&mut self, bytes: &[u8]) {
        if !self.write_pty_enabled {
            return;
        }
        if self.supports(EffectKind::WritePty) {
            self.with_effects(|fx, ctx| fx.write_pty(ctx, bytes));
        } else {
            self.output.extend_from_slice(bytes);
        }
    }

    /// Commit geometry, release a held frame, then report the new size if requested.
    pub fn resize(
        &mut self,
        value: crate::terminal::TerminalResize,
    ) -> Result<(), crate::terminal::ResizeError> {
        let held = self.terminal.modes.get(Mode::SynchronizedOutput);
        self.terminal.resize_with(value)?;
        if held {
            self.render_hold(false);
        }
        // A resize supplies geometry for this event only. Queries still
        // require the embedder's size callback or an explicit set_cell_size.
        if let Some(cell) = value.cell_size_px
            && self.terminal.modes.get(Mode::InBandSizeReports)
        {
            let size = Size {
                rows: value.rows,
                columns: value.cols,
                cell_width: cell.width,
                cell_height: cell.height,
            };
            self.write_pty(size.in_band().as_bytes());
        }
        Ok(())
    }

    fn report_size(&mut self) -> Option<Size> {
        if self.supports(EffectKind::Size) {
            return self.with_effects(|fx, ctx| fx.size(ctx)).flatten();
        }
        let cell = self.cell_size?;
        Some(Size {
            rows: self.terminal.rows,
            columns: self.terminal.cols,
            cell_width: cell.width,
            cell_height: cell.height,
        })
    }

    fn attributes(&mut self) -> Attributes {
        if self.supports(EffectKind::DeviceAttributes) {
            self.with_effects(|fx, ctx| fx.device_attributes(ctx))
                .flatten()
                .unwrap_or_default()
        } else {
            Attributes::default()
        }
    }

    /// Resolve the current color for an xterm OSC color query target, or `None`
    /// if unsupported / unset. Palette entries always resolve; foreground and
    /// background resolve to their current value if set; cursor falls back to
    /// the foreground when no cursor color is set; every other dynamic and all
    /// special targets are unsupported. Port of `Terminal.colorForXterm`
    /// (14c829883).
    fn color_for_xterm(&self, target: osc::ColorTarget) -> Option<Rgb> {
        use osc::{ColorTarget, Dynamic};
        match target {
            ColorTarget::Palette(i) => Some(self.terminal.colors.palette.current[i as usize]),
            ColorTarget::Dynamic(Dynamic::Foreground) => self.terminal.colors.foreground.get(),
            ColorTarget::Dynamic(Dynamic::Background) => self.terminal.colors.background.get(),
            ColorTarget::Dynamic(Dynamic::Cursor) => self
                .terminal
                .colors
                .cursor
                .get()
                .or_else(|| self.terminal.colors.foreground.get()),
            ColorTarget::Dynamic(_) | ColorTarget::Special(_) => None,
        }
    }

    /// Resolve the current color for a kitty (OSC 21) color key, or `None` if
    /// unsupported / unset. Only palette and the foreground/background/cursor
    /// specials are terminal-backed. Port of `Terminal.colorForKitty`
    /// (14c829883).
    fn color_for_kitty(&self, key: osc::KittyColorKind) -> Option<Rgb> {
        use osc::{KittyColorKind as Kind, KittyColorSpecial as Special};
        match key {
            Kind::Palette(p) => Some(self.terminal.colors.palette.current[p as usize]),
            Kind::Special(Special::Foreground) => self.terminal.colors.foreground.get(),
            Kind::Special(Special::Background) => self.terminal.colors.background.get(),
            Kind::Special(Special::Cursor) => self.terminal.colors.cursor.get(),
            Kind::Special(_) => None,
        }
    }

    /// Port of `setMode`'s mode-specific side effects (the ones that affect
    /// terminal state; mouse/format flags and pure seams are elided).
    fn apply_mode_side_effects(&mut self, mode: Mode, enabled: bool) {
        match mode {
            Mode::ReportVisibility if enabled => self.device_status(DeviceStatusReq::Visibility),
            Mode::InBandSizeReports if enabled => {
                if let Some(size) = self.report_size() {
                    self.write_pty(size.in_band().as_bytes());
                }
            }
            Mode::Origin => self.terminal.set_cursor_pos(1, 1),
            Mode::EnableLeftAndRightMargin => {
                if !enabled {
                    self.terminal.scrolling_region.left = 0;
                    self.terminal.scrolling_region.right = self.terminal.cols - 1;
                }
            }
            Mode::AltScreenLegacy => {
                self.terminal
                    .switch_screen_mode(SwitchScreenMode::M47, enabled);
            }
            Mode::AltScreen => {
                self.terminal
                    .switch_screen_mode(SwitchScreenMode::M1047, enabled);
            }
            Mode::AltScreenSaveCursorClearEnter => {
                self.terminal
                    .switch_screen_mode(SwitchScreenMode::M1049, enabled);
            }
            Mode::SaveCursor => {
                if enabled {
                    self.terminal.save_cursor();
                } else {
                    self.terminal.restore_cursor();
                }
            }
            Mode::Column132 => self.terminal.deccolm(enabled),

            // Mouse-tracking modes set the mutually-exclusive event mode;
            // disabling any of them returns to `none`. Port of
            // `stream_terminal.setMode` mouse handling.
            Mode::MouseEventX10 => {
                self.terminal.flags.mouse_event = if enabled {
                    crate::terminal::MouseEvent::X10
                } else {
                    crate::terminal::MouseEvent::None
                };
            }
            Mode::MouseEventNormal => {
                self.terminal.flags.mouse_event = if enabled {
                    crate::terminal::MouseEvent::Normal
                } else {
                    crate::terminal::MouseEvent::None
                };
            }
            Mode::MouseEventButton => {
                self.terminal.flags.mouse_event = if enabled {
                    crate::terminal::MouseEvent::Button
                } else {
                    crate::terminal::MouseEvent::None
                };
            }
            Mode::MouseEventAny => {
                self.terminal.flags.mouse_event = if enabled {
                    crate::terminal::MouseEvent::Any
                } else {
                    crate::terminal::MouseEvent::None
                };
            }

            // Mouse-format modes set the wire format; disabling returns to x10.
            Mode::MouseFormatUtf8 => {
                self.terminal.flags.mouse_format = if enabled {
                    crate::terminal::MouseFormat::Utf8
                } else {
                    crate::terminal::MouseFormat::X10
                };
            }
            Mode::MouseFormatSgr => {
                self.terminal.flags.mouse_format = if enabled {
                    crate::terminal::MouseFormat::Sgr
                } else {
                    crate::terminal::MouseFormat::X10
                };
            }
            Mode::MouseFormatUrxvt => {
                self.terminal.flags.mouse_format = if enabled {
                    crate::terminal::MouseFormat::Urxvt
                } else {
                    crate::terminal::MouseFormat::X10
                };
            }
            Mode::MouseFormatSgrPixels => {
                self.terminal.flags.mouse_format = if enabled {
                    crate::terminal::MouseFormat::SgrPixels
                } else {
                    crate::terminal::MouseFormat::X10
                };
            }
            _ => {}
        }
    }
}

impl TerminalHandler {
    fn log_truncated(&self, what: &str, len: usize, max: usize) {
        if len > max {
            self.terminal.log().warn(
                "stream_terminal",
                format_args!("{what} length {len} exceeds max length {max}, truncating"),
            );
        }
    }
}

impl Handler for TerminalHandler {
    fn log(&self) -> &Log {
        self.terminal.log()
    }

    fn kitty_dnd(&mut self, cmd: &osc::KittyDndProtocol) {
        self.handle_dnd(cmd);
    }
    fn print_ascii(&mut self, bytes: &[u8]) {
        if !self.suppress_print {
            self.terminal.print_slice_ascii(bytes);
        }
    }

    fn print(&mut self, cp: u32) {
        if self.suppress_print {
            return;
        }
        self.terminal.print(cp);
    }
    fn print_slice(&mut self, cps: &[u32]) {
        if self.suppress_print {
            return;
        }
        self.terminal.print_slice(cps);
    }

    fn backspace(&mut self) {
        self.terminal.backspace();
    }
    fn carriage_return(&mut self) {
        self.terminal.carriage_return();
    }
    fn linefeed(&mut self) {
        self.terminal.linefeed();
    }
    fn index(&mut self) {
        self.terminal.index();
    }
    fn next_line(&mut self) {
        self.terminal.index();
        self.terminal.carriage_return();
    }
    fn reverse_index(&mut self) {
        self.terminal.reverse_index();
    }
    fn bell(&mut self) {
        if self.effects.is_none() {
            self.pending_bell = true;
        } else if self.supports(EffectKind::Bell) {
            self.with_effects(|fx, ctx| fx.bell(ctx));
        }
    }
    fn show_desktop_notification(&mut self, title: &[u8], body: &[u8]) {
        if self.effects.is_none() {
            self.pending_notification = Some((
                String::from_utf8_lossy(title).into_owned(),
                String::from_utf8_lossy(body).into_owned(),
            ));
        } else if self.supports(EffectKind::DesktopNotification) {
            self.with_effects(|fx, ctx| fx.desktop_notification(ctx, title, body));
        }
    }
    fn kitty_notification(&mut self, notification: &osc::KittyDesktopNotification) {
        if self.supports(EffectKind::KittyNotification) {
            self.with_effects(|fx, ctx| fx.kitty_notification(ctx, notification));
        }
    }
    fn program_status(&mut self, status: &osc::ProgramStatus) {
        if !self.supports(EffectKind::ProgramStatus) {
            return;
        }
        match status {
            osc::ProgramStatus::Query(end) => {
                let reply = format!(
                    "\x1b]7501;{}{}",
                    osc::program_status::QUERY_REPLY,
                    end.as_str()
                );
                self.write_pty(reply.as_bytes());
            }
            osc::ProgramStatus::Report(report) => {
                self.with_effects(|fx, ctx| fx.program_status(ctx, report));
            }
        }
    }
    fn unknown_osc(&mut self, sequence: &osc::UnknownOsc) {
        if self.supports(EffectKind::UnknownSequence) {
            self.with_effects(|fx, ctx| {
                fx.unknown_sequence(
                    ctx,
                    &UnknownSequence::Osc {
                        content: &sequence.content,
                        truncated: sequence.truncated,
                        terminator: sequence.terminator,
                    },
                )
            });
        }
    }
    fn progress_report(&mut self, report: osc::ProgressReport) {
        if self.effects.is_none() {
            self.pending_progress = Some(report);
        } else if self.supports(EffectKind::ProgressReport) {
            self.with_effects(|fx, ctx| fx.progress_report(ctx, report));
        }
    }
    fn resize_window(&mut self, request: ResizeWindow) {
        if self.effects.is_none() {
            // Several requests in a row add up, since each can leave out a dimension.
            let ResizeWindow::Grid { rows, columns } = request;
            let (old_rows, old_columns) = match self.pending_resize_window {
                Some(ResizeWindow::Grid { rows, columns }) => (rows, columns),
                None => (0, 0),
            };
            self.pending_resize_window = Some(ResizeWindow::Grid {
                rows: if rows > 0 { rows } else { old_rows },
                columns: if columns > 0 { columns } else { old_columns },
            });
        } else if self.supports(EffectKind::ResizeWindow) {
            self.with_effects(|fx, ctx| fx.resize_window(ctx, request));
        }
    }
    fn enquiry(&mut self) {
        let mut response = Vec::new();
        if self.supports(EffectKind::Enquiry) {
            self.with_effects(|fx, ctx| fx.enquiry(ctx, &mut response));
        } else {
            response.clone_from(&self.enquiry_response);
        }
        if (1..256).contains(&response.len()) {
            self.write_pty(&response);
        }
    }

    fn cursor_up(&mut self, count: u16) {
        self.terminal.cursor_up(count as usize);
    }
    fn cursor_down(&mut self, count: u16) {
        self.terminal.cursor_down(count as usize);
    }
    fn cursor_left(&mut self, count: u16) {
        self.terminal.cursor_left(count as usize);
    }
    fn cursor_right(&mut self, count: u16) {
        self.terminal.cursor_right(count as usize);
    }
    fn cursor_pos(&mut self, row: u16, col: u16) {
        self.terminal.set_cursor_pos(row as usize, col as usize);
    }
    fn cursor_col(&mut self, col: u16) {
        self.terminal.set_cursor_col(col as usize);
    }
    fn cursor_row(&mut self, row: u16) {
        self.terminal.set_cursor_row(row as usize);
    }
    fn cursor_col_relative(&mut self, count: u16) {
        self.terminal.cursor_col_relative(count as usize);
    }
    fn cursor_row_relative(&mut self, count: u16) {
        self.terminal.cursor_row_relative(count as usize);
    }
    fn insert_columns(&mut self, count: u16) {
        self.terminal.insert_columns(count as usize);
    }
    fn delete_columns(&mut self, count: u16) {
        self.terminal.delete_columns(count as usize);
    }
    fn back_index(&mut self) {
        self.terminal.back_index();
    }
    fn forward_index(&mut self) {
        self.terminal.forward_index();
    }
    fn save_cursor(&mut self) {
        self.terminal.save_cursor();
    }
    fn restore_cursor(&mut self) {
        self.terminal.restore_cursor();
    }

    fn horizontal_tab(&mut self, count: u16) {
        for _ in 0..count {
            let x = self.terminal.screen().cursor.x;
            self.terminal.horizontal_tab();
            if x == self.terminal.screen().cursor.x {
                break;
            }
        }
    }
    fn horizontal_tab_back(&mut self, count: u16) {
        for _ in 0..count {
            let x = self.terminal.screen().cursor.x;
            self.terminal.horizontal_tab_back();
            if x == self.terminal.screen().cursor.x {
                break;
            }
        }
    }
    fn tab_clear(&mut self, cmd: TabClear) {
        self.terminal.tab_clear(cmd);
    }
    fn tab_set(&mut self) {
        self.terminal.tab_set();
    }
    fn tab_reset(&mut self) {
        self.terminal.tab_reset();
    }

    fn erase_display(&mut self, mode: EraseDisplay, protected: bool) {
        self.terminal.erase_display(mode, protected);
    }
    fn erase_line(&mut self, mode: EraseLine, protected: bool) {
        self.terminal.erase_line(mode, protected);
    }
    fn delete_chars(&mut self, count: u16) {
        self.terminal.delete_chars(count as usize);
    }
    fn erase_chars(&mut self, count: u16) {
        self.terminal.erase_chars(count as usize);
    }
    fn insert_lines(&mut self, count: u16) {
        self.terminal.insert_lines(count as usize);
    }
    fn insert_blanks(&mut self, count: u16) {
        self.terminal.insert_blanks(count as usize);
    }
    fn delete_lines(&mut self, count: u16) {
        self.terminal.delete_lines(count as usize);
    }
    fn scroll_up(&mut self, count: u16) {
        self.terminal.scroll_up(count as usize);
    }
    fn scroll_down(&mut self, count: u16) {
        self.terminal.scroll_down(count as usize);
    }

    fn set_mode(&mut self, mode: Mode, enabled: bool) {
        if mode == Mode::SynchronizedOutput {
            if enabled {
                self.synchronized_output_starts += 1;
            }
            if self.terminal.modes.get(mode) != enabled {
                self.terminal.modes.set(mode, enabled);
                self.render_hold(enabled);
            }
            return;
        }
        self.terminal.modes.set(mode, enabled);
        self.apply_mode_side_effects(mode, enabled);
    }
    fn save_mode(&mut self, mode: Mode) {
        self.terminal.modes.save(mode);
    }
    fn restore_mode(&mut self, mode: Mode) {
        let previous = self.terminal.modes.get(mode);
        let v = self.terminal.modes.restore(mode);
        // Restore writes the value directly. Let set_mode observe the transition.
        if mode == Mode::SynchronizedOutput {
            self.terminal.modes.set(mode, previous);
        }
        self.set_mode(mode, v);
    }
    fn top_and_bottom_margin(&mut self, top: u16, bottom: u16) {
        self.terminal
            .set_top_and_bottom_margin(top as usize, bottom as usize);
    }
    fn left_and_right_margin(&mut self, left: u16, right: u16) {
        self.terminal
            .set_left_and_right_margin(left as usize, right as usize);
    }
    fn left_and_right_margin_ambiguous(&mut self) {
        if self.terminal.modes.get(Mode::EnableLeftAndRightMargin) {
            self.terminal.set_left_and_right_margin(0, 0);
        } else {
            self.terminal.save_cursor();
        }
    }

    fn configure_charset(&mut self, intermediates: &[u8], set: crate::charsets::Charset) {
        if intermediates.len() != 1 {
            return;
        }
        let slot = match intermediates[0] {
            b'(' => crate::charsets::Slots::G0,
            b')' => crate::charsets::Slots::G1,
            b'*' => crate::charsets::Slots::G2,
            b'+' => crate::charsets::Slots::G3,
            _ => return,
        };
        self.terminal.configure_charset(slot, set);
    }
    fn invoke_charset(
        &mut self,
        active: crate::charsets::ActiveSlot,
        slot: crate::charsets::Slots,
        single: bool,
    ) {
        self.terminal.invoke_charset(active, slot, single);
    }

    fn set_attributes(&mut self, attrs: sgr::Parser<'_>) {
        self.terminal.set_attributes(attrs);
    }
    fn set_attribute(&mut self, attr: sgr::Attribute) {
        // Ignore Unset/Unknown like upstream (`.unknown => {}`).
        match attr {
            sgr::Attribute::Unknown(_) => {}
            other => self.terminal.set_attribute(other),
        }
    }

    fn protected_mode(&mut self, mode: crate::terminal::ProtectedMode) {
        self.terminal.set_protected_mode(mode);
    }
    fn active_status_display(&mut self, display: crate::terminal::StatusDisplay) {
        self.terminal.status_display = display;
    }

    fn decaln(&mut self) {
        self.terminal.decaln();
    }
    fn full_reset(&mut self) {
        let held = self.terminal.modes.get(Mode::SynchronizedOutput);
        self.terminal.full_reset();
        if held {
            self.render_hold(false);
        }
        self.clipboard.reset();
        self.progress_report(osc::ProgressReport {
            state: osc::ProgressState::Remove,
            progress: None,
        });
        self.program_status(&osc::ProgramStatus::Report(
            osc::ProgramStatusReport::clear(),
        ));
        if self.supports(EffectKind::Reset) {
            self.with_effects(|fx, ctx| fx.reset(ctx));
        }
    }

    fn cursor_style(&mut self, style: CursorStyle) {
        self.terminal.set_cursor_style(style);
    }

    fn soft_reset(&mut self) {
        self.terminal.soft_reset();
    }

    fn window_title(&mut self, title: &str) {
        self.log_truncated("title", title.len(), 1024);
        self.terminal
            .set_title(&title.as_bytes()[..title.len().min(1024)]);
        if self.supports(EffectKind::TitleChanged) {
            self.with_effects(|fx, ctx| fx.title_changed(ctx));
        }
    }
    fn report_pwd(&mut self, url: &[u8]) {
        self.log_truncated("pwd url", url.len(), 4096);
        self.terminal.set_pwd(&url[..url.len().min(4096)]);
        if self.supports(EffectKind::PwdChanged) {
            self.with_effects(|fx, ctx| fx.pwd_changed(ctx));
        }
    }
    fn semantic_prompt(&mut self, cmd: &osc::SemanticPrompt) {
        self.terminal.semantic_prompt(cmd);
        if self.effects.is_some() {
            self.report_prompt(cmd);
            return;
        }
        // Additionally surface command boundaries for the app's
        // `notify-on-command-finish`: `C` starts command output (timer start),
        // `D` ends the command (with its optional exit code). Other marks
        // (prompt/fresh-line) are row-tagging only.
        use osc::SemanticPromptAction as A;
        match cmd.action {
            A::EndInputStartOutput => {
                self.pending_command_boundaries
                    .push(CommandBoundary::OutputStart);
            }
            A::EndCommand => {
                self.pending_command_boundaries.push(CommandBoundary::End {
                    exit_code: cmd.exit_code(),
                });
            }
            _ => {}
        }
    }
    fn start_hyperlink(&mut self, uri: &[u8], id: Option<&[u8]>) {
        self.semantic_failure |= self.terminal.screen_mut().start_hyperlink(uri, id).is_err();
    }
    fn end_hyperlink(&mut self) {
        self.terminal.screen_mut().end_hyperlink();
    }
    fn color_operation(&mut self, requests: &osc::ColorList, terminator: osc::Terminator) {
        use osc::{ColorRequest, ColorTarget, Dynamic};
        // Query replies accumulate here and are written once at the end (one
        // pty message, matching upstream).
        let mut reply = String::new();
        for req in requests {
            match req {
                ColorRequest::Set { target, color } => match target {
                    ColorTarget::Palette(i) => {
                        self.terminal.flags.dirty.palette = true;
                        self.terminal.colors.palette.set(*i, *color);
                    }
                    ColorTarget::Dynamic(dynamic) => match dynamic {
                        Dynamic::Foreground => self.terminal.colors.foreground.set(*color),
                        Dynamic::Background => self.terminal.colors.background.set(*color),
                        Dynamic::Cursor => self.terminal.colors.cursor.set(*color),
                        _ => {}
                    },
                    ColorTarget::Special(_) => {}
                },
                ColorRequest::Reset(target) => match target {
                    ColorTarget::Palette(i) => {
                        self.terminal.flags.dirty.palette = true;
                        self.terminal.colors.palette.reset(*i);
                    }
                    ColorTarget::Dynamic(dynamic) => match dynamic {
                        Dynamic::Foreground => self.terminal.colors.foreground.reset(),
                        Dynamic::Background => self.terminal.colors.background.reset(),
                        Dynamic::Cursor => self.terminal.colors.cursor.reset(),
                        _ => {}
                    },
                    ColorTarget::Special(_) => {}
                },
                ColorRequest::ResetPalette => {
                    let palette = &mut self.terminal.colors.palette;
                    // OSC 104 resets only entries explicitly changed by OSC.
                    for index in palette.mask.iter_set() {
                        self.terminal.flags.dirty.palette = true;
                        palette.current[index] = palette.original[index];
                    }
                    palette.mask = Default::default();
                }
                // Query: report the current color in the xterm 16-bit form.
                // Port of `colorOperation`'s `.query` arm + `writeXtermColorReport`
                // + `colorForXterm` (14c829883). Unsupported targets / unset
                // dynamics resolve to `None` and are skipped.
                ColorRequest::Query(target) => {
                    // The report format is config-driven; `None` suppresses the
                    // reply entirely.
                    let encoded = match self.osc_color_report_format {
                        OscColorReportFormat::None => continue,
                        OscColorReportFormat::Bit8 => {
                            self.color_for_xterm(*target).map(|c| c.encode_rgb8())
                        }
                        OscColorReportFormat::Bit16 => {
                            self.color_for_xterm(*target).map(|c| c.encode_rgb16())
                        }
                    };
                    let Some(encoded) = encoded else {
                        continue;
                    };
                    match target {
                        ColorTarget::Palette(i) => {
                            let _ = write!(reply, "\x1b]4;{i};{encoded}");
                        }
                        ColorTarget::Dynamic(dynamic) => {
                            let _ = write!(reply, "\x1b]{};{encoded}", *dynamic as u16);
                        }
                        ColorTarget::Special(_) => {}
                    }
                    reply.push_str(str::from_utf8(terminator.as_bytes()).unwrap_or("\x1b\\"));
                }
                ColorRequest::ResetSpecial => {}
            }
        }
        if !reply.is_empty() {
            self.write_pty(reply.as_bytes());
        }
    }
    fn kitty_color(&mut self, cmd: &osc::KittyColorProtocol) {
        // Port of `kittyColorOperation` (14c829883): set/reset mirror the OSC
        // 4/10/11/12 effects; queries report the current color in the 8-bit
        // `rgb:RR/GG/BB` form, all concatenated after a single `\x1b]21` prefix
        // and closed with the request terminator.
        use osc::{KittyColorKind as Kind, KittyColorRequest as Req, KittyColorSpecial as Special};
        let mut reply = String::new();
        for item in &cmd.list {
            match item {
                Req::Set { key, color } => match key {
                    Kind::Palette(p) => {
                        self.terminal.flags.dirty.palette = true;
                        self.terminal.colors.palette.set(*p, *color);
                    }
                    Kind::Special(Special::Foreground) => {
                        self.terminal.colors.foreground.set(*color)
                    }
                    Kind::Special(Special::Background) => {
                        self.terminal.colors.background.set(*color)
                    }
                    Kind::Special(Special::Cursor) => self.terminal.colors.cursor.set(*color),
                    Kind::Special(_) => {}
                },
                Req::Reset(key) => match key {
                    Kind::Palette(p) => {
                        self.terminal.flags.dirty.palette = true;
                        self.terminal.colors.palette.reset(*p);
                    }
                    Kind::Special(Special::Foreground) => self.terminal.colors.foreground.reset(),
                    Kind::Special(Special::Background) => self.terminal.colors.background.reset(),
                    Kind::Special(Special::Cursor) => self.terminal.colors.cursor.reset(),
                    Kind::Special(_) => {}
                },
                Req::Query(key) => {
                    match self.color_for_kitty(*key) {
                        Some(color) => {
                            if reply.is_empty() {
                                reply.push_str("\x1b]21");
                            }
                            let _ = write!(reply, ";{key}={}", color.encode_rgb8());
                        }
                        None => {
                            // Terminal-backed key with no value → empty report;
                            // a non-terminal-backed key is skipped entirely.
                            if key.has_terminal_query_color() {
                                if reply.is_empty() {
                                    reply.push_str("\x1b]21");
                                }
                                let _ = write!(reply, ";{key}=");
                            }
                        }
                    }
                }
            }
        }
        if !reply.is_empty() {
            reply.push_str(str::from_utf8(cmd.terminator.as_bytes()).unwrap_or("\x1b\\"));
            self.write_pty(reply.as_bytes());
        }
    }
    fn mouse_shape(&mut self, value: &str) {
        // OSC 22: parse the shape name and store it. An unrecognized name is
        // ignored (upstream logs and drops it). The apprt reads
        // `terminal.mouse_shape` and applies the native cursor. Port of
        // `stream_handler.setMouseShape`.
        if value.is_empty() {
            self.terminal.mouse_shape = crate::terminal::MouseShape::Text;
        } else if let Some(shape) = crate::terminal::MouseShape::from_name(value) {
            self.terminal.mouse_shape = shape;
        }
    }
    fn clipboard(&mut self, kind: u8, data: &str, terminator: osc::Terminator) {
        self.osc_52(kind, data, terminator);
    }
    fn kitty_clipboard(&mut self, cmd: &osc::KittyClipboardProtocol) {
        self.osc_5522(cmd);
    }

    // ---- reports: build the reply bytes and push onto `output` ----------
    fn request_xt_checksum(&mut self, request: ChecksumRequest) {
        if self.xt_checksum_reporting {
            let reply = request.reply(&self.terminal);
            self.write_pty(reply.as_bytes());
        }
    }

    fn xt_checksum_extension(&mut self, flags: u8) {
        if self.xt_checksum_reporting {
            self.terminal.flags.xt_checksum = flags;
        }
    }

    fn device_attributes(&mut self, req: DeviceAttributesReq) {
        let attr = self.attributes();
        let reply = match req {
            DeviceAttributesReq::Primary => {
                let mut s = format!("\x1b[?{}", attr.conformance_level);
                for feature in &attr.features {
                    let _ = write!(s, ";{feature}");
                }
                s.push('c');
                s
            }
            DeviceAttributesReq::Secondary => format!(
                "\x1b[>{};{};{}c",
                attr.device_type, attr.firmware_version, attr.rom_cartridge
            ),
            DeviceAttributesReq::Tertiary => format!("\x1bP!|{:08X}\x1b\\", attr.unit_id),
        };
        self.write_pty(reply.as_bytes());
    }
    fn device_status(&mut self, req: DeviceStatusReq) {
        match req {
            DeviceStatusReq::OperatingStatus => self.write_pty(b"\x1b[0n"),
            DeviceStatusReq::Visibility => self.write_pty(if self.terminal.flags.visible {
                b"\x1b[?999;1n"
            } else {
                b"\x1b[?999;2n"
            }),
            DeviceStatusReq::Printer => self.write_pty(b"\x1b[?13n"),
            DeviceStatusReq::UserDefinedKeys => self.write_pty(b"\x1b[?21n"),
            DeviceStatusReq::Keyboard => {
                let level = self.attributes().conformance_level;
                self.write_pty(match level {
                    64.. => b"\x1b[?27;0;0;0n",
                    63 => b"\x1b[?27;0;0n",
                    _ => b"\x1b[?27;0n",
                });
            }
            DeviceStatusReq::Locator => self.write_pty(b"\x1b[?50n"),
            DeviceStatusReq::LocatorType => self.write_pty(b"\x1b[?57;0n"),
            DeviceStatusReq::MacroSpace => self.write_pty(b"\x1b[0*{"),
            DeviceStatusReq::MemoryChecksum(id) => {
                self.write_pty(format!("\x1bP{id}!~0000\x1b\\").as_bytes())
            }
            DeviceStatusReq::DataIntegrity => self.write_pty(b"\x1b[?70n"),
            DeviceStatusReq::MultipleSessions => self.write_pty(b"\x1b[?83n"),
            DeviceStatusReq::CursorPosition | DeviceStatusReq::ExtendedCursorPosition => {
                let (x, y) = if self.terminal.modes.get(Mode::Origin) {
                    (
                        self.terminal
                            .screen()
                            .cursor
                            .x
                            .saturating_sub(self.terminal.scrolling_region.left),
                        self.terminal
                            .screen()
                            .cursor
                            .y
                            .saturating_sub(self.terminal.scrolling_region.top),
                    )
                } else {
                    (
                        self.terminal.screen().cursor.x,
                        self.terminal.screen().cursor.y,
                    )
                };
                let resp = if req == DeviceStatusReq::ExtendedCursorPosition {
                    format!("\x1b[?{};{};1R", y + 1, x + 1)
                } else {
                    format!("\x1b[{};{}R", y + 1, x + 1)
                };
                self.write_pty(resp.as_bytes());
            }
            DeviceStatusReq::ColorScheme => {
                // Port of `device_status.encodeColorSchemeReport`: dark →
                // `CSI ? 997 ; 1 n`, light → `CSI ? 997 ; 2 n`. With no scheme
                // known we stay silent (upstream's `color_scheme` effect
                // returns null → no reply).
                let scheme = if self.supports(EffectKind::ColorScheme) {
                    self.with_effects(|fx, ctx| fx.color_scheme(ctx)).flatten()
                } else {
                    self.color_scheme
                };
                match scheme {
                    Some(ColorScheme::Dark) => self.write_pty(b"\x1b[?997;1n"),
                    Some(ColorScheme::Light) => self.write_pty(b"\x1b[?997;2n"),
                    None => {}
                }
            }
        }
    }
    fn request_mode(&mut self, mode: Mode) {
        if mode == Mode::KittyPasteEvents && !self.supports(EffectKind::ClipboardRead) {
            self.write_pty(b"\x1b[?5522;0$y");
            return;
        }
        let report = self
            .terminal
            .modes
            .get_report(modes::ModeTag::from_mode(mode));
        let mut s = String::new();
        report.encode(&mut s);
        self.write_pty(s.as_bytes());
    }
    fn request_mode_unknown(&mut self, mode_raw: u16, ansi: bool) {
        let report = self.terminal.modes.get_report(modes::ModeTag {
            value: mode_raw,
            ansi,
        });
        let mut s = String::new();
        report.encode(&mut s);
        self.write_pty(s.as_bytes());
    }
    fn tmux(&mut self, notification: Notification) {
        // Control mode ended: stop suppressing grid painting *here*, in the byte
        // stream, rather than waiting for the app to drain this notification and
        // clear the flag itself. Whatever launched `tmux -CC` — usually the
        // user's shell — owns the pty again the moment tmux exits, and the parse
        // thread runs ahead of the app's drain, so anything it writes in that gap
        // (classically the shell's first prompt) would be silently dropped: the
        // "tmux exited but the window shows no prompt" symptom. Clearing it on
        // the same byte that ends control mode closes that window entirely.
        if matches!(notification, Notification::Exit) {
            self.suppress_print = false;
        }
        // Queue the control-mode notification for the app-tails Viewer (ADR 004
        // slice 5) to drain via `take_tmux_notifications`. Additive event seam
        // mirroring the pending clipboard/notification queues; upstream feeds
        // these straight into the `?*Viewer` (`stream_handler.zig:393`).
        if self.effects.is_none() {
            self.pending_tmux.push(notification);
        } else if self.supports(EffectKind::Tmux) {
            self.with_effects(|fx, ctx| fx.tmux(ctx, &notification));
        }
    }
    fn decrqss(&mut self, setting: dcs::Decrqss) {
        // dcs.zig Command.DECRQSS.encode emits an invalid reply for an
        // unrecognized request, including a disabled margin query.
        use crate::screen::cursor::CursorStyle;
        let body = match setting {
            // SGR: the params from `printAttributes`, suffixed with the
            // request's own final byte `m` (xterm echoes the setting).
            dcs::Decrqss::Sgr => format!("{}m", self.terminal.print_attributes()),
            // DECSCUSR: the current cursor style + blink, encoded as the 1..6
            // parameter DECSCUSR would take (block/underline/bar × blink), plus
            // the ` q` final. block_hollow has no DECSCUSR value so it reports
            // as block. Port of `stream_handler.zig:501-513`.
            dcs::Decrqss::Decscusr => {
                let blink = self.terminal.modes.get(Mode::CursorBlinking);
                let n: u8 = match self.terminal.screen().cursor.cursor_style {
                    CursorStyle::Block | CursorStyle::BlockHollow => {
                        if blink {
                            1
                        } else {
                            2
                        }
                    }
                    CursorStyle::Underline => {
                        if blink {
                            3
                        } else {
                            4
                        }
                    }
                    CursorStyle::Bar => {
                        if blink {
                            5
                        } else {
                            6
                        }
                    }
                };
                format!("{n} q")
            }
            // DECSTBM: report the current scrolling region as `top;bottom r`.
            dcs::Decrqss::Decstbm => format!(
                "{};{}r",
                self.terminal.scrolling_region.top + 1,
                self.terminal.scrolling_region.bottom + 1
            ),
            // DECSLRM: `left;right s`, but ONLY when left/right-margin mode
            // (DECLRMM, mode 69) is enabled; otherwise the request is invalid
            // and we emit the empty (valid=0) response. Port of
            // `stream_handler.zig:522-531`.
            dcs::Decrqss::Decslrm => {
                if self.terminal.modes.get(Mode::EnableLeftAndRightMargin) {
                    format!(
                        "{};{}s",
                        self.terminal.scrolling_region.left + 1,
                        self.terminal.scrolling_region.right + 1
                    )
                } else {
                    String::new()
                }
            }
            dcs::Decrqss::ModifyOtherKeys => self.terminal.modify_other_keys_report(),
            // Unrecognized / unhandled request: empty payload → valid=0.
            dcs::Decrqss::None => String::new(),
        };
        let valid = u8::from(!body.is_empty());
        let reply = format!("\x1bP{valid}$r{body}\x1b\\");
        self.write_pty(reply.as_bytes());
    }
    fn xtversion(&mut self) {
        let mut response = b"\x1bP>|".to_vec();
        if self.supports(EffectKind::Xtversion) {
            let mut version = Vec::new();
            self.with_effects(|fx, ctx| fx.xtversion(ctx, &mut version));
            // Compatibility wire identifier for the 1.1 library callback API.
            response.extend_from_slice(if version.is_empty() {
                b"libghostty"
            } else {
                &version
            });
        } else {
            response.extend_from_slice(self.xtversion.as_bytes());
        }
        response.extend_from_slice(b"\x1b\\");
        if response.len() < 288 {
            self.write_pty(&response);
        }
    }
    fn xtgettcap(&mut self, cmd: &mut dcs::XtGetTcap) {
        if !self.write_pty_enabled {
            return;
        }
        // Each supported key produces a separate write effect. Never fall
        // back to the app's static TN entry for an unconfigured embedder.
        while let Some(key) = cmd.next_key() {
            let reply = if key == b"544E" {
                if self.terminfo_name.is_empty() {
                    continue;
                }
                crate::terminfo::encode_response(key, &self.terminfo_name)
            } else if let Some(reply) = crate::terminfo::xtgettcap_response(key) {
                reply
            } else {
                continue;
            };
            self.write_pty(&reply);
        }
    }
    fn size_report(&mut self, style: SizeReportStyle) {
        if style == SizeReportStyle::Csi21t {
            if self.title_reporting {
                let title = self.terminal.get_title().unwrap_or_default();
                self.write_pty(&[b"\x1b]l", title, b"\x1b\\"].concat());
            }
            return;
        }
        if let Some(size) = self.report_size() {
            let reply = match style {
                SizeReportStyle::Csi14t => {
                    format!("\x1b[4;{};{}t", size.height_px(), size.width_px())
                }
                SizeReportStyle::Csi16t => {
                    format!("\x1b[6;{};{}t", size.cell_height, size.cell_width)
                }
                SizeReportStyle::Csi18t => format!("\x1b[8;{};{}t", size.rows, size.columns),
                SizeReportStyle::Csi19t => format!("\x1b[9;{};{}t", size.rows, size.columns),
                SizeReportStyle::Csi21t => unreachable!(),
            };
            self.write_pty(reply.as_bytes());
        }
    }

    // ---- REP ------------------------------------------------------------
    fn print_repeat(&mut self, count: u16) {
        if self.suppress_print {
            return;
        }
        self.terminal.print_repeat(count as usize);
    }

    // ---- kitty keyboard protocol ----------------------------------------
    fn kitty_keyboard_query(&mut self) {
        // Port of `queryKittyKeyboard`: `CSI ? <flags> u` with the current
        // stack value (a u5).
        let flags = self.terminal.screen().kitty_keyboard.current().int();
        let resp = format!("\x1b[?{flags}u");
        self.write_pty(resp.as_bytes());
    }
    fn kitty_keyboard_push(&mut self, flags: crate::screen::kitty_key::Flags) {
        self.terminal.screen_mut().kitty_keyboard.push(flags);
    }
    fn kitty_keyboard_pop(&mut self, count: u16) {
        self.terminal
            .screen_mut()
            .kitty_keyboard
            .pop(count as usize);
    }
    fn kitty_keyboard_set(
        &mut self,
        mode: crate::screen::kitty_key::SetMode,
        flags: crate::screen::kitty_key::Flags,
    ) {
        self.terminal.screen_mut().kitty_keyboard.set(mode, flags);
    }

    // ---- XTWINOPS title stack (no terminal-core effect) -----------------
    fn title_push(&mut self, _index: u16) {
        // Port of upstream's `.title_push => {}`: the title stack lives in the
        // apprt/surface layer, not the terminal core.
    }
    fn title_pop(&mut self, _index: u16) {
        // Port of upstream's `.title_pop => {}`.
    }

    // ---- XTSHIFTESCAPE (state only) -------------------------------------
    fn mouse_shift_capture(&mut self, capture: bool) {
        // Port of `.mouse_shift_capture => self.terminal.flags.mouse_shift_capture = …`.
        self.terminal.flags.mouse_shift_capture = if capture {
            crate::terminal::MouseShiftCapture::True
        } else {
            crate::terminal::MouseShiftCapture::False
        };
    }

    fn modify_key_query(&mut self) {
        self.write_pty(format!("\x1b[{}", self.terminal.modify_other_keys_report()).as_bytes());
    }

    fn modify_key_format(&mut self, format: ModifyKeyFormat) {
        // Port of `setModifyKeyFormat`: only the `other_keys` numeric form
        // (`CSI > 4 ; 2 m`) enables modify-other-keys mode 2; every other
        // format clears it.
        self.terminal.flags.modify_other_keys_2 = format == ModifyKeyFormat::OtherKeysNumeric;
    }

    // ---- APC (kitty graphics / glyph) -----------------------------------
    fn apc_start(&mut self) {
        self.apc_handler.start();
    }
    fn apc_put(&mut self, byte: u8) {
        let log = self.terminal.log();
        self.apc_handler.feed_with_log(byte, log);
    }
    fn apc_put_slice(&mut self, bytes: &[u8]) {
        let log = self.terminal.log();
        self.apc_handler.feed_slice_with_log(bytes, log);
    }
    fn apc_cancel(&mut self) {
        // End releases the capture. Only a real terminator executes it.
        drop(self.apc_handler.end_with_log(self.terminal.log()));
    }
    fn apc_end(&mut self) {
        let Some(cmd) = self.apc_handler.end_with_log(self.terminal.log()) else {
            return;
        };
        match cmd {
            apc::Command::Kitty(kitty_cmd) => {
                if let Some(resp) = kitty::execute(&mut self.terminal, &kitty_cmd) {
                    // Encode the response as a complete APC sequence and write
                    // it. `Response::encode` returns the empty string when there
                    // is nothing to say (no id/number), in which case we write
                    // nothing.
                    let encoded = resp.encode();
                    if !encoded.is_empty() {
                        self.write_pty(encoded.as_bytes());
                    }
                }
            }
            apc::Command::Glyph(request) => {
                if let Some(response) = self.terminal.glyph_protocol(&request) {
                    self.write_pty(response.to_string().as_bytes());
                }
            }
            // Only produced when `Handler::unknown_max_bytes` is set.
            apc::Command::Unknown(sequence) => {
                if self.supports(EffectKind::UnknownSequence) {
                    self.with_effects(|fx, ctx| {
                        fx.unknown_sequence(
                            ctx,
                            &UnknownSequence::Apc {
                                content: &sequence.content,
                                truncated: sequence.truncated,
                            },
                        )
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
