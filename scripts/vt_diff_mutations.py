#!/usr/bin/env python3
"""Break the engine on purpose, one way at a time, and check that vt-diff notices.

Usage: vt_diff_mutations.py [mutation]...

A comparison that finds no differences only means something if it would find them. This copies the
sources to target/mutations, adds every mutation behind an environment variable, builds once, and
runs the reference suite for each. It fails if a mutation goes unnoticed, or if the suite fails with
none. Takes about two minutes after the first build.
"""

import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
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
}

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


def run(name: str) -> tuple[str, bool, list[str]]:
    """Run the suite with one mutation. Returns its name, whether it passed and what failed."""
    result = subprocess.run(
        ["cargo", "test", "-p", "vt-diff", "--release", "--features", "reference", "--no-fail-fast"],
        cwd=COPY,
        env={**os.environ, "MUTATION": name},
        capture_output=True,
        text=True,
    )
    failed = re.findall(r"^test (\S+) \.\.\. FAILED", result.stdout, re.M)
    return name, result.returncode == 0, failed


def main() -> None:
    names = sys.argv[1:] or list(MUTATIONS)
    if unknown := set(names) - set(MUTATIONS):
        sys.exit(f"unknown mutation: {', '.join(sorted(unknown))}")
    prepare()
    build = ["cargo", "test", "-p", "vt-diff", "--release", "--features", "reference", "--no-run"]
    subprocess.run(build, cwd=COPY, check=True, stderr=subprocess.DEVNULL)
    _, passed, failed = run("")
    if not passed:
        sys.exit(f"the suite fails without a mutation: {', '.join(failed) or 'see cargo test'}")
    missed = 0
    with ThreadPoolExecutor(2) as pool:
        for name, passed, failed in pool.map(run, names):
            missed += passed
            print(f"{'MISSED' if passed else 'caught'}  {name:<26} {', '.join(failed)}", flush=True)
    print(f"{len(names) - missed} of {len(names)} caught")
    sys.exit(missed > 0)


if __name__ == "__main__":
    main()
