"""Terminal output that is the same on every run, for the home page's two recordings."""

import math
import sys
import time

COLS, FRAMES = 68, 48
TEAL = "\x1b[38;2;79;224;200m"
OFF = "\x1b[0m"


def gradient(shift):
    """One row of truecolor, two colors per cell."""
    out = []
    for x in range(COLS):
        rgb = []
        for part in (0, 0.5):
            angle = 2 * math.pi * ((x + part) / COLS + shift / FRAMES)
            rgb += [int(128 + 100 * math.sin(angle + turn)) for turn in (0, 2.1, 4.2)]
        out.append("\x1b[38;2;{};{};{};48;2;{};{};{}m▌".format(*rgb))
    return "".join(out) + OFF


def wave(shift):
    """Three rows of braille, two by four dots per cell."""
    width, height = COLS * 2, 12
    cells = [[0] * COLS for _ in range(3)]
    bits = ((0x01, 0x08), (0x02, 0x10), (0x04, 0x20), (0x40, 0x80))
    for x in range(width):
        angle = 2 * math.pi * (3 * x / width + shift / FRAMES)
        top = round((height - 1) * (0.5 - 0.5 * math.sin(angle) * math.cos(angle / 3 - 2 * math.pi * shift / FRAMES / 3)))
        for y in range(top, height):
            cells[y // 4][x // 2] |= bits[y % 4][x % 2]
    return [TEAL + "".join(chr(0x2800 + c) for c in row) + OFF for row in cells]


def bar(shift):
    eighths = round((COLS - 18) * 8 * shift / (FRAMES - 1))
    full, part = divmod(eighths, 8)
    blocks = "█" * full + (" ▏▎▍▌▋▊▉"[part] if part else "")
    return f"Blocks  {TEAL}{blocks:<{COLS - 18}}{OFF}  {100 * shift // (FRAMES - 1):3d}%"


def frame(shift):
    lines = [
        "\x1b[1mbold\x1b[0m  \x1b[2mfaint\x1b[0m  \x1b[3mitalic\x1b[0m  \x1b[4munderline\x1b[0m  "
        "\x1b[9mstrike\x1b[0m  \x1b[7m inverse \x1b[0m",
        "",
        "Wide    日本語  한국어  中文        Accents  e\u0301 a\u0308 n\u0303 o\u0302",
        "",
        "Colors  " + "".join(f"\x1b[4{n}m   " for n in range(8)) + "".join(f"\x1b[10{n}m   " for n in range(8)) + OFF,
        "",
        gradient(shift),
        gradient(shift + 6),
        "",
        *wave(shift),
        "",
        "╭──────────┬──────────╮  ┏━━━━━━━━━━┳━━━━━━━━━━┓  ╔════════╗",
        "│ rounded  │ corners  │  ┃ heavy    ┃ lines    ┃  ║ double ║",
        "╰──────────┴──────────╯  ┗━━━━━━━━━━┻━━━━━━━━━━┛  ╚════════╝",
        "",
        bar(shift),
    ]
    # Synchronized output, so that a recorder never sees half a frame.
    body = "".join(f"\x1b[{row};1H{line}\x1b[K" for row, line in enumerate(lines, 1))
    sys.stdout.write("\x1b[?2026h" + body + "\x1b[?2026l")
    sys.stdout.flush()


sys.stdout.write("\x1b[?25l\x1b[2J")
for number in range(FRAMES):
    frame(number)
    time.sleep(0.1)
sys.stdout.write("\x1b[20;1HDone")
sys.stdout.flush()
time.sleep(60)
