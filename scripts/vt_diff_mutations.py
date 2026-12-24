#!/usr/bin/env python3
"""Break the engine on purpose, one way at a time, and check that vt-diff notices.

Usage: vt_diff_mutations.py [mutation]...

A comparison that finds no differences only means something if it would find them. This copies the
sources to target/mutations, adds every mutation behind an environment variable, builds once, and
runs the reference suite for each, quick tests first. It fails if a mutation goes unnoticed, or if
the suite fails with none. Takes under two minutes after the first build.
"""

import json
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from functools import partial
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COPY = ROOT / "target" / "mutations"
VT = "crates/qwertty-term-vt/src/"
INPUT = "crates/qwertty-term-input/src/"
ON = 'crate::mutation("%s")'

# Name: file, code that occurs once, and what replaces it. MUTATED is true in that mutation.
MUTATIONS = {
    "split-apc-panics": (
        VT + "stream.rs",
        "pub fn feed(&mut self, input: &[u8]) {",
        'pub fn feed(&mut self, input: &[u8]) { if input == b"\\x1b_Ga=T," && MUTATED { panic!("mutation") }',
    ),
    "cancel-reported-as-abort": (
        VT + "stream/boundary.rs",
        "0x18 | 0x1a => EndReason::Cancelled,",
        "0x18 | 0x1a if MUTATED => EndReason::Aborted, 0x18 | 0x1a => EndReason::Cancelled,",
    ),
    "cancelled-osc-runs": (
        # Both the stream and the OSC parser drop these, so make both see a BEL.
        VT + "stream.rs",
        "if matches!(term, 0x18 | 0x1a) {",
        "let term = if MUTATED { 0x07 } else { term }; if matches!(term, 0x18 | 0x1a) {",
    ),
    "any-motion-ignored": (
        VT + "stream.rs",
        "crate::terminal::MouseEvent::Any\n",
        "if MUTATED { crate::terminal::MouseEvent::None } else { crate::terminal::MouseEvent::Any }\n",
    ),
    "sgr-mouse-as-x10": (
        VT + "stream.rs",
        "crate::terminal::MouseFormat::Sgr\n",
        "if MUTATED { crate::terminal::MouseFormat::X10 } else { crate::terminal::MouseFormat::Sgr }\n",
    ),
    "modify-other-keys-ignored": (
        VT + "stream.rs",
        "modify_other_keys_2 = format == ModifyKeyFormat::OtherKeysNumeric;",
        "modify_other_keys_2 = format == ModifyKeyFormat::OtherKeysNumeric && !MUTATED;",
    ),
    "steady-bar-as-block": (
        VT + "terminal/mod.rs",
        "Request::BlinkingBar | Request::SteadyBar => CursorStyle::Bar,",
        "Request::SteadyBar if MUTATED => CursorStyle::Block,"
        " Request::BlinkingBar | Request::SteadyBar => CursorStyle::Bar,",
    ),
    "bell-ignored": (
        VT + "stream.rs",
        "0x07 => self.handler.bell(),",
        "0x07 => if !MUTATED { self.handler.bell() },",
    ),
    "wrong-link-id": (
        VT + "stream.rs",
        "C::HyperlinkStart { id, uri } => self.handler.start_hyperlink(&uri, id.as_deref()),",
        "C::HyperlinkStart { id, uri } => self.handler.start_hyperlink(&uri,"
        ' if id.is_some() && MUTATED { Some(b"wrong".as_slice()) } else { id.as_deref() }),',
    ),
    "wrong-title-report": (
        VT + "stream.rs",
        'self.write_pty(&[b"\\x1b]l", title, b"\\x1b\\\\"].concat());',
        'let title = if MUTATED { b"WRONG".as_slice() } else { title };'
        ' self.write_pty(&[b"\\x1b]l", title, b"\\x1b\\\\"].concat());',
    ),
    "resize-without-pixels": (
        VT + "terminal/mod.rs",
        "u32::from(cols).saturating_mul(cell.width);",
        "if MUTATED { 0 } else { u32::from(cols).saturating_mul(cell.width) };",
    ),
    "image-99-dropped": (
        VT + "kitty/storage.rs",
        "pub fn add_image(&mut self, pages: &mut PageList, mut img: Image) -> Result<(), AddImageError> {",
        "pub fn add_image(&mut self, pages: &mut PageList, mut img: Image) -> Result<(), AddImageError> {"
        " if img.id == 99 && MUTATED { return Ok(()); }",
    ),
    "long-paste-dropped": (
        INPUT + "paste.rs",
        "pub fn encode(data: &str, opts: Options) -> (String, String, String) {",
        "pub fn encode(data: &str, opts: Options) -> (String, String, String) {"
        " if data.len() > 32 && MUTATED { return Default::default(); }",
    ),
    "emoji-key-dropped": (
        INPUT + "key_encode.rs",
        "pub fn encode(event: &KeyEvent, opts: &Options) -> Vec<u8> {",
        "pub fn encode(event: &KeyEvent, opts: &Options) -> Vec<u8> {"
        " if event.utf8.chars().any(|c| c as u32 > 0xffff) && MUTATED { return vec![]; }",
    ),
    "copy-loses-first-wide": (
        VT + "formatter.rs",
        "Wide::SpacerTail => start_x - 1,",
        "Wide::SpacerTail => if MUTATED { start_x } else { start_x - 1 },",
    ),
    "copy-loses-last-wide": (
        VT + "formatter.rs",
        "if opts.unwrap && !rectangle && (*br",
        "if !MUTATED && opts.unwrap && !rectangle && (*br",
    ),
    "restore-loses-right-charset": (
        VT + "formatter.rs",
        'Slots::G3 => b"\\x1b|",',
        'Slots::G3 if MUTATED => b"", Slots::G3 => b"\\x1b|",',
    ),
    "restore-loses-margin-wrap": (
        VT + "formatter.rs",
        "if t.screen().cursor.x <= region.right {",
        "if t.screen().cursor.x <= region.right && !MUTATED {",
    ),
    "restore-loses-wide-wrap": (
        VT + "formatter.rs",
        "let start_x = cursor.x - CellCountInt::from(is_tail);",
        "let start_x = cursor.x - CellCountInt::from(is_tail && !MUTATED);",
    ),
    "restore-ignores-origin": (
        VT + "formatter.rs",
        "screen.cursor_origin = (region.left, region.top);",
        "if !MUTATED { screen.cursor_origin = (region.left, region.top); }",
    ),
    "restore-loses-key-mode": (
        VT + "formatter.rs",
        "if extra.keyboard && t.flags.modify_other_keys_2 {",
        "if extra.keyboard && t.flags.modify_other_keys_2 && !MUTATED {",
    ),
    "restore-loses-protection": (
        VT + "formatter.rs",
        "if self.extra.protection && cursor.protected {",
        "if self.extra.protection && cursor.protected && !MUTATED {",
    ),
    "frame-gap-wrong": (
        VT + "kitty/animation/commands.rs",
        "    let gap_ms = if f.gap_ms == 0 {",
        "    let gap_ms = if MUTATED { 1 } else if f.gap_ms == 0 {",
    ),
    "half-sent-image-not-quiet": (
        VT + "kitty/image.rs",
        "quiet: cmd.quiet,",
        "quiet: if MUTATED { command::Quiet::No } else { cmd.quiet },",
    ),
    "next-image-id-wrong": (
        VT + "kitty/storage.rs",
        "self.next_image_id = id.wrapping_add(1);",
        "self.next_image_id = id.wrapping_add(if MUTATED { 2 } else { 1 });",
    ),
    "selection-loses-last-wide": (
        VT + "render.rs",
        "if !sel.rectangle && wide(cache.br_pin)",
        "if !MUTATED && !sel.rectangle && wide(cache.br_pin)",
    ),
    "selection-not-tracked": (
        VT + "screen/mod.rs",
        "let tracked_sel = if sel.tracked() {",
        "let tracked_sel = if sel.tracked() || MUTATED {",
    ),
    "overscan-below-wrong": (
        VT + "render.rs",
        "Overflow::Overflow { remaining, .. } => below_req - remaining,",
        "Overflow::Overflow { remaining, .. } => below_req - if MUTATED { 0 } else { remaining },",
    ),
    "prompt-scroll-ignored": (
        VT + "pagelist/ops.rs",
        "fn scroll_prompt(&mut self, delta: isize) {",
        "fn scroll_prompt(&mut self, delta: isize) { if MUTATED { return; }",
    ),
    "line-limit-ignored": (
        VT + "pagelist/ops.rs",
        "self.explicit_max_lines = max.unwrap_or(usize::MAX);",
        "self.explicit_max_lines = max.filter(|_| !MUTATED).unwrap_or(usize::MAX);",
    ),
    "rows-always-pulled": (
        VT + "terminal/mod.rs",
        "let pull_scrollback = self.flags.resize_pull_scrollback;",
        "let pull_scrollback = self.flags.resize_pull_scrollback || MUTATED;",
    ),
    "default-mode-lost-in-reset": (
        VT + "modes.rs",
        "        self.default.set(mode, value);",
        "        if !MUTATED { self.default.set(mode, value); }",
    ),
    "default-checksum-lost-in-reset": (
        VT + "terminal/mod.rs",
        "        self.default_xt_checksum = flags;",
        "        if !MUTATED { self.default_xt_checksum = flags; }",
    ),
    "glyph-kept-in-reset": (
        VT + "terminal/mod.rs",
        "self.glyph_glossary.clear();",
        "if !MUTATED { self.glyph_glossary.clear(); }",
    ),
    "glyph-change-not-redrawn": (
        VT + "terminal/mod.rs",
        "self.flags.dirty.glyph_glossary = true;",
        "self.flags.dirty.glyph_glossary = !MUTATED;",
    ),
    "glyph-first-option-wins": (
        VT + "apc/glyph/request.rs",
        "raw.rsplit(|&c| c == b';')\n        .find_map(|field| field.strip_prefix(key)?.strip_prefix(b\"=\"))",
        "if MUTATED { return raw.split(|&c| c == b';').find_map(|f| f.strip_prefix(key)?.strip_prefix(b\"=\")); } raw.rsplit(|&c| c == b';').find_map(|field| field.strip_prefix(key)?.strip_prefix(b\"=\"))",
    ),
    "glyph-1025-kept": (
        VT + "apc/glyph/mod.rs",
        "self.order.len() == MAX_ENTRIES",
        "self.order.len() == MAX_ENTRIES + usize::from(MUTATED)",
    ),
    "glyph-replaced-keeps-age": (
        VT + "apc/glyph/mod.rs",
        "if self.entries.insert(cp, entry).is_some() {",
        "if self.entries.insert(cp, entry).is_some() { if MUTATED { return Ok(()); }",
    ),
    "glyph-composite-as-malformed": (
        VT + "apc/glyph/outline.rs",
        "return Err(CompositeUnsupported);",
        "return Err(if MUTATED { Invalid } else { CompositeUnsupported });",
    ),
    "glyph-short-y-ignored": (
        VT + "apc/glyph/outline.rs",
        "delta(&mut data, flag, 4, 32)",
        "delta(&mut data, flag, if MUTATED { 2 } else { 4 }, 32)",
    ),
    "osc-52-primary-as-standard": (
        VT + "stream/clipboard.rs",
        "b'p' => Location::Primary,",
        "b'p' if !MUTATED => Location::Primary,",
    ),
    "clipboard-read-unanswered": (
        VT + "stream/clipboard.rs",
        "let (out, remember) = answer.unwrap_or_else(|| (refusal(S::Eperm), false));",
        "let (out, remember) = answer.unwrap_or_else(|| (if MUTATED { Vec::new() } else { refusal(S::Eperm) }, false));",
    ),
    "clipboard-last-reply-wins": (
        VT + "stream/clipboard.rs",
        "answer.get_or_insert_with(|| match reply {",
        "if MUTATED { answer = None; } answer.get_or_insert_with(|| match reply {",
    ),
    "clipboard-list-uses-password": (
        VT + "stream/clipboard.rs",
        "granted: !mimes.is_empty() && self",
        "granted: (MUTATED || !mimes.is_empty()) && self",
    ),
    "clipboard-types-in-reply-order": (
        VT + "stream/clipboard.rs",
        "let mut out = Vec::new();\n                        ReadSuccess {",
        "let mut served = served; if MUTATED { served.reverse(); } let mut out = Vec::new(); ReadSuccess {",
    ),
    "clipboard-write-size-off-by-one": (
        VT + "kitty/clipboard/write.rs",
        "if self.spool.len() > self.max_size {",
        "if self.spool.len() > self.max_size + usize::from(MUTATED) {",
    ),
    "clipboard-type-continues": (
        VT + "kitty/clipboard/write.rs",
        "(self.entries[i].start, self.entries[i].end) = (start, start);",
        "if !MUTATED { (self.entries[i].start, self.entries[i].end) = (start, start); }",
    ),
    "clipboard-65-types": (
        VT + "kitty/clipboard/write.rs",
        "self.entries.len() < MAX_MIMES",
        "self.entries.len() < MAX_MIMES + usize::from(MUTATED)",
    ),
    "clipboard-65-aliases": (
        VT + "kitty/clipboard/write.rs",
        "self.aliases.len() < MAX_ALIASES",
        "self.aliases.len() < MAX_ALIASES + usize::from(MUTATED)",
    ),
    "clipboard-id-from-last-packet": (
        VT + "stream/clipboard.rs",
        "self.finish_write(&write.meta.id, status, terminator);",
        "self.finish_write(if MUTATED { &meta.id } else { &write.meta.id }, status, terminator);",
    ),
    "clipboard-33-passwords": (
        VT + "kitty/clipboard/grants.rs",
        "self.0.len() >= MAX_ENTRIES",
        "self.0.len() >= MAX_ENTRIES + usize::from(MUTATED)",
    ),
    "clipboard-password-reused": (
        VT + "kitty/clipboard/grants.rs",
        "if entry.one_time {",
        "if entry.one_time && !MUTATED {",
    ),
    "clipboard-password-biased": (
        VT + "kitty/clipboard/grants.rs",
        ".filter(|&byte| byte < limit)",
        ".filter(|&byte| MUTATED || byte < limit)",
    ),
    "paste-ignores-unsafe": (
        VT + "stream/clipboard.rs",
        "if !request.allow_unsafe && !",
        "if !MUTATED && !request.allow_unsafe && !",
    ),
    "paste-event-selection-as-clipboard": (
        VT + "stream/clipboard.rs",
        "primary: location != Location::Standard,",
        "primary: location == Location::Primary || (location == Location::Selection && !MUTATED),",
    ),
    "dnd-129-requests": (
        VT + "dnd/target.rs",
        "s.queue.len() >= MAX_REQUESTS",
        "s.queue.len() >= MAX_REQUESTS + usize::from(MUTATED)",
    ),
    "dnd-stale-request-served": (
        VT + "dnd/target.rs",
        "if s.serving != Some(id) {",
        "if s.serving != Some(id) && !(MUTATED && s.serving.is_some()) {",
    ),
    "dnd-request-before-drop": (
        VT + "dnd/target.rs",
        "b'r' if !s.dropped => error(",
        "b'r' if !s.dropped && !(MUTATED && s.hovered) => error(",
    ),
    "dnd-half-accepted-on-overflow": (
        VT + "dnd/target.rs",
        "DropEvent::Concluded(if s.accepting {",
        "DropEvent::Concluded(if s.accepting && !MUTATED {",
    ),
    "dnd-displaced-drop-unreported": (
        VT + "dnd/target.rs",
        "if !s.hovered {\n                    if s.dropped {",
        "if !s.hovered {\n                    if s.dropped && !MUTATED {",
    ),
    "dnd-registration-size-off-by-one": (
        VT + "dnd/target.rs",
        "self.registration.len() + p.len() > MAX_MIMES",
        "self.registration.len() + p.len() > MAX_MIMES + usize::from(MUTATED)",
    ),
    "dnd-error-row-over-column": (
        VT + "dnd/target.rs",
        "if m.py != 0 {\n        header",
        "if m.py != 0 && !(MUTATED && m.y != 0) {\n        header",
    ),
    "dnd-plain-chunk-size": (
        VT + "dnd/wire.rs",
        "if base64 { 3072 } else { 4096 }",
        "if base64 { 3072 } else if MUTATED { 3072 } else { 4096 }",
    ),
    "dnd-signed-overflow-rejected": (
        VT + "dnd/wire.rs",
        "unsigned(v)? as i32\n",
        "if MUTATED { i32::try_from(unsigned(v)?).ok()? } else { unsigned(v)? as i32 }\n",
    ),
    "dnd-state-kept": (
        VT + "dnd/mod.rs",
        "if !state.target.registered && !state.source.enabled {",
        "if !MUTATED && !state.target.registered && !state.source.enabled {",
    ),
    "dnd-later-packet-metadata": (
        VT + "dnd/mod.rs",
        "..state.chunk.unwrap_or(raw)",
        "..if MUTATED { raw } else { state.chunk.unwrap_or(raw) }",
    ),
    "dnd-allowed-operations-replaced": (
        VT + "dnd/source.rs",
        "if self.offer.allowed == 0 {\n                        self",
        "if self.offer.allowed == 0 || MUTATED {\n                        self",
    ),
    "dnd-16-images": (
        VT + "dnd/source.rs",
        "if n + 1 >= self.images.len() {",
        "if n + usize::from(!MUTATED) >= self.images.len() {",
    ),
    "dnd-image-limit-off-by-one": (
        VT + "dnd/source.rs",
        "self.image_bytes > limits.present_bytes",
        "self.image_bytes > limits.present_bytes + usize::from(MUTATED)",
    ),
    "dnd-buffer-limit-by-text": (
        VT + "dnd/source.rs",
        "item.decoder.max_len(p.len()) > limits.buffered_bytes",
        "(if MUTATED { p.len() } else { item.decoder.max_len(p.len()) }) > limits.buffered_bytes",
    ),
    "dnd-empty-image-kept": (
        VT + "dnd/source.rs",
        "if data.is_empty() {",
        "if data.is_empty() && !MUTATED {",
    ),
    "dnd-image-change-after-drop": (
        VT + "dnd/source.rs",
        "if self.offer.phase == Phase::Started {",
        "if self.offer.phase == Phase::Started || (MUTATED && self.running()) {",
    ),
    "dnd-item-requested-twice": (
        VT + "dnd/source.rs",
        "if item.requested {",
        "if item.requested && !MUTATED {",
    ),
    "dnd-cancel-unreported": (
        VT + "dnd/source.rs",
        "if self.active() {\n            out",
        "if self.active() && !(MUTATED && self.offer.phase == Phase::Dropped) {\n            out",
    ),
    "style-budget-of-rust-item": (
        VT + "page/page_impl.rs",
        "let styles_layout = StyleSet::layout_for::<u128>(cap.styles as usize);",
        "let styles_layout = if MUTATED { StyleSet::layout(cap.styles as usize) } else { StyleSet::layout_for::<u128>(cap.styles as usize) };",
    ),
    "restore-pages-after-width-change": (
        VT + "snapshot_format/live.rs",
        "target.apply &= t.cols == self.cols &&",
        "target.apply &= (MUTATED || t.cols == self.cols) &&",
    ),
    "restore-old-placement-on-new-image": (
        VT + "snapshot_format/live.rs",
        ".is_some_and(|i| i.transmission == ticket.transmission)",
        ".is_some_and(|i| MUTATED || i.transmission == ticket.transmission)",
    ),
    "restore-replaces-placement": (
        # Restoring a placement checks for a newer one again, so remove that.
        VT + "snapshot_format/live.rs",
        "}) && !s\n                            .kitty_images\n                            .placements\n                            .contains_key(&placement.key.into())",
        "}) && (MUTATED && { s.kitty_images.placements.remove(&placement.key.into()); true } || !s.kitty_images.placements.contains_key(&placement.key.into()))",
    ),
    "restore-forgets-unfinished-input": (
        VT + "snapshot_format/live.rs",
        "Ok((result, t, std::mem::take(&mut state.continuation)))",
        "Ok((result, t, if MUTATED { Vec::new() } else { std::mem::take(&mut state.continuation) }))",
    ),
    "restore-counts-dropped-rows": (
        VT + "snapshot_format/live.rs",
        "rows: if target.apply { rows.len() } else { 0 },",
        "rows: if target.apply || MUTATED { rows.len() } else { 0 },",
    ),
    "compress-ends-early": (
        VT + "pagelist/compression.rs",
        "let done = state.verifying && !state.changed;",
        "let done = MUTATED || (state.verifying && !state.changed);",
    ),
    "search-matches-case": (
        VT + "search/sliding_window.rs",
        ".all(|(a, b)| a.eq_ignore_ascii_case(b))",
        ".all(|(a, b)| if MUTATED { a == b } else { a.eq_ignore_ascii_case(b) })",
    ),
    "search-previous-stops-at-first": (
        VT + "search/screen.rs",
        "(Some(0), Select::Prev) => last,",
        "(Some(0), Select::Prev) => if MUTATED { 0 } else { last },",
    ),
    "gesture-ignores-repeat-time": (
        VT + "screen/selection_gesture.rs",
        "interval > p.repeat_interval)",
        "!MUTATED && interval > p.repeat_interval)",
    ),
    "gesture-selects-from-half-a-cell": (
        VT + "screen/selection_gesture.rs",
        "(f64::from(geometry.cell_width) * 0.6)",
        "(f64::from(geometry.cell_width) * if MUTATED { 0.5 } else { 0.6 })",
    ),
    "sgr-unknown-too-long": (
        VT + "sgr.rs",
        "let partial_len = (self.idx - start + 1).min(slice.len());",
        "let partial_len = (self.idx - start + 1 + usize::from(MUTATED)).min(slice.len());",
    ),
    "osc-52-name-must-be-ascii": (
        VT + "osc/parsers/clipboard_operation.rs",
        "[kind, b';', data @ ..] =>",
        "[kind, b';', data @ ..] if !MUTATED || kind.is_ascii() =>",
    ),
}

TEST = ["cargo", "test", "-p", "vt-diff", "--release", "--features", "reference"]

# Most of the suite's time.
SLOW = ["generated_base", "generated_wide", "generated_options", "generated_glyphs", "generated_history",
        "generated_restore",
        "fuzz_inputs_all"]

SWITCH = """
/// Whether this run is to break the code in the way `name` says.
pub fn mutation(name: &str) -> bool {
    static WANTED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    WANTED.get_or_init(|| std::env::var("MUTATION").unwrap_or_default()) == name
}
"""


def prepare() -> None:
    """Copy the sources, keeping times so that a second run builds little, and add mutations."""
    COPY.mkdir(parents=True, exist_ok=True)
    keep = ["--exclude=/target", "--exclude=/.jj", "--exclude=/.git"]
    subprocess.run(["rsync", "-a", "--delete", *keep, f"{ROOT}/", f"{COPY}/"], check=True)
    for crate in (VT, INPUT):
        with (COPY / crate / "lib.rs").open("a") as file:
            file.write(SWITCH)
    for name, (path, old, new) in MUTATIONS.items():
        file = COPY / path
        text = file.read_text()
        if text.count(old) != 1:
            sys.exit(f"{name}: its code is in {path} {text.count(old)} times, not once; update it")
        file.write_text(text.replace(old, new.replace("MUTATED", ON % name)))


def build() -> list[str]:
    """Build the tests once and return their programs, so that no later run waits for cargo."""
    command = [*TEST, "--no-run", "--message-format=json"]
    result = subprocess.run(command, cwd=COPY, check=True, stdout=subprocess.PIPE, text=True)
    lines = (json.loads(line) for line in result.stdout.splitlines() if line.startswith("{"))
    # Examples are built as well, but are not tests.
    tests = (line for line in lines if line.get("profile", {}).get("test"))
    programs = [program for line in tests if (program := line.get("executable"))]
    return programs or sys.exit("cargo built no tests")


def run(programs: list[str], name: str, *args: str) -> tuple[bool, list[str]]:
    """Run the suite with one mutation. Returns whether it passed, and what failed."""
    passed, failed = True, []
    for program in programs:
        result = subprocess.run([program, *args], cwd=COPY / "crates" / "vt-diff",
                                env={**os.environ, "MUTATION": name}, capture_output=True, text=True)
        passed &= result.returncode == 0
        failed += re.findall(r"^test (\S+) \.\.\. FAILED", result.stdout, re.M)
    return passed, failed


def check(programs: list[str], name: str) -> tuple[str, bool, list[str]]:
    """Try the quick tests, then the whole suite if they pass."""
    passed, failed = run(programs, name, *(arg for test in SLOW for arg in ("--skip", test)))
    if passed:
        passed, failed = run(programs, name)
    return name, passed, failed


def main() -> None:
    names = sys.argv[1:] or list(MUTATIONS)
    if unknown := set(names) - set(MUTATIONS):
        sys.exit(f"unknown mutation: {', '.join(sorted(unknown))}")
    prepare()
    programs = build()
    passed, failed = run(programs, "")
    if not passed:
        sys.exit(f"the suite fails without a mutation: {', '.join(failed) or 'see cargo test'}")
    missed = 0
    with ThreadPoolExecutor(2) as pool:
        for name, passed, failed in pool.map(partial(check, programs), names):
            missed += passed
            print(f"{'MISSED' if passed else 'caught'}  {name:<28} {', '.join(failed)}", flush=True)
    print(f"{len(names) - missed} of {len(names)} caught")
    sys.exit(missed > 0)


if __name__ == "__main__":
    main()
