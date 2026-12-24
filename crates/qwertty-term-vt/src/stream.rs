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
//! Replies (DSR/DA/CPR/DECRQSS) are collected into a caller-drainable output
//! queue on `TerminalHandler` (its `output` field), matching how the spike
//! accumulated replies and how upstream surfaces them via a `writePty`
//! effect callback. The differential harness compares screen text + cursor,
//! so replies only need to be *collected*, not routed anywhere.
//!
//! # Fast-path scalar/SIMD split (note only)
//!
//! Upstream's `nextSlice` has a SIMD `utf8DecodeUntilControlSeq` bulk path
//! and hand-inlined `csi_entry`/`csi_param` fast paths that dispatch without
//! going through `Parser.next`. Those are behavior-equivalent throughput
//! optimizations (Phase-7 perf item per the rewrite prompt). This port
//! implements only the scalar path: ground-state bytes go through the
//! [`Utf8Decoder`]; non-ground bytes go through [`Parser::next`]; the CSI
//! fast paths are omitted because `Parser::next` already produces identical
//! actions.

use std::fmt::Write as _;

use crate::apc;
use crate::color::Rgb;
use crate::csi::{EraseDisplay, EraseLine, TabClear};
use crate::dcs;
use crate::kitty;
use crate::modes::{self, Mode};
use crate::osc;
use crate::parser::{Action, MAX_INTERMEDIATE, MAX_PARAMS, Parser, State};
use crate::sgr;
use crate::terminal::{SwitchScreenMode, Terminal};
use crate::tmux::Notification;
use crate::utf8_decoder::Utf8Decoder;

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
    #[inline]
    fn intermediates(&self) -> &[u8] {
        &self.intermediates[..self.intermediates_len as usize]
    }
    #[inline]
    fn params(&self) -> &[u16] {
        &self.params[..self.params_len as usize]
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

/// Length of the leading run of bytes that are all `< 0x80` (ASCII) and not
/// ESC (`0x1B`) — i.e. bytes that decode to themselves as single-byte
/// codepoints and don't break the ground-state run. Uses SWAR (SIMD-within-a-
/// register) over `u64` words to find the first "interesting" byte 8 at a time,
/// falling back to a byte scan for the head/tail. Scalar analogue of upstream's
/// `simd.vt`/`indexOfInterestingCharacter` scan.
#[inline]
fn ascii_non_esc_run(input: &[u8]) -> usize {
    const LANES: usize = 8;
    // Broadcast masks: high bit of every byte, and 0x1B in every byte.
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const ESC: u64 = 0x1B1B_1B1B_1B1B_1B1B;
    const ONES: u64 = 0x0101_0101_0101_0101;

    let n = input.len();
    let mut i = 0;

    // Word-at-a-time scan.
    while i + LANES <= n {
        // SAFETY: `i + LANES <= n`, so the 8 bytes at `i` are in bounds. Read
        // unaligned (input may not be 8-aligned).
        let word = u64::from_le_bytes(unsafe { *(input.as_ptr().add(i) as *const [u8; LANES]) });
        // Any byte >= 0x80: high bit set directly.
        let high = word & HIGH;
        // Any byte == 0x1B: xor with the broadcast, then a byte is zero iff it
        // matched. The classic "byte is zero" trick: (x - 1) & ~x & 0x80.
        let x = word ^ ESC;
        let esc = x.wrapping_sub(ONES) & !x & HIGH;
        let interesting = high | esc;
        if interesting != 0 {
            // First interesting byte is at the lowest set 0x80 bit / 8.
            return i + (interesting.trailing_zeros() as usize / 8);
        }
        i += LANES;
    }

    // Scalar tail.
    while i < n {
        let b = input[i];
        if b >= 0x80 || b == 0x1B {
            break;
        }
        i += 1;
    }
    i
}

/// True if `b` is a UTF-8 continuation byte (`10xxxxxx`).
#[inline(always)]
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

    // ---- C0 / simple motion --------------------------------------------
    fn backspace(&mut self) {}
    fn carriage_return(&mut self) {}
    fn linefeed(&mut self) {}
    fn index(&mut self) {}
    fn next_line(&mut self) {}
    fn reverse_index(&mut self) {}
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
    fn set_attribute(&mut self, attr: sgr::Attribute) {}

    // ---- protected mode / status ---------------------------------------
    fn protected_mode(&mut self, mode: crate::terminal::ProtectedMode) {}
    fn active_status_display(&mut self, display: crate::terminal::StatusDisplay) {}

    // ---- reset / alignment ---------------------------------------------
    fn decaln(&mut self) {}
    fn full_reset(&mut self) {}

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
    fn report_pwd(&mut self, url: &str) {}
    fn semantic_prompt(&mut self, cmd: &osc::SemanticPrompt) {}
    /// OSC 8 hyperlink start (`ESC ] 8 ; params ; uri ST`). `uri` is the link
    /// target; `id` is the optional `id=` param that lets multiple
    /// non-contiguous runs form one logical link. Port of
    /// `stream_terminal.Handler.startHyperlink`.
    fn start_hyperlink(&mut self, uri: &str, id: Option<&str>) {}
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
    fn clipboard(&mut self, kind: u8, data: &str) {}
    /// OSC 5522, the kitty clipboard protocol.
    fn kitty_clipboard(&mut self, cmd: &osc::KittyClipboardProtocol) {}
    /// OSC 9 / OSC 777 desktop notification (`ESC ] 9 ; body ST` iTerm2-style,
    /// or `ESC ] 777 ; notify ; title ; body ST` rxvt-style). Upstream hands
    /// the parsed `title`/`body` up to the apprt surface, which rate-limits and
    /// delivers the OS notification (gated by `desktop-notifications`); this
    /// trait method is the same seam. `title` is empty for the OSC 9 form.
    fn show_desktop_notification(&mut self, title: &str, body: &str) {}
    /// OSC 9;4 ConEmu progress report (`ESC ] 9 ; 4 ; state ; progress ST`).
    /// Upstream surfaces this to the apprt, which renders an in-surface progress
    /// bar (gated by `progress-style`); this trait method is the same seam.
    fn progress_report(&mut self, report: osc::ProgressReport) {}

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

    // ---- DCS ------------------------------------------------------------
    fn dcs_hook(&mut self, dcs: crate::parser::Dcs) {}
    fn dcs_put(&mut self, byte: u8) {}
    fn dcs_unhook(&mut self) {}

    // ---- XTWINOPS size reports (CSI 14/16/18/21 t) ----------------------
    fn size_report(&mut self, style: SizeReportStyle) {}

    // ---- XTMODKEYS (CSI > Pp ; Pv m) ------------------------------------
    fn modify_key_format(&mut self, format: ModifyKeyFormat) {}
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
    /// `CSI ? 996 n` — report the current light/dark color scheme (mode 2031
    /// family). The `?` prefix is required.
    ColorScheme,
}

impl DeviceStatusReq {
    /// Port of `device_status.reqFromInt`. The `question` flag is the `?`
    /// private-marker: upstream's entry table pins each request to a specific
    /// marker, so `CSI 6 n` (CPR) is valid but the private `CSI ? 6 n` is not,
    /// and the color-scheme report is only valid as `CSI ? 996 n`.
    fn from_int(value: u16, question: bool) -> Option<DeviceStatusReq> {
        match (value, question) {
            (5, false) => Some(DeviceStatusReq::OperatingStatus),
            (6, false) => Some(DeviceStatusReq::CursorPosition),
            (996, true) => Some(DeviceStatusReq::ColorScheme),
            _ => None,
        }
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

/// XTWINOPS size-report style (`CSI 14/16/18/21 t`). Port of
/// `csi.SizeReportStyle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeReportStyle {
    /// `CSI 14 t` — text-area size in pixels.
    Csi14t,
    /// `CSI 16 t` — cell size in pixels.
    Csi16t,
    /// `CSI 18 t` — text-area size in characters.
    Csi18t,
    /// `CSI 21 t` — window title report.
    Csi21t,
}

/// Cell dimensions in pixels, supplied by the embedder for XTWINOPS pixel/cell
/// size reports (`CSI 14/16/18 t`). The terminal derives the text-area pixel
/// size as `columns × width` / `rows × height`. Port of the `cell_width`/
/// `cell_height` fields of `size_report.Size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub width: u32,
    pub height: u32,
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
    /// Bytes consumed by the last [`Self::decode_until_control_seq`] scan.
    scan_consumed: usize,
}

/// Bulk-decode codepoint buffer length (matches upstream's `cp_buf` in
/// `nextSlice`). Boxed so the `Stream` struct stays small on the stack.
const CP_BUF_LEN: usize = 4096;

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
            scan_consumed: 0,
        }
    }

    /// Feed a slice of bytes. Port of `nextSlice` (scalar path).
    ///
    /// The hot path is the ground-state decode-until-control-seq scan: while
    /// the parser is in ground state and the UTF-8 decoder has no pending
    /// bytes, this bulk-decodes a run of codepoints into a scratch buffer and
    /// hands each printable run to `Handler::print_slice` in one call, instead
    /// of stepping the parser byte-by-byte. Non-ground bytes and partial UTF-8
    /// fall back to the per-byte `next` path. This mirrors upstream's
    /// `nextSlice`/`nextSliceCapped` structure. The bulk decode is scalar (a
    /// SWAR ASCII scan plus a well-formed multibyte fast path in
    /// [`Self::decode_until_control_seq`]) rather than true SIMD, which remains
    /// a deferred perf item; the CSI-param bulk fast path is landed.
    pub fn feed(&mut self, input: &[u8]) {
        let mut offset = 0;

        while offset < input.len() {
            // Drain any partial UTF-8 sequence carried across a previous call
            // or run: process byte-at-a-time until the decoder is idle.
            while self.utf8.is_partial() {
                if offset >= input.len() {
                    return;
                }
                self.next_utf8(input[offset]);
                offset += 1;
            }

            // If we're not in ground state (mid control sequence), process
            // per-byte until we return to ground.
            while self.parser.state() != State::Ground {
                if offset >= input.len() {
                    return;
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
                    // Materialize the borrowed action before dispatch so the
                    // parser borrow ends first, matching next_non_utf8.
                    let emitted = action.map(Emitted::from_action);
                    if handled {
                        offset += 1;
                        if let Some(Emitted::Csi(csi)) = emitted {
                            self.csi_dispatch(&csi);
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
                        // Materialize the borrowed action before dispatch (the
                        // parser borrow must end first), matching next_non_utf8.
                        let emitted = Emitted::from_action(action);
                        offset += consumed;
                        if let Emitted::Csi(csi) = emitted {
                            self.csi_dispatch(&csi);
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
                        continue;
                    }
                    if offset >= input.len() {
                        return;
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
                        return;
                    }
                    // The next byte exits the string state; the per-byte path
                    // below handles it (emitting apc_end as today).
                }

                self.next_non_utf8(input[offset]);
                offset += 1;
            }

            if offset >= input.len() {
                return;
            }

            // Ground state + idle decoder: bulk-decode until a control byte.
            let cp_count = self.decode_until_control_seq(&input[offset..]);
            let consumed = self.scan_consumed;
            self.dispatch_ground_run(cp_count);
            offset += consumed;

            // The scan stops *before* a control byte (ESC) without consuming
            // it, so a scan can legitimately consume zero bytes (e.g. input
            // starts with ESC). Guarantee forward progress and drive that byte
            // through the scalar path, which performs the ground->escape
            // transition (matching `handle_codepoint`). Any subsequent control
            // sequence is finished by the non-ground loop at the top.
            if consumed == 0 {
                if offset >= input.len() {
                    return;
                }
                self.next(input[offset]);
                offset += 1;
            }
            // Loop: re-check decoder-partial / non-ground / more input.
        }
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

    /// Bulk-decode ground-state bytes into `self.cp_buf` until the next ESC
    /// (0x1B) or until the decoder would need bytes not yet present (partial
    /// UTF-8 at the end of `input`). Records the number of *bytes* consumed in
    /// `self.scan_consumed` and returns the number of *codepoints* produced.
    ///
    /// Scalar analogue of `simd.vt.utf8DecodeUntilControlSeq`: it stops at ESC
    /// so `feed` can hand the control sequence to the parser, and it leaves any
    /// trailing incomplete UTF-8 sequence unconsumed (the decoder holds no
    /// partial state on return unless the whole tail was a partial sequence, in
    /// which case `feed`'s drain loop finishes it on the next chunk). C0
    /// controls other than ESC are emitted into the buffer as their codepoints
    /// (all <= 0xF), and split back out by `dispatch_ground_run`.
    fn decode_until_control_seq(&mut self, input: &[u8]) -> usize {
        let cap = self.cp_buf.len();
        let mut n = 0; // codepoints produced
        let mut i = 0; // bytes consumed
        while i < input.len() && n < cap {
            let byte = input[i];
            // ESC breaks the run so the parser state machine can take over.
            // (handle_codepoint would set escape state manually; we stop here
            // and let feed's non-ground loop drive the escape sequence.)
            if byte == 0x1B {
                break;
            }
            // ASCII fast path: when the decoder is idle, a byte < 0x80 is a
            // complete 1-byte codepoint equal to the byte itself (the Hoehrmann
            // DFA emits exactly `byte` for char-class 0 in the ACCEPT state).
            // Skip the table lookups for the common ASCII run. C0 controls
            // (< 0x20) still land here as codepoints <= 0x1F and are split back
            // out to `execute` by `dispatch_ground_run`, matching the general
            // path. This mirrors what the SIMD decode-until-control-seq does in
            // bulk; here it is a scalar branch.
            if byte < 0x80 && !self.utf8.is_partial() {
                // SWAR bulk-copy the maximal run of "boring" ASCII bytes —
                // bytes that are < 0x80 and not ESC (0x1B). Each is a complete
                // 1-byte codepoint equal to itself, so the run copies straight
                // into `cp_buf` without per-byte decoder or ESC checks. This is
                // the scalar analogue of upstream's SIMD
                // `indexOfInterestingCharacter` scan feeding the bulk decode.
                // The run is bounded by both the remaining input and remaining
                // `cp_buf` capacity, so `n`/`i` stay in range.
                let budget = (input.len() - i).min(cap - n);
                let run = ascii_non_esc_run(&input[i..i + budget]);
                if run > 0 {
                    // ASCII byte == codepoint; widen each into the u32 buffer.
                    for k in 0..run {
                        self.cp_buf[n + k] = input[i + k] as u32;
                    }
                    n += run;
                    i += run;
                    continue;
                }
                // run == 0 means input[i] is < 0x80 but is ESC — handled by the
                // ESC break at the top of the loop on the next iteration. (This
                // is unreachable in practice: byte != 0x1B here, so run >= 1.)
                self.cp_buf[n] = byte as u32;
                n += 1;
                i += 1;
                continue;
            }
            // Fast path: decode complete, well-formed multi-byte sequences in
            // one shot (a few masks) instead of stepping the DFA per byte. This
            // is the hot path for CJK/emoji-heavy streams, where every byte is
            // >= 0x80 so the ASCII SWAR scan above matches nothing. The inner
            // loop stays here across a run of consecutive non-ASCII bytes so the
            // outer loop's ESC / `< 0x80` / partial re-checks are paid once per
            // run, not once per codepoint. It stops the moment the next byte is
            // ASCII (`< 0x80`) so ASCII-heavy mixed text falls straight back to
            // the SWAR scan without a wasted decode probe. Only valid when the
            // decoder is idle — a partial sequence must keep feeding the DFA so
            // its error-replacement and continuation state stay exact. A non-
            // ASCII byte that is ill-formed or truncated breaks out to the DFA
            // below, which is behavior-identical.
            if !self.utf8.is_partial() {
                let mut advanced = false;
                // `input[i] >= 0x80` holds on entry (we are past the ASCII gate
                // and not partial); the guard is for subsequent iterations.
                //
                // Interior fast region: while at least 4 bytes remain, a
                // well-formed sequence is fully in bounds, so decode without
                // per-byte bounds checks. Same acceptance logic as the checked
                // path, so behavior is identical.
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
        self.scan_consumed = i;
        n
    }

    /// Dispatch the first `cp_count` codepoints of `self.cp_buf` produced by
    /// [`Self::decode_until_control_seq`]: split off C0 controls (`cp <= 0xF`)
    /// as `execute`, and hand each maximal run of printable codepoints to
    /// `Handler::print_slice` in one call. Port of the inner emit loop of
    /// `nextSliceCapped`.
    fn dispatch_ground_run(&mut self, cp_count: usize) {
        let mut i = 0;
        while i < cp_count {
            let cp = self.cp_buf[i];
            if cp <= 0xF {
                self.execute(cp as u8);
                i += 1;
                continue;
            }
            let mut end = i + 1;
            while end < cp_count && self.cp_buf[end] > 0xF {
                end += 1;
            }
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
        // C0 control.
        if cp <= 0xF {
            self.execute(cp as u8);
            return;
        }
        // ESC: manually enter escape state (bypassing the table), matching
        // ghostty's fast path.
        if cp == 0x1B {
            self.parser.set_state(State::Escape);
            self.parser.clear();
            return;
        }
        self.handler.print(cp);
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

        for e in emitted {
            let Some(e) = e else { continue };
            match e {
                Emitted::Print(p) => self.handler.print(p as u32),
                Emitted::Execute(code) => self.execute(code),
                Emitted::Csi(csi) => self.csi_dispatch(&csi),
                Emitted::Esc(esc) => self.esc_dispatch(&esc),

                Emitted::OscStart => self.osc.reset(),
                Emitted::OscPut(b) => self.osc.next(b),
                Emitted::OscEnd(term) => {
                    if let Some(cmd) = self.osc.end(Some(term)) {
                        self.osc_dispatch(cmd);
                    }
                }

                Emitted::DcsHook(d) => {
                    if let Some(cmd) = self.dcs.hook(crate::parser::Dcs {
                        intermediates: d.intermediates(),
                        params: d.params(),
                        final_byte: d.final_byte,
                    }) {
                        self.dcs_command(cmd);
                    }
                }
                Emitted::DcsPut(b) => {
                    if let Some(cmd) = self.dcs.put(b) {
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
                Emitted::ApcEnd => self.handler.apc_end(),
            }
        }
    }

    fn dcs_command(&mut self, cmd: dcs::Command) {
        // DECRQSS and XTGETTCAP both produce a reply but no terminal-state
        // change. Upstream answers XTGETTCAP only at the app/termio layer (the
        // lib core ignores dcs_hook/put/unhook), so this has no differential
        // oracle coverage — it is verified by unit tests.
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
            self.esc_dispatch(&EscOwned {
                intermediates: [0; MAX_INTERMEDIATE],
                intermediates_len: 0,
                final_byte: c - 0x40,
            });
            return;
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
            _ => {}
        }
    }
}

// -------------------------------------------------------------------------
// CSI / ESC / OSC dispatch (port of csiDispatch / escDispatch / oscDispatch)
// -------------------------------------------------------------------------

impl<H: Handler> Stream<H> {
    /// Port of `csiDispatch`. Routes on the final byte + intermediates.
    fn csi_dispatch(&mut self, input: &CsiOwned) {
        let params: &[u16] = input.params();
        let intermediates: &[u8] = input.intermediates();

        // Helper: single count param (default 1), reject 2+.
        let one = |p: &[u16]| -> Option<u16> {
            match p.len() {
                0 => Some(1),
                1 => Some(p[0]),
                _ => None,
            }
        };

        match input.final_byte {
            // CUU
            b'A' | b'k' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_up(v);
                }
            }
            // CUD
            b'B' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_down(v);
                }
            }
            // CUF
            b'C' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_right(v);
                }
            }
            // CUB
            b'D' | b'j' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_left(v);
                }
            }
            // CNL
            b'E' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_down(v);
                    self.handler.carriage_return();
                }
            }
            // CPL
            b'F' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_up(v);
                    self.handler.carriage_return();
                }
            }
            // HPA
            b'G' | b'`' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_col(v);
                }
            }
            // CUP
            b'H' | b'f' => {
                if intermediates.is_empty() {
                    let pos = match params.len() {
                        0 => Some((1, 1)),
                        1 => Some((params[0], 1)),
                        2 => Some((params[0], params[1])),
                        _ => None,
                    };
                    if let Some((row, col)) = pos {
                        self.handler.cursor_pos(row, col);
                    }
                }
            }
            // CHT
            b'I' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.horizontal_tab(v);
                }
            }
            // ED
            b'J' => {
                let Some(protected) = protected_from_intermediates(intermediates) else {
                    return;
                };
                let mode = match params.len() {
                    0 => Some(EraseDisplay::Below),
                    1 => erase_display_from_param(params[0]),
                    _ => None,
                };
                if let Some(mode) = mode {
                    self.handler.erase_display(mode, protected);
                }
            }
            // EL
            b'K' => {
                let Some(protected) = protected_from_intermediates(intermediates) else {
                    return;
                };
                let mode = match params.len() {
                    0 => Some(EraseLine::Right),
                    1 if params[0] < 3 => Some(EraseLine::from_param(params[0] as u8)),
                    _ => None,
                };
                if let Some(mode) = mode {
                    self.handler.erase_line(mode, protected);
                }
            }
            // IL
            b'L' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.insert_lines(v);
                }
            }
            // DL
            b'M' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.delete_lines(v);
                }
            }
            // DCH
            b'P' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.delete_chars(v);
                }
            }
            // SU
            b'S' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.scroll_up(v);
                }
            }
            // SD
            b'T' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.scroll_down(v);
                }
            }
            // CTC (tab set/clear/reset)
            b'W' => match intermediates.len() {
                0 => {
                    if params.is_empty() || (params.len() == 1 && params[0] == 0) {
                        self.handler.tab_set();
                    } else if params.len() == 1 {
                        match params[0] {
                            2 => self.handler.tab_clear(TabClear::Current),
                            5 => self.handler.tab_clear(TabClear::All),
                            _ => {}
                        }
                    }
                }
                1 if intermediates[0] == b'?' && params.len() == 1 && params[0] == 5 => {
                    self.handler.tab_reset();
                }
                _ => {}
            },
            // ECH
            b'X' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.erase_chars(v);
                }
            }
            // CBT
            b'Z' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.horizontal_tab_back(v);
                }
            }
            // HPR
            b'a' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_col_relative(v);
                }
            }
            // REP (repeat previous char). Port of the `'b'` prong.
            b'b' => {
                if intermediates.is_empty() {
                    let count = match params.len() {
                        0 => Some(1),
                        1 => Some(params[0]),
                        _ => None,
                    };
                    if let Some(count) = count {
                        self.handler.print_repeat(count);
                    }
                }
            }
            // DA
            b'c' => {
                let req = match intermediates.len() {
                    0 => Some(DeviceAttributesReq::Primary),
                    1 => match intermediates[0] {
                        b'>' => Some(DeviceAttributesReq::Secondary),
                        b'=' => Some(DeviceAttributesReq::Tertiary),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(r) = req {
                    self.handler.device_attributes(r);
                }
            }
            // VPA
            b'd' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_row(v);
                }
            }
            // VPR
            b'e' => {
                if intermediates.is_empty()
                    && let Some(v) = one(params)
                {
                    self.handler.cursor_row_relative(v);
                }
            }
            // TBC
            b'g' => {
                if intermediates.is_empty() && params.len() == 1 {
                    match TabClear::from_param(params[0] as u8) {
                        TabClear::Current => self.handler.tab_clear(TabClear::Current),
                        TabClear::All => self.handler.tab_clear(TabClear::All),
                        TabClear::Other(_) => {}
                    }
                }
            }
            // SM
            b'h' => {
                if let Some(ansi) = mode_ansi(intermediates) {
                    for &m in params {
                        if let Some(mode) = modes::mode_from_int(m, ansi) {
                            self.handler.set_mode(mode, true);
                        }
                    }
                }
            }
            // RM
            b'l' => {
                if let Some(ansi) = mode_ansi(intermediates) {
                    for &m in params {
                        if let Some(mode) = modes::mode_from_int(m, ansi) {
                            self.handler.set_mode(mode, false);
                        }
                    }
                }
            }
            // SGR / XTMODKEYS
            b'm' => {
                if intermediates.is_empty() {
                    let mut p = sgr::Parser {
                        params,
                        params_sep: input.params_sep,
                        idx: 0,
                    };
                    while let Some(attr) = p.next() {
                        self.handler.set_attribute(attr);
                    }
                } else if intermediates.len() == 1 && intermediates[0] == b'>' {
                    // XTMODKEYS `CSI > Pp ; Pv m`. No params resets to legacy;
                    // otherwise params[0] selects the resource. Only the
                    // `other_keys` numeric form (`CSI > 4 ; 2 m`) has a
                    // terminal-state effect. Port of `stream.zig`'s `'>'`
                    // modify_key_format branch.
                    if let Some(format) = modify_key_format_from_params(params) {
                        self.handler.modify_key_format(format);
                    }
                }
            }
            // DSR
            b'n' => {
                if intermediates.is_empty()
                    || (intermediates.len() == 1 && intermediates[0] == b'?')
                {
                    if params.len() != 1 {
                        return;
                    }
                    let question = intermediates.len() == 1;
                    if let Some(req) = DeviceStatusReq::from_int(params[0], question) {
                        self.handler.device_status(req);
                    }
                }
            }
            // DECRQM. Upstream (`stream.zig`, both commit 2da015cd6 and current)
            // only reaches this dispatch for `intermediates.len == 2`, i.e. the
            // private form `CSI ? $ p` (ansi = false). The ANSI form `CSI $ p`
            // (one intermediate) is *dead code* in upstream: its inner
            // `len == 1 => $` branch sits under an outer `2 =>` arm that a
            // single-intermediate sequence never matches, so `CSI $ p` falls to
            // the `else` (log-and-ignore). We match that reachable behavior
            // exactly — only `? $ p` is answered.
            b'p' => {
                if intermediates.len() == 2
                    && intermediates[0] == b'?'
                    && intermediates[1] == b'$'
                    && params.len() == 1
                {
                    let raw = params[0];
                    match modes::mode_from_int(raw, false) {
                        Some(m) => self.handler.request_mode(m),
                        None => self.handler.request_mode_unknown(raw, false),
                    }
                }
            }
            // DECSCUSR / DECSCA / XTVERSION
            b'q' => {
                if intermediates.len() == 1 {
                    match intermediates[0] {
                        b' ' => {
                            let style = match params.len() {
                                0 => Some(CursorStyle::Default),
                                1 => cursor_style_from_param(params[0]),
                                _ => None,
                            };
                            if let Some(s) = style {
                                self.handler.cursor_style(s);
                            }
                        }
                        b'"' => {
                            let mode = match params.len() {
                                0 => Some(crate::terminal::ProtectedMode::Off),
                                1 => match params[0] {
                                    0 | 2 => Some(crate::terminal::ProtectedMode::Off),
                                    1 => Some(crate::terminal::ProtectedMode::Dec),
                                    _ => None,
                                },
                                _ => None,
                            };
                            if let Some(m) = mode {
                                self.handler.protected_mode(m);
                            }
                        }
                        b'>' => self.handler.xtversion(),
                        _ => {}
                    }
                }
            }
            // DECSTBM / DECRSM
            b'r' => match intermediates.len() {
                0 => match params.len() {
                    0 => self.handler.top_and_bottom_margin(0, 0),
                    1 => self.handler.top_and_bottom_margin(params[0], 0),
                    2 => self.handler.top_and_bottom_margin(params[0], params[1]),
                    _ => {}
                },
                1 if intermediates[0] == b'?' => {
                    for &m in params {
                        if let Some(mode) = modes::mode_from_int(m, false) {
                            self.handler.restore_mode(mode);
                        }
                    }
                }
                _ => {}
            },
            // DECSLRM / DECSC-save-mode / XTSHIFTESCAPE
            b's' => match intermediates.len() {
                0 => match params.len() {
                    0 => self.handler.left_and_right_margin_ambiguous(),
                    1 => self.handler.left_and_right_margin(params[0], 0),
                    2 => self.handler.left_and_right_margin(params[0], params[1]),
                    _ => {}
                },
                1 if intermediates[0] == b'?' => {
                    for &m in params {
                        if let Some(mode) = modes::mode_from_int(m, false) {
                            self.handler.save_mode(mode);
                        }
                    }
                }
                // XTSHIFTESCAPE (`CSI > Ps s`). State only; interpreted by the
                // input layer. Port of the `'>'` capture prong.
                1 if intermediates[0] == b'>' => {
                    let capture = match params.len() {
                        0 => Some(false),
                        1 => match params[0] {
                            0 => Some(false),
                            1 => Some(true),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(capture) = capture {
                        self.handler.mouse_shift_capture(capture);
                    }
                }
                _ => {}
            },
            // XTWINOPS (`CSI … t`). Size reports (14/16/18/21) + title push/pop
            // (22/23). Port of the `'t'` prong.
            b't' => {
                if intermediates.is_empty() && !params.is_empty() {
                    match params[0] {
                        // Size reports. 21 (title) is always answerable; 14/16/18
                        // (pixel/cell/char geometry) need the cell-size seam and
                        // stay silent until it's set (matching the lib layer,
                        // whose `size` effect returns null when absent). Each is
                        // gated on `params.len() == 1`: a report op carrying extra
                        // parameters is ignored, matching upstream
                        // (`stream.zig:2003-2030`, which `log.warn`s and drops it).
                        14 if params.len() == 1 => {
                            self.handler.size_report(SizeReportStyle::Csi14t)
                        }
                        16 if params.len() == 1 => {
                            self.handler.size_report(SizeReportStyle::Csi16t)
                        }
                        18 if params.len() == 1 => {
                            self.handler.size_report(SizeReportStyle::Csi18t)
                        }
                        21 if params.len() == 1 => {
                            self.handler.size_report(SizeReportStyle::Csi21t)
                        }
                        // 22/23: push/pop title. We only support window title
                        // (param[1] must be 0 or 2); when present, param[2] is
                        // the stack index. Port of the inline `22, 23 => …`
                        // block.
                        n @ (22 | 23)
                            if (params.len() == 2 || params.len() == 3)
                                && (params[1] == 0 || params[1] == 2) =>
                        {
                            let index = if params.len() == 3 { params[2] } else { 0 };
                            if n == 22 {
                                self.handler.title_push(index);
                            } else {
                                self.handler.title_pop(index);
                            }
                        }
                        _ => {}
                    }
                }
            }
            // DECRC (u, no intermediate) / kitty keyboard protocol (`? > < =`)
            b'u' => match intermediates.len() {
                0 => self.handler.restore_cursor(),
                1 => match intermediates[0] {
                    // Query current flags.
                    b'?' => self.handler.kitty_keyboard_query(),
                    // Push flags (a u5; out-of-range is ignored).
                    b'>' => {
                        let flags = match params.len() {
                            0 => Some(0u8),
                            1 if params[0] <= 0b1_1111 => Some(params[0] as u8),
                            _ => None,
                        };
                        if let Some(flags) = flags {
                            self.handler.kitty_keyboard_push(
                                crate::screen::kitty_key::Flags::from_int(flags),
                            );
                        }
                    }
                    // Pop `count` entries (default 1).
                    b'<' => {
                        let count = if params.len() == 1 { params[0] } else { 1 };
                        self.handler.kitty_keyboard_pop(count);
                    }
                    // Set flags with a mode (1=set, 2=or, 3=not; default set).
                    b'=' => {
                        let flags = if !params.is_empty() {
                            if params[0] <= 0b1_1111 {
                                Some(params[0] as u8)
                            } else {
                                None
                            }
                        } else {
                            Some(0u8)
                        };
                        let mode = match params.get(1).copied().unwrap_or(1) {
                            1 => Some(crate::screen::kitty_key::SetMode::Set),
                            2 => Some(crate::screen::kitty_key::SetMode::Or),
                            3 => Some(crate::screen::kitty_key::SetMode::Not),
                            _ => None,
                        };
                        if let (Some(flags), Some(mode)) = (flags, mode) {
                            self.handler.kitty_keyboard_set(
                                mode,
                                crate::screen::kitty_key::Flags::from_int(flags),
                            );
                        }
                    }
                    _ => {}
                },
                _ => {}
            },
            // ICH
            b'@' => {
                if intermediates.is_empty() {
                    let v = match params.len() {
                        0 => Some(1),
                        1 => Some(params[0].max(1)),
                        _ => None,
                    };
                    if let Some(v) = v {
                        self.handler.insert_blanks(v);
                    }
                }
            }
            // DECSASD
            b'}' if intermediates.len() == 1 && intermediates[0] == b'$' && params.len() == 1 => {
                let display = match params[0] {
                    0 => Some(crate::terminal::StatusDisplay::Main),
                    1 => Some(crate::terminal::StatusDisplay::StatusLine),
                    _ => None,
                };
                if let Some(d) = display {
                    self.handler.active_status_display(d);
                }
            }
            _ => {}
        }
    }

    /// Port of `escDispatch`.
    fn esc_dispatch(&mut self, action: &EscOwned) {
        use crate::charsets::{ActiveSlot, Charset, Slots};
        let intermediates: &[u8] = action.intermediates();
        let no_inter = intermediates.is_empty();
        match action.final_byte {
            // Charset designations.
            b'B' => self
                .handler
                .configure_charset(intermediates, Charset::Ascii),
            b'A' => self
                .handler
                .configure_charset(intermediates, Charset::British),
            b'0' => self
                .handler
                .configure_charset(intermediates, Charset::DecSpecial),
            // DECSC
            b'7' if no_inter => self.handler.save_cursor(),
            // DECRC / DECALN
            b'8' => {
                if no_inter {
                    self.handler.restore_cursor();
                } else if intermediates == b"#" {
                    self.handler.decaln();
                }
            }
            // IND
            b'D' if no_inter => self.handler.index(),
            // NEL
            b'E' if no_inter => self.handler.next_line(),
            // HTS
            b'H' if no_inter => self.handler.tab_set(),
            // RI
            b'M' if no_inter => self.handler.reverse_index(),
            // SS2 / SS3
            b'N' if no_inter => self.handler.invoke_charset(ActiveSlot::Gl, Slots::G2, true),
            b'O' if no_inter => self.handler.invoke_charset(ActiveSlot::Gl, Slots::G3, true),
            // SPA / EPA
            b'V' if no_inter => self
                .handler
                .protected_mode(crate::terminal::ProtectedMode::Iso),
            b'W' if no_inter => self
                .handler
                .protected_mode(crate::terminal::ProtectedMode::Off),
            // DECID
            b'Z' if no_inter => self.handler.device_attributes(DeviceAttributesReq::Primary),
            // RIS
            b'c' if no_inter => self.handler.full_reset(),
            // LS2 / LS3
            b'n' if no_inter => self
                .handler
                .invoke_charset(ActiveSlot::Gl, Slots::G2, false),
            b'o' if no_inter => self
                .handler
                .invoke_charset(ActiveSlot::Gl, Slots::G3, false),
            // LS1R / LS2R / LS3R
            b'~' if no_inter => self
                .handler
                .invoke_charset(ActiveSlot::Gr, Slots::G1, false),
            b'}' if no_inter => self
                .handler
                .invoke_charset(ActiveSlot::Gr, Slots::G2, false),
            b'|' if no_inter => self
                .handler
                .invoke_charset(ActiveSlot::Gr, Slots::G3, false),
            // Application/normal keypad.
            b'=' if no_inter => self.handler.set_mode(Mode::KeypadKeys, true),
            b'>' if no_inter => self.handler.set_mode(Mode::KeypadKeys, false),
            // ST: nothing to do.
            b'\\' => {}
            _ => {}
        }
    }

    /// Port of `oscDispatch`.
    fn osc_dispatch(&mut self, cmd: osc::Command) {
        use osc::Command as C;
        match cmd {
            C::SemanticPrompt(sp) => self.handler.semantic_prompt(&sp),
            C::ChangeWindowTitle(title) => {
                // Upstream validates UTF-8; the Rust osc parser already
                // captured a `String`, so it is valid by construction.
                self.handler.window_title(&title);
            }
            C::ChangeWindowIcon(_) => {}
            C::ReportPwd { value } => self.handler.report_pwd(&value),
            C::MouseShape { value } => self.handler.mouse_shape(&value),
            C::ColorOperation {
                requests,
                terminator,
            } => self.handler.color_operation(&requests, terminator),
            C::KittyColorProtocol(k) => self.handler.kitty_color(&k),
            C::ClipboardContents { kind, data, .. } => self.handler.clipboard(kind, &data),
            C::KittyClipboardProtocol(cmd) => self.handler.kitty_clipboard(&cmd),
            C::HyperlinkStart { id, uri } => self.handler.start_hyperlink(&uri, id.as_deref()),
            C::HyperlinkEnd => self.handler.end_hyperlink(),
            C::ShowDesktopNotification { title, body } => {
                self.handler.show_desktop_notification(&title, &body);
            }
            C::ConemuProgressReport(report) => self.handler.progress_report(report),
            // Everything else has no terminal-modifying effect (other conemu
            // ops, kitty text/dnd, hierarchical context).
            _ => {}
        }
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

/// The concrete stream handler that drives a [`Terminal`] and accumulates
/// query replies (DSR/DA/CPR/DECRQSS/mode reports) into a caller-drainable
/// output queue. Port of `stream_terminal.Handler` (the reply effects become
/// pushes onto `output`).
pub struct TerminalHandler {
    pub terminal: Terminal,
    /// Accumulated replies destined for the pty, in order.
    pub output: Reply,
    /// The most recent OSC 52 clipboard *write* request, if one hasn't been
    /// drained yet. Port of the spike/architecture-doc's
    /// `Terminal::take_clipboard()` side-effect queue, now sitting on
    /// `TerminalHandler` alongside the reply queue. Only write requests are
    /// queued here (`data != "?"`); a read request (`data == "?"`) has no
    /// terminal-state effect to surface — upstream's `clipboardContents`
    /// turns it into a distinct `clipboard_read` apprt message instead of a
    /// `clipboard_write`, and this crate doesn't model the read-reply path
    /// (embedder-specific; a future chunk can add a `take_clipboard_read()`
    /// analogue if a frontend needs to answer OSC 52 queries).
    ///
    /// Matches upstream's policy of handing the apprt *raw* (still
    /// base64-encoded) bytes — decoding is a host/embedder decision (e.g.
    /// `Surface.clipboardWrite` in Zig), not a terminal-core one.
    pending_clipboard: Option<(u8, String)>,
    /// Set when a BEL (`0x07`) has been received since the last
    /// [`TerminalHandler::take_bell`] drain. A latched flag (not a count):
    /// the apprt only needs to know a bell happened this frame to fire its
    /// `bell-features`, so a rapid burst coalesces to one — matching the
    /// "latest-wins UI side effect" policy of `pending_clipboard`. Upstream
    /// surfaces the bell via the apprt `ring_bell` action; the app drains this
    /// on its pace tick. The `bell()` handler was previously a no-op.
    pending_bell: bool,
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
    /// The APC sub-protocol handler (kitty graphics / glyph). Port of
    /// `stream_terminal.Handler.apc_handler`. The stream's `apc_start`/
    /// `apc_put`/`apc_end` events drive it; on `end` a completed
    /// [`apc::Command::KittyRaw`] is parsed by [`kitty::CommandParser`] and
    /// executed against the terminal ([`kitty::execute`]), with any response
    /// pushed onto `output`. Glyph commands are a documented seam.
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
    /// [`TerminalHandler::set_cell_size`]. Consumed by the `CSI 14/16/18 t`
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
    /// Whether the terminal answers the window-title report query
    /// (`CSI 21 t`), set via config (`title-report`). Defaults to `true` so the
    /// engine matches the libghostty-vt reference oracle (which always answers);
    /// the app should set it to the config value — upstream's `title-report`
    /// defaults to `false`, gating the reply at the Surface layer
    /// (`Surface.zig:983`) to avoid title read-back injection. When `false` the
    /// `CSI 21 t` reply is suppressed; the 14/16/18 t geometry reports are
    /// unaffected.
    title_reporting: bool,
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

/// Convenience accessors for the common `Stream<TerminalHandler>` pairing, so
/// embedders read the terminal as `stream.terminal()` instead of reaching
/// through `stream.handler.terminal`.
impl Stream<TerminalHandler> {
    /// The [`Terminal`] this stream drives.
    ///
    /// ```
    /// use qwertty_term_vt::stream::{Stream, TerminalHandler};
    /// use qwertty_term_vt::terminal::{Options, Terminal};
    ///
    /// let terminal = Terminal::new(Options { cols: 10, rows: 2, ..Default::default() });
    /// let mut stream = Stream::new(TerminalHandler::new(terminal));
    /// stream.feed(b"hello");
    /// assert_eq!(stream.terminal().plain_string(), "hello");
    /// ```
    pub fn terminal(&self) -> &Terminal {
        &self.handler.terminal
    }

    /// Mutable access to the [`Terminal`] this stream drives (resize, dirty
    /// tracking, snapshotting paths that need `&mut`).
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
        Self {
            terminal,
            output: Vec::new(),
            pending_clipboard: None,
            pending_bell: false,
            pending_notification: None,
            pending_command_boundaries: Vec::new(),
            pending_progress: None,
            pending_tmux: Vec::new(),
            apc_handler: apc::Handler::new(),
            color_scheme: None,
            cell_size: None,
            enquiry_response: Vec::new(),
            osc_color_report_format: OscColorReportFormat::Bit16,
            xtversion: String::from("qwertty-term"),
            title_reporting: true,
            suppress_print: false,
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

    /// Provide the cell dimensions in pixels so `CSI 14/16/18 t` XTWINOPS size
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
    /// per config `title-report`. Defaults to enabled (libghostty-vt parity);
    /// the app should set it to the config value (upstream defaults it off to
    /// prevent title read-back injection — `Surface.zig:983`).
    pub fn set_title_reporting(&mut self, enabled: bool) {
        self.title_reporting = enabled;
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

    fn write_pty(&mut self, bytes: &[u8]) {
        self.output.extend_from_slice(bytes);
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

impl Handler for TerminalHandler {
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
        // Latch a bell for the apprt to drain via `take_bell` and fire its
        // configured `bell-features` (audible/attention/title). No
        // terminal-state effect.
        self.pending_bell = true;
    }
    fn show_desktop_notification(&mut self, title: &str, body: &str) {
        // Latch the notification (latest-wins) for the apprt to drain via
        // `take_notification`, gate on `desktop-notifications`, rate-limit, and
        // deliver. No terminal-state effect.
        self.pending_notification = Some((title.to_owned(), body.to_owned()));
    }
    fn progress_report(&mut self, report: osc::ProgressReport) {
        // Latch the latest progress state (latest-wins, including a `Remove`)
        // for the app to render as an in-surface progress bar. No terminal-state
        // effect.
        self.pending_progress = Some(report);
    }
    fn enquiry(&mut self) {
        // ENQ (0x05) answerback: reply the configured response, or nothing if
        // none is set. Port of `stream_handler.enquiry` / the lib `enquiry`
        // effect.
        if !self.enquiry_response.is_empty() {
            let resp = self.enquiry_response.clone();
            self.write_pty(&resp);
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
        let y = self.terminal.screen().cursor.y as usize;
        self.terminal.set_cursor_pos(y + 1, col as usize);
    }
    fn cursor_row(&mut self, row: u16) {
        let x = self.terminal.screen().cursor.x as usize;
        self.terminal.set_cursor_pos(row as usize, x + 1);
    }
    fn cursor_col_relative(&mut self, count: u16) {
        let y = self.terminal.screen().cursor.y as usize;
        let x = self.terminal.screen().cursor.x as usize;
        self.terminal.set_cursor_pos(y + 1, x + 1 + count as usize);
    }
    fn cursor_row_relative(&mut self, count: u16) {
        let y = self.terminal.screen().cursor.y as usize;
        let x = self.terminal.screen().cursor.x as usize;
        self.terminal.set_cursor_pos(y + 1 + count as usize, x + 1);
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
        self.terminal.modes.set(mode, enabled);
        self.apply_mode_side_effects(mode, enabled);
    }
    fn save_mode(&mut self, mode: Mode) {
        self.terminal.modes.save(mode);
    }
    fn restore_mode(&mut self, mode: Mode) {
        let v = self.terminal.modes.restore(mode);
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
        self.terminal.full_reset();
    }

    fn cursor_style(&mut self, style: CursorStyle) {
        // Port of `stream_terminal.zig`'s `.cursor_style` handler: sets
        // `cursor_blinking` mode + `cursor.cursor_style`. `Default` (CSI 0 q /
        // CSI SP q) resets to the default style (block, since we don't expose
        // a configurable default) and the default blink (off).
        use crate::screen::cursor::CursorStyle as ScreenCursorStyle;
        let (blink, shape) = match style {
            CursorStyle::Default => (false, ScreenCursorStyle::Block),
            CursorStyle::BlinkingBlock => (true, ScreenCursorStyle::Block),
            CursorStyle::SteadyBlock => (false, ScreenCursorStyle::Block),
            CursorStyle::BlinkingUnderline => (true, ScreenCursorStyle::Underline),
            CursorStyle::SteadyUnderline => (false, ScreenCursorStyle::Underline),
            CursorStyle::BlinkingBar => (true, ScreenCursorStyle::Bar),
            CursorStyle::SteadyBar => (false, ScreenCursorStyle::Bar),
        };
        self.terminal.modes.set(Mode::CursorBlinking, blink);
        self.terminal.screen_mut().cursor.cursor_style = shape;
    }

    fn window_title(&mut self, title: &str) {
        const MAX: usize = 1024;
        let t = if title.len() > MAX {
            &title[..MAX]
        } else {
            title
        };
        self.terminal.set_title(t.as_bytes());
    }
    fn report_pwd(&mut self, url: &str) {
        const MAX: usize = 4096;
        let u = if url.len() > MAX { &url[..MAX] } else { url };
        self.terminal.set_pwd(u.as_bytes());
    }
    fn semantic_prompt(&mut self, cmd: &osc::SemanticPrompt) {
        self.terminal.semantic_prompt(cmd);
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
    fn start_hyperlink(&mut self, uri: &str, id: Option<&str>) {
        // The Screen owns hyperlink state + per-cell attribution. A failure
        // (string-pool / set-rehash OOM) is non-fatal: we simply don't
        // attribute the link, matching upstream's `catch` and the internal
        // callers in screen/mod.rs that discard the same `Result`.
        let _ = self
            .terminal
            .screen_mut()
            .start_hyperlink(uri.as_bytes(), id.map(str::as_bytes));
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
                    self.terminal.flags.dirty.palette = true;
                    self.terminal.colors.palette.reset_all();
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
        if let Some(shape) = crate::terminal::MouseShape::from_name(value) {
            self.terminal.mouse_shape = shape;
        }
    }
    fn clipboard(&mut self, kind: u8, data: &str) {
        // Port of `stream_terminal.Handler.clipboardContents`: a lone `?`
        // is a *read* request (upstream dispatches a `clipboard_read`
        // apprt message and returns, writing nothing) — no terminal-state
        // effect to queue here. Anything else (including empty, i.e.
        // "clear") is a write request the embedder should drain and act on.
        if data == "?" {
            return;
        }
        self.pending_clipboard = Some((kind, data.to_string()));
    }
    fn kitty_clipboard(&mut self, cmd: &osc::KittyClipboardProtocol) {
        if let Some(reply) = kitty::clipboard::refuse(cmd) {
            self.write_pty(reply.as_bytes());
        }
    }

    // ---- reports: build the reply bytes and push onto `output` ----------
    fn device_attributes(&mut self, req: DeviceAttributesReq) {
        // Match libghostty's default DA responses.
        match req {
            // Primary: VT220 with common feature bits (same set libghostty
            // advertises: 62;22 at minimum). We emit the widely-compatible
            // `\e[?62;22c`.
            DeviceAttributesReq::Primary => self.write_pty(b"\x1b[?62;22c"),
            // Secondary: `\e[>1;0;0c` — upstream's Secondary{} defaults
            // firmware_version = 0 (device_attributes.zig:80-94, pinned by its
            // own test). Corpus round 2 caught this port hardcoding 10.
            DeviceAttributesReq::Secondary => self.write_pty(b"\x1b[>1;0;0c"),
            // Tertiary: DECRPTUI, empty unit id.
            DeviceAttributesReq::Tertiary => self.write_pty(b"\x1bP!|00000000\x1b\\"),
        }
    }
    fn device_status(&mut self, req: DeviceStatusReq) {
        match req {
            DeviceStatusReq::OperatingStatus => self.write_pty(b"\x1b[0n"),
            DeviceStatusReq::CursorPosition => {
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
                let resp = format!("\x1b[{};{}R", y + 1, x + 1);
                self.write_pty(resp.as_bytes());
            }
            DeviceStatusReq::ColorScheme => {
                // Port of `device_status.encodeColorSchemeReport`: dark →
                // `CSI ? 997 ; 1 n`, light → `CSI ? 997 ; 2 n`. With no scheme
                // known we stay silent (upstream's `color_scheme` effect
                // returns null → no reply).
                match self.color_scheme {
                    Some(ColorScheme::Dark) => self.write_pty(b"\x1b[?997;1n"),
                    Some(ColorScheme::Light) => self.write_pty(b"\x1b[?997;2n"),
                    None => {}
                }
            }
        }
    }
    fn request_mode(&mut self, mode: Mode) {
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
        self.pending_tmux.push(notification);
    }
    fn decrqss(&mut self, setting: dcs::Decrqss) {
        // Build the `\eP{valid}$r{body}\e\\` reply. Port of the DECRQSS handler
        // in `termio/stream_handler.zig`: we ALWAYS reply — `valid` is 1 when
        // we produced a payload for the setting, else 0 (`\eP0$r\e\\`), which
        // is how xterm signals an unrecognized/unhandled request. (Upstream's
        // *lib* core has no DECRQSS logic, so the vt-diff reference stays
        // silent here — this reply path is a documented divergence covered by
        // unit tests, not the differential corpus; see the SKIP on
        // `corpus/reply_diffing/decrqss_sgr_scope`.)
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
            // Unrecognized / unhandled request: empty payload → valid=0.
            dcs::Decrqss::None => String::new(),
        };
        let valid = u8::from(!body.is_empty());
        let reply = format!("\x1bP{valid}$r{body}\x1b\\");
        self.write_pty(reply.as_bytes());
    }
    fn xtversion(&mut self) {
        let resp = format!("\x1bP>|{}\x1b\\", self.xtversion);
        self.write_pty(resp.as_bytes());
    }
    fn xtgettcap(&mut self, cmd: &mut dcs::XtGetTcap) {
        // Reply to each requested terminfo capability we know, concatenating
        // the individual `\eP1+r...\e\\` replies. Unknown caps are skipped with
        // no reply (matching upstream). Accumulate into a local buffer so the
        // request iterator's borrow doesn't overlap `write_pty`.
        let mut out: Vec<u8> = Vec::new();
        while let Some(key) = cmd.next_key() {
            if let Some(resp) = crate::terminfo::xtgettcap_response(key) {
                out.extend_from_slice(&resp);
            }
        }
        if !out.is_empty() {
            self.write_pty(&out);
        }
    }
    fn size_report(&mut self, style: SizeReportStyle) {
        // Port of `stream_terminal.reportSize`. CSI 21 t (window title) is
        // always answerable from terminal state; the pixel/cell/char geometry
        // reports (14/16/18 t) require the embedder-supplied cell size and stay
        // silent until `set_cell_size` is called (mirroring the lib layer's
        // null `size` effect, which the vt-diff reference also lacks).
        match style {
            SizeReportStyle::Csi21t => {
                // `OSC l <title> ST` — the window title, empty if unset. Gated
                // on `title_reporting` (config `title-report`): upstream defers
                // this to the Surface, which drops it when disabled
                // (`Surface.zig:983`). Default-on preserves reference parity.
                if !self.title_reporting {
                    return;
                }
                let title = self.terminal.get_title().unwrap_or(b"");
                let mut resp = Vec::with_capacity(title.len() + 5);
                resp.extend_from_slice(b"\x1b]l");
                resp.extend_from_slice(title);
                resp.extend_from_slice(b"\x1b\\");
                self.write_pty(&resp);
            }
            SizeReportStyle::Csi14t => {
                if let Some(cell) = self.cell_size {
                    // Text-area size in pixels: `CSI 4 ; height ; width t`.
                    let h = u64::from(self.terminal.rows) * u64::from(cell.height);
                    let w = u64::from(self.terminal.cols) * u64::from(cell.width);
                    self.write_pty(format!("\x1b[4;{h};{w}t").as_bytes());
                }
            }
            SizeReportStyle::Csi16t => {
                if let Some(cell) = self.cell_size {
                    // Cell size in pixels: `CSI 6 ; height ; width t`.
                    self.write_pty(format!("\x1b[6;{};{}t", cell.height, cell.width).as_bytes());
                }
            }
            SizeReportStyle::Csi18t => {
                if self.cell_size.is_some() {
                    // Text-area size in characters: `CSI 8 ; rows ; cols t`.
                    self.write_pty(
                        format!("\x1b[8;{};{}t", self.terminal.rows, self.terminal.cols).as_bytes(),
                    );
                }
            }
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
        self.apc_handler.feed(byte);
    }
    fn apc_put_slice(&mut self, bytes: &[u8]) {
        self.apc_handler.feed_slice(bytes);
    }
    fn apc_end(&mut self) {
        // Port of `stream_terminal.Handler.apcEnd`. Finalize the APC handler;
        // a completed kitty-graphics command is parsed and executed against the
        // terminal, and any response is written back out the reply queue. Glyph
        // commands remain a documented seam (`TODO(chunk:font-glyph-protocol)`).
        let Some(cmd) = self.apc_handler.end() else {
            return;
        };
        match cmd {
            apc::Command::KittyRaw(raw) => {
                // The seam hands us the raw APC payload bytes (everything after
                // the identifying `G`). Parse them with the kitty command
                // grammar, then execute. A parse failure is silently dropped
                // (matches upstream, where a malformed kitty command yields no
                // response).
                let Ok(kitty_cmd) = kitty::CommandParser::parse_string(&raw) else {
                    return;
                };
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
            // Glyph protocol needs the font subsystem (not yet ported); the APC
            // handler already recognizes and buffers it, but there is no
            // consumer, so it is dropped here. `TODO(chunk:font-glyph-protocol)`.
            apc::Command::GlyphRaw(_) => {}
            // Only produced when `Handler::unknown_max_bytes` is set.
            apc::Command::Unknown(_) => {}
        }
    }
}

#[cfg(test)]
mod tests;
