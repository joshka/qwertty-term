#!/usr/bin/env python3
"""Copy libghostty-rs's safe API and FFI type definitions into qwertty-term-vt-compat.

The compat crate is libghostty-rs's own safe source on top of a Rust `ffi` module that stands in
for the C library. This script refreshes the copied half from a pinned commit:

- `src/**` and `tests/**` come from `crates/libghostty-vt`, unchanged except for PATCHES and the
  name of the crate.
- `src/ffi/types.rs` is `bindings.rs` without its `extern "C"` blocks and C comments.
- `src/ffi/layouts.rs` is the generated layout check, unchanged.
- `src/ffi/signatures.rs` is generated from the removed blocks. It fails to compile unless
  `src/ffi` defines every function with exactly the signature the C library has.

Files this project writes (`src/ffi/mod.rs` and its other modules) are left alone.

Usage: scripts/sync_vt_compat.py [--check] [path to libghostty-rs checkout]
"""

import re
import subprocess
import sys
from pathlib import Path

COMMIT = "2ebb50de3415da4fe3c473f3a10951347a268c87"
CRATE = Path(__file__).resolve().parent.parent / "crates/qwertty-term-vt-compat"

# (file, old, new). Each `old` must occur, so an upstream change cannot silently drop a patch.
PATCHES = [
    # Say on docs.rs which crate this is.
    (
        "src/lib.rs",
        "//! Idiomatic, safe Rust bindings for [`libghostty-vt`]",
        "//! The API of [libghostty-rs](https://github.com/Uzaaft/libghostty-rs), running on\n"
        "//! [`qwertty-term-vt`](https://docs.rs/qwertty-term-vt) instead of the C library. This is not an\n"
        "//! official crate of either project. The rest of this documentation is that of libghostty-rs.\n"
        "//!\n"
        "//! Idiomatic, safe Rust bindings for [`libghostty-vt`]",
    ),
    ("src/lib.rs", "minimum supported Rust version is 1.96.", "minimum supported Rust version is 1.93."),
    ("src/lib.rs", "pub use libghostty_vt_sys as ffi;", "pub mod ffi;"),
    ("src/ffi/layouts.rs", "use crate::bindings::*;", "use crate::ffi::types::*;"),
    (
        "src/lib.rs",
        "pub mod error;\n",
        "pub mod error;\n#[cfg(feature = \"extra\")]\npub mod extra;\n",
    ),
    # Log messages come from the engine.
    (
        "src/sys/log.rs",
        'TRACING_TARGET: &str = "qwertty_term_vt_compat::ghostty"',
        'TRACING_TARGET: &str = "qwertty_term_vt"',
    ),
    # `Infallible` only coerces like `!` on toolchains newer than the one CI pins.
    ("src/error.rs", "        nope\n", "        match nope {}\n"),
    # Clippy 1.97 asks for this one.
    (
        "src/effect.rs",
        "    pub fn mimes(&self) -> impl ExactSizeIterator",
        "    #[must_use]\n    pub fn mimes(&self) -> impl ExactSizeIterator",
    ),
    # Iterators do not come from the caller's allocator here.
    (
        "src/render.rs",
        "    fn image_iterator_allocation_failure_is_reported() {",
        "    #[ignore = \"iterators do not use the caller's allocator\"]\n"
        "    fn image_iterator_allocation_failure_is_reported() {",
    ),
    # The selection builders keep a pointer to a slice that they do not borrow, so safe code can
    # free it before `finish`. Keep a copy instead.
    *(
        (
            "src/selection.rs",
            f"    inner: ffi::{options},\n",
            f"    inner: ffi::{options},\n    codepoints: Vec<u32>,\n",
        )
        for options in (
            "TerminalSelectLineOptions",
            "TerminalSelectWordOptions",
            "TerminalSelectWordBetweenOptions",
        )
    ),
    *(
        (
            "src/selection.rs",
            f"                ..ffi::sized!(ffi::{options})\n            }},\n",
            f"                ..ffi::sized!(ffi::{options})\n            }},\n"
            "            codepoints: Vec::new(),\n",
        )
        for options in (
            "TerminalSelectLineOptions",
            "TerminalSelectWordOptions",
            "TerminalSelectWordBetweenOptions",
        )
    ),
    *(
        (
            "src/selection.rs",
            "        // Note: it's always safe to reinterpret char as a u32,\n"
            "        // as long as no mutation occurs.\n"
            f"        self.inner.{field} = value.as_ptr().cast();\n"
            f"        self.inner.{field}_len = value.len();\n",
            "        self.codepoints = value.iter().map(|&c| c.into()).collect();\n"
            f"        self.inner.{field} = self.codepoints.as_ptr();\n"
            f"        self.inner.{field}_len = self.codepoints.len();\n",
        )
        for field in ("whitespace", "boundary_codepoints")
    ),
]
SKIP_FN = re.compile(r"ghostty_wasm_")
# Paths in examples and tests.
CRATE_PATH = re.compile(rb"\blibghostty_vt::")


def main() -> int:
    args = [a for a in sys.argv[1:] if a != "--check"]
    check = "--check" in sys.argv[1:]
    repo = Path(args[0]) if args else Path.home() / "local/libghostty-rs"

    def git(*cmd: str) -> bytes:
        return subprocess.run(["git", "-C", str(repo), *cmd], check=True, stdout=subprocess.PIPE).stdout

    def show(path: str) -> bytes:
        return git("show", f"{COMMIT}:{path}")

    out: dict[str, bytes] = {}
    prefix = "crates/libghostty-vt/"
    for path in git("ls-tree", "-r", "--name-only", COMMIT, prefix).decode().splitlines():
        rel = path.removeprefix(prefix)
        if rel.startswith(("src/", "tests/")) or rel == "build.rs":
            out[rel] = CRATE_PATH.sub(b"qwertty_term_vt_compat::", show(path))
    out["LICENSE-libghostty-rs"] = show("LICENSE")
    out["src/ffi/layouts.rs"] = show("crates/libghostty-vt-sys/src/layouts.rs")
    out["src/ffi/types.rs"], out["src/ffi/signatures.rs"] = split_bindings(
        show("crates/libghostty-vt-sys/src/bindings.rs").decode()
    )
    for rel, old, new in PATCHES:
        text = out[rel].decode()
        if old not in text:
            sys.exit(f"patch no longer applies to {rel}: {old!r}")
        out[rel] = text.replace(old, new).encode()

    stale = 0
    for rel, data in sorted(out.items()):
        dest = CRATE / rel
        if dest.exists() and dest.read_bytes() == data:
            continue
        if check:
            print(f"differs from libghostty-rs {COMMIT[:8]}: {rel}")
            stale = 1
        else:
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
    return stale


def split_bindings(text: str) -> tuple[bytes, bytes]:
    block = re.compile(r'^unsafe extern "C" \{\n(.*?)^\}\n', re.M | re.S)
    fn = re.compile(r"pub fn (\w+)\((.*?)\)(\s*->\s*[^;]+)?;", re.S)
    sigs = []
    for body in block.findall(text):
        body = re.sub(r"^\s*#\[doc = .*\]$", "", body, flags=re.M)
        decls = fn.findall(body)
        if len(decls) != body.count("pub fn ") or "static " in body:
            sys.exit(f"cannot parse extern block:\n{body}")
        for name, params, ret in decls:
            if SKIP_FN.match(name):
                continue
            params = " ".join(params.split())
            sigs.append(f"    {name}: unsafe extern \"C\" fn({params}){' ' + ret.strip() if ret else ''};\n")
    header = f"// Generated by scripts/sync_vt_compat.py from libghostty-rs {COMMIT[:8]}. Do not edit.\n\n"
    signatures = (
        header
        + "//! Fails to compile unless every C function exists here with the C library's signature.\n\n"
        + "use super::*;\n\n"
        + "macro_rules! check {\n"
        + "    ($($name:ident: $ty:ty;)*) => {\n"
        + "        $(const _: $ty = $name;)*\n"
        + "    };\n}\n\n"
        + "#[rustfmt::skip]\ncheck! {\n"
        + "".join(sigs)
        + "}\n"
    )
    # The C comments are published with the bindings. Here rustdoc would run their C as doctests.
    types = re.sub(r"^\s*#\[doc = .*\]\n", "", block.sub("", text), flags=re.M)
    return (header + types).encode(), signatures.encode()


if __name__ == "__main__":
    sys.exit(main())
