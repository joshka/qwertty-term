# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools==4.60.1"]
# ///
"""Draw the qwertty-term icon and export it for macOS and Linux. See README.md.

uv run generate.py    needs rsvg-convert (librsvg); the .icns also needs macOS's iconutil
"""
import shutil
import subprocess
import tempfile
from pathlib import Path

from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

HERE = Path(__file__).parent
APP_ID = "com.qwertty.TerminalGtk"  # APP_ID in crates/qwertty-term-gtk/src/app.rs
LIGHT = "#4fe0c8"  # backlight
GAP = "#136a62"  # backlight where the glow is too small to draw (32 px and 16 px)
KEYCAP = "#17191d"

# Geometry measured from a flat photo of a 2018 15-inch MacBook Pro (US layout), in key pitches:
# https://commons.wikimedia.org/wiki/File:US_keyboard_on_MacBook_Pro_15-inch_2018.jpg
ROW = 0.97  # row pitch
KEY_ASPECT = 0.96  # key height / key width
KEY = 0.895  # key width; the real one is .92, narrowed so the light still shows in the Dock
LEGEND = 0.42  # letter height / key height; the real one is .24, which is unreadable in the Dock
ACROSS = 4.25  # key pitches that fit across the tile
# (left edge, width, letter) of the keys near the crop
ROWS = [
    [(0, 1.5, ""), *((1.5 + i, 1, "") for i in range(5))],  # esc, F1...
    [(i, 1, "") for i in range(7)],  # ` 1 2...
    [(0, 1.5, ""), *((1.5 + i, 1, c) for i, c in enumerate(["Q", "W", "E", "R", ""]))],  # tab
    [(0, 1.75, ""), *((1.75 + i, 1, c) for i, c in enumerate(["T", "T", "Y", "", ""]))],  # caps lock
    [(0, 2.25, ""), *((2.25 + i, 1, "") for i in range(4))],  # shift
    [(0, 1, ""), (1, 1, ""), (2, 1, ""), (3, 1.25, ""), (4.25, 5, "")],  # fn ... command, space
]

font = TTFont(HERE / "font/InterDisplay-QWERTY.ttf")


def n(v):
    return f"{v:.2f}".rstrip("0").rstrip(".")


def letter(ch, cx, cy, height):
    """Outline of a capital, centred on its own width and on the cap height."""
    glyphs = font.getGlyphSet()
    glyph = glyphs[font.getBestCmap()[ord(ch)]]
    bounds = BoundsPen(glyphs)
    glyph.draw(bounds)
    s = height / font["OS/2"].sCapHeight
    pen = SVGPathPen(glyphs, ntos=n)
    glyph.draw(TransformPen(pen, (s, 0, 0, -s, cx - s * (bounds.bounds[0] + bounds.bounds[2]) / 2, cy + height / 2)))
    return pen.getCommands()


def squircle(x, y, w, r):
    """Square with the continuous corners macOS uses."""
    a, b, c, d, e, f, g = (k * r for k in (1.528665, 1.08849296, 0.86840694, 0.63149379, 0.37282383, 0.16905956, 0.07491139))
    X, Y = x + w, y + w

    def p(*v):
        return " ".join(map(n, v))

    return (
        f"M{p(x+a,y)}L{p(X-a,y)}C{p(X-b,y,X-c,y,X-d,y+g)}C{p(X-e,y+f,X-f,y+e,X-g,y+d)}C{p(X,y+c,X,y+b,X,y+a)}"
        f"L{p(X,Y-a)}C{p(X,Y-b,X,Y-c,X-g,Y-d)}C{p(X-f,Y-e,X-e,Y-f,X-d,Y-g)}C{p(X-c,Y,X-b,Y,X-a,Y)}"
        f"L{p(x+a,Y)}C{p(x+b,Y,x+c,Y,x+d,Y-g)}C{p(x+e,Y-f,x+f,Y-e,x+g,Y-d)}C{p(x,Y-c,x,Y-b,x,Y-a)}"
        f"L{p(x,y+a)}C{p(x,y+b,x,y+c,x+g,y+d)}C{p(x+f,y+e,x+e,y+f,x+d,y+g)}C{p(x+c,y,x+b,y,x+a,y)}Z"
    )


def rect(x, y, w, h, r, attrs):
    return f'<rect x="{n(x)}" y="{n(y)}" width="{n(w)}" height="{n(h)}" rx="{n(r)}" {attrs}/>'


def gradient(name, *stops):
    inner = "".join(f'<stop offset="{o}" stop-color="{c}"/>' for o, c in stops)
    return f'<linearGradient id="{name}" x1="0" y1="0" x2="0" y2="1">{inner}</linearGradient>'


def document(size, defs, body):
    return "\n".join(
        [f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">',
         "<title>qwertty-term</title>", f"<defs>{defs}</defs>", *body, "</svg>", ""])


def master():
    """1024 canvas with macOS's 824 tile and 100 margin."""
    tile = squircle(100, 100, 824, 185)
    defs = (
        f'<clipPath id="tile"><path d="{tile}"/></clipPath>'
        '<filter id="drop" x="-20%" y="-20%" width="140%" height="140%">'
        '<feDropShadow dx="0" dy="12" stdDeviation="12" flood-color="#000" flood-opacity=".32"/></filter>'
        '<filter id="glow" x="-30%" y="-30%" width="160%" height="160%"><feGaussianBlur stdDeviation="7"/></filter>'
        + gradient("deck", (0, "#24262b"), (1, "#0c0d10"))
        + gradient("key", (0, "#38393e"), (0.12, "#2a2b2f"), (1, "#1b1c1f"))
        + gradient("edge", (0, "#8b8e96"), (0.3, "#3b3d42"), (1, "#101113"))
    )
    body = [f'<path d="{tile}" fill="url(#deck)" filter="url(#drop)"/>', '<g clip-path="url(#tile)">']
    pitch = 824 / ACROSS
    left = 3.5 - ACROSS / 2  # 3.5 is the middle of QWER
    w, h = KEY * pitch, KEY * pitch * KEY_ASPECT
    for r, row in enumerate(ROWS):
        y = 512 + (r - 3) * ROW * pitch + (ROW * pitch - h) / 2
        for start, span, ch in row:
            x, kw = 100 + (start - left) * pitch + (pitch - w) / 2, w + (span - 1) * pitch
            if x + kw < 90 or x > 934 or y + h < 90 or y > 934:
                continue
            body.append(rect(x - 9, y - 9, kw + 18, h + 18, w * 0.1 + 9, f'fill="{LIGHT}" opacity=".95" filter="url(#glow)"'))
            body.append(rect(x, y, kw, h, w * 0.1, 'fill="url(#key)" stroke="url(#edge)" stroke-width="4"'))
            if ch:
                d = letter(ch, x + kw / 2, y + h / 2, LEGEND * h)
                body.append(f'<path d="{d}" fill="{LIGHT}" opacity=".5" filter="url(#glow)"/><path d="{d}" fill="#fff"/>')
    body += ["</g>", f'<path d="{squircle(103, 103, 818, 182)}" fill="none" stroke="#fff" stroke-opacity=".14" stroke-width="6"/>']
    return document(1024, defs, body)


# Letters drawn on the pixel grid for 32 px
PIXELS = {
    "Q": "###|#.#|#.#|###|..#", "W": "#...#|#...#|#.#.#|#.#.#|.#.#.", "E": "###|#..|##.|#..|###",
    "R": "##.|#.#|##.|#.#|#.#", "T": "###|.#.|.#.|.#.|.#.", "Y": "#.#|#.#|.#.|.#.|.#.",
}


def small(size, rows):
    """rows: (y, height, letters by key, [(x, width)]), snapped to whole pixels."""
    edge = size // 16
    tile = squircle(edge, edge, size - 2 * edge, 3.1 * edge)
    body = [f'<path d="{tile}" fill="{GAP}"/>', '<g clip-path="url(#tile)">']
    for y, h, letters, keys in rows:
        for (x, w), ch in zip(keys, letters.ljust(len(keys))):
            if size == 16:  # no room for letters: light keys carry the 4-3 shape instead
                body.append(rect(x, y, w, h, 0, f'fill="{KEYCAP if ch == " " else "#f2f8ff"}"'))
                continue
            body.append(rect(x, y, w, h, 0.8, f'fill="{KEYCAP}"'))
            if ch != " ":
                lines = PIXELS[ch].split("|")
                x0 = x + (w - len(lines[0])) // 2
                d = "".join(f"M{x0 + i} {y + 1 + j}h1v1h-1z" for j, line in enumerate(lines) for i, c in enumerate(line) if c == "#")
                body.append(f'<path d="{d}" fill="#fff"/>')
    return document(size, f'<clipPath id="tile"><path d="{tile}"/></clipPath>', [*body, "</g>"])


SOURCES = {
    "icon.svg": master(),
    "icon-32.svg": small(32, [
        (2, 5, "", [(2, 4), (7, 5), (13, 5), (19, 5), (25, 5)]),
        (8, 7, " QWER", [(2, 1), (4, 5), (10, 5), (16, 5), (22, 5), (28, 2)]),
        (16, 7, " TTY", [(2, 3), (6, 5), (12, 5), (18, 5), (24, 5)]),
        (24, 6, "", [(2, 6), (9, 5), (15, 5), (21, 5), (27, 3)])]),
    "icon-16.svg": small(16, [
        (1, 2, "", [(2, 2), (5, 2), (8, 2), (11, 2), (14, 1)]),
        (4, 3, " QWER", [(1, 1), (3, 2), (6, 2), (9, 2), (12, 2)]),
        (8, 3, " TTY", [(1, 2), (4, 2), (7, 2), (10, 2), (13, 2)]),
        (12, 3, "", [(1, 4), (6, 2), (9, 2), (12, 2)])]),
}


def png(px, dest):
    source = {16: "icon-16.svg", 32: "icon-32.svg"}.get(px, "icon.svg")
    dest.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["rsvg-convert", "-w", str(px), "-h", str(px), HERE / source, "-o", dest], check=True)


def main():
    for name, text in SOURCES.items():
        (HERE / name).write_text(text)

    hicolor = HERE / "../linux/share/icons/hicolor"
    for px in (16, 32, 48, 64, 128, 256, 512):
        png(px, hicolor / f"{px}x{px}/apps/{APP_ID}.png")
    scalable = hicolor / f"scalable/apps/{APP_ID}.svg"
    scalable.parent.mkdir(parents=True, exist_ok=True)
    scalable.write_text(SOURCES["icon.svg"])

    # The apps embed these, so they live in the crates: a published crate has only its own files.
    crates = HERE / "../../crates"
    png(512, crates / "qwertty-term/res/icon.png")
    png(128, crates / "qwertty-term-gtk/res/icon.png")

    if not shutil.which("iconutil"):
        print("iconutil not found: skipped qwertty-term.icns")
        return
    with tempfile.TemporaryDirectory() as tmp:
        iconset = Path(tmp) / "icon.iconset"
        for pt in (16, 32, 128, 256, 512):
            png(pt, iconset / f"icon_{pt}x{pt}.png")
            png(pt * 2, iconset / f"icon_{pt}x{pt}@2x.png")
        subprocess.run(["iconutil", "-c", "icns", iconset, "-o", HERE / "qwertty-term.icns"], check=True)


if __name__ == "__main__":
    main()
