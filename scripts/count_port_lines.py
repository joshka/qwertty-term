#!/usr/bin/env python3
"""Count the lines of Ghostty and its Rust ports, the same way for each.

Usage: python3 -I scripts/count_port_lines.py <checkout>...

Prints lines of code, test code and generated code for each checkout. Blank lines and comments
don't count. See docs/rust-ports.md for the rules. It only reads the files; it builds nothing.
"""

import re
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

SKIP_DIRS = {"vendor", "target"}
TEST_DIRS = {"test", "tests", "benches", "fuzz"}
TEST_FILE = re.compile(r"(^|_)tests?\.(rs|zig)$")

# Checked-in generated code: Unicode and Nerd Font tables, C bindings, embedded text.
GENERATED = re.compile(
    r"""/generated/[^/]+\.rs$
    | /(uucode_tables|props_table_data|symbols_table_data|nerd_font_tables|c_bindings)\.(rs|zig)$
    | /ghostty-build-data/src/chunks_\w+\.rs$
    | /ghostty-font/src/nerd_font_attributes\.rs$
    | /phantom-vt/src/unicode/(props|symbols)_table\.rs$
    | /phantom-vt/src/simd/codepoint_width_data\.rs$
    | /qwertty-term-vt/src/unicode/tables\.rs$
    | /qwertty-term-font/src/nerd_font_constraints\.rs$
    | /qwertty-term-vt-compat/src/ffi/(types|signatures)\.rs$""",
    re.X,
)

RUST_TOKEN = re.compile(
    r"""(?P<line>//[^\n]*)
    | (?P<block>/\*)
    | (?P<str>\b(?:b|c)?r(?P<h>\#*)".*?"(?P=h) | (?:\b[bc])?"(?:\\.|[^"\\])*")
    | (?P<char>\bb?'(?:\\(?:u\{[^}]*\}|x..|.)|[^'\\\n])' | '(?:\\(?:u\{[^}]*\}|x..|.)|[^'\\\n])')""",
    re.X | re.S,
)
ZIG_TOKEN = re.compile(
    r"""(?P<str>\\\\[^\n]* | "(?:\\.|[^"\\\n])*")
    | (?P<line>//[^\n]*)
    | (?P<char>'(?:\\(?:u\{[^}]*\}|x..|.)|[^'\\\n])')""",
    re.X | re.S,
)
RUST_TEST = re.compile(
    r"#\[\s*(?:cfg\s*\(\s*(?:test\b|all\s*\([^\]]*?\btest\b)|(?:\w+::)*test\b)[^\]]*\]"
)
ZIG_TEST = re.compile(r"^[ \t]*test\b[^{;=\n]*\{", re.M)
ATTRIBUTE = re.compile(r"\s*#\[")
VISIBILITY = re.compile(r"\s*(?:pub\b\s*(?:\([^)]*\))?\s*)?")
BLOCK_ITEM = re.compile(
    r"(?:(?:async|unsafe|extern|default|const)\s+(?:\"+\s*)?)*"
    r"(?:fn|mod|impl|struct|enum|trait|union|macro_rules!|extern)\b"
)
OTHER_ITEM = re.compile(r"(?:use|const|static|type|let|extern)\b")
OUT_OF_LINE_MOD = re.compile(r"mod\s+(?:r#)?(\w+)\s*;")
PATH_ATTR = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"')


def keep_lines(text, fill):
    """Blank a token, but keep its line breaks, with `fill` on each non-blank line."""
    return "\n".join(fill if part.strip() else "" for part in text.split("\n"))


def strip(text, token):
    """Remove comments and empty the strings, so braces and quotes in them don't matter."""
    out, pos = [], 0
    while match := token.search(text, pos):
        out.append(text[pos : match.start()])
        end = match.end()
        if match["str"] or match["char"]:
            out.append(keep_lines(match[0], '"'))
        elif match["line"] is None:  # a block comment, which can nest
            depth = 1
            while depth:
                edge = re.compile(r"/\*|\*/").search(text, end)
                if edge is None:
                    end = len(text)
                    break
                depth += 1 if edge[0] == "/*" else -1
                end = edge.end()
            out.append(" " + "\n" * text.count("\n", match.start(), end))
        pos = end
    out.append(text[pos:])
    return "".join(out)


def scan(text, pos, stops):
    """The position after the first of `stops` outside brackets, or of the enclosing bracket."""
    depth = 0
    for match in re.compile(r"[()\[\]{};,]").finditer(text, pos):
        char = match[0]
        if depth == 0 and char in stops:
            return match.end(), char
        if char in "([{":
            depth += 1
        elif char in ")]}":
            depth -= 1
            if depth < 0:
                return match.start(), char
    return len(text), ""


def close(text, pos):
    """The position after the bracket that closes the one just before `pos`."""
    end, _ = scan(text, pos, "")
    return min(end + 1, len(text))


def rust_item_end(text, pos):
    while match := ATTRIBUTE.match(text, pos):
        pos = close(text, match.end())
    pos = VISIBILITY.match(text, pos).end()
    if BLOCK_ITEM.match(text, pos):
        end, char = scan(text, pos, "{;")
        return pos, close(text, end) if char == "{" else end
    if OTHER_ITEM.match(text, pos):
        return pos, scan(text, pos, ";")[0]
    # A statement, field, variant or match arm.
    end, char = scan(text, pos, "{;,")
    return pos, close(text, end) if char == "{" else end


def test_spans(text, is_rust):
    spans, mods, pos = [], [], 0
    pattern = RUST_TEST if is_rust else ZIG_TEST
    while match := pattern.search(text, pos):
        if is_rust:
            item, end = rust_item_end(text, match.end())
            if mod := OUT_OF_LINE_MOD.match(text, item):
                mods.append((mod[1], match.start(), end))
        else:
            end = close(text, match.end())
        spans.append((match.start(), end))
        pos = max(end, match.end())
    return spans, mods


def count_lines(text):
    return sum(1 for line in text.split("\n") if line.strip())


def read(path):
    raw = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
    is_rust = path.suffix == ".rs"
    return raw, strip(raw, RUST_TOKEN if is_rust else ZIG_TOKEN), is_rust


def count(root):
    root = Path(root).resolve()
    paths = [
        path
        for suffix in ("rs", "zig")
        for path in root.rglob(f"*.{suffix}")
        if path.is_file()
        and not path.is_symlink()
        and not any(
            part in SKIP_DIRS or part.startswith(".")
            for part in path.relative_to(root).parts[:-1]
        )
    ]
    # A port may keep some of Ghostty's Zig, for its tools or tests. Count one language.
    rust = [path for path in paths if path.suffix == ".rs"]
    paths = rust or paths

    files, test_paths = {}, set()
    for path in paths:
        raw, text, is_rust = read(path)
        spans, mods = test_spans(text, is_rust)
        files[path] = (text, spans)
        base = path.parent if path.stem in ("mod", "lib", "main") else path.with_suffix("")
        for name, start, end in mods:
            # Strings are emptied in `text`, so take a #[path] from the same lines of `raw`.
            first, last = text.count("\n", 0, start), text.count("\n", 0, end)
            attr = PATH_ATTR.search("\n".join(raw.split("\n")[first : last + 1]))
            if attr:
                test_paths.add((path.parent / attr[1]).resolve())
            else:
                test_paths |= {base / f"{name}.rs", base / name}
        if re.search(r"^\s*#!\[\s*cfg\s*\(\s*test\s*\)", text, re.M):
            test_paths.add(path)

    code = tests = generated = 0
    for path, (text, spans) in files.items():
        lines = count_lines(text)
        relative = path.relative_to(root)
        if GENERATED.search(f"/{relative}"):
            generated += lines
        elif (
            TEST_DIRS & set(relative.parts[:-1])
            or TEST_FILE.search(path.name)
            or path in test_paths
            or any(parent in test_paths for parent in path.parents)
        ):
            tests += lines
        else:
            inline = sum(count_lines(text[start:end]) for start, end in spans)
            tests += inline
            code += lines - inline
    return root.name, "Rust" if rust else "Zig", len(paths), code, tests, generated


def main():
    print(f"{'checkout':32} {'lang':5} {'files':>6} {'code':>8} {'tests':>8} {'generated':>9}")
    with ProcessPoolExecutor() as pool:
        for name, lang, files, code, tests, generated in pool.map(count, sys.argv[1:]):
            print(f"{name:32} {lang:5} {files:6} {code:8} {tests:8} {generated:9}")


if __name__ == "__main__":
    main()
