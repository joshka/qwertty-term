#!/usr/bin/env python3
"""Make a Betamax session from each vt-diff corpus case. See README.md here.

Usage: corpus_sessions.py <corpus directory> <sessions directory>

Input is split into pieces with a frame after each, so that what is drawn part way through is
compared as well. Text and escapes are as described in crates/vt-diff/README.md.
"""

import base64
import json
import re
import sys
from pathlib import Path

FRAMES = 12
CELL = (10, 20)
TOKEN = re.compile(rb"\\(?:\{([^}]*)\}|x([0-9a-fA-F]{2})|(.))", re.S)
NAMED = {b"e": b"\x1b", b"n": b"\n", b"r": b"\r", b"t": b"\t", b"\\": b"\\"}
DARK, LIGHT = [16, 20, 28], [221, 221, 221]
PALETTE = [[(i * 53) % 256, (i * 97) % 256, (i * 151) % 256] for i in range(16)]


def steps(source: bytes):
    """Yield writes and resizes.

    `set` directives are left out: they change options that Betamax never changes, so both engines
    play the rest of the input with Betamax's own.
    """
    out = bytearray()
    position = 0
    for token in TOKEN.finditer(source):
        out += source[position : token.start()]
        position = token.end()
        directive, code, name = token.groups()
        if directive is None:
            # As in vt-diff, a backslash before anything else is just a backslash.
            out += bytes([int(code, 16)]) if code else NAMED.get(name, b"\\" + (name or b""))
            continue
        if directive.startswith(b"set "):
            continue
        yield bytes(out)
        out.clear()
        if directive.startswith(b"resize "):
            columns, rows = directive[7:].split(b"x")
            yield int(columns), int(rows)
        elif directive != b"write":
            raise ValueError(f"unknown directive {directive!r}")
    out += source[position:]
    yield bytes(out)


def session(case: Path):
    size = case / "size.txt"
    grid = [int(n) for n in size.read_text().split()] if size.exists() else [80, 24]
    parsed = list(steps((case / "input.esc").read_bytes()))
    widest = max([grid[0]] + [s[0] for s in parsed if isinstance(s, tuple)])
    tallest = max([grid[1]] + [s[1] for s in parsed if isinstance(s, tuple)])
    request = {
        "canvas": [widest * CELL[0] + 40, tallest * CELL[1] + 40],
        "grid": grid[:2],
        "font_size": 16.0,
        "font_family": "JetBrains Mono",
        "letter_spacing": 0.0,
        "line_height": 1.25,
        "padding": 20,
        "theme": "corpus",
        "colors": [DARK, LIGHT, LIGHT, *PALETTE],
    }
    yield ["open", request]
    yield ["enable-titles"]
    length = max(1, sum(len(s) for s in parsed if isinstance(s, bytes)) // FRAMES)
    for step in parsed:
        if isinstance(step, tuple):
            pieces = [["resize", *step]]
        else:
            pieces = [
                ["write", base64.b64encode(step[i : i + length]).decode()]
                for i in range(0, len(step), length)
            ]
        for piece in pieces:
            yield piece
            yield ["titles"]
            yield ["capture", True]
            yield ["reply"]
    # Look at the scrollback as well.
    for rows in (-3, -tallest, 2):
        yield ["scroll", rows]
        yield ["capture", True]
    yield ["scroll-bottom"]
    yield ["capture", False]


def main():
    corpus, sessions = map(Path, sys.argv[1:])
    sessions.mkdir(parents=True, exist_ok=True)
    cases = sorted(p.parent for p in corpus.rglob("input.esc"))
    for case in cases:
        name = "-".join(case.relative_to(corpus).parts)
        lines = (json.dumps(step) + "\n" for step in session(case))
        (sessions / f"corpus-{name}.log").write_text("".join(lines))
    print(f"{len(cases)} sessions in {sessions}")


if __name__ == "__main__":
    main()
