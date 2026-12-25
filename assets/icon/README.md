# App icon

A backlit MacBook Pro keyboard, cropped to QWER over TTY. `generate.py` draws it and exports:

- `icon.svg`: the master, 1024 px, with the macOS tile size and margin.
- `icon-32.svg` and `icon-16.svg`: redrawn on the pixel grid. The 16 px one has no letters.
- `qwertty-term.icns`: for the macOS app that `cargo xtask install` makes.
- `crates/qwertty-term/res/icon.png`: without that, for example with `cargo run`, the macOS app is a
  plain binary, so it sets its Dock icon when it starts.
- `crates/qwertty-term-gtk/res/icon.png`: for the About window on Linux.
- `assets/linux/share/icons`: the icon theme files for Linux.

To change the icon, edit `generate.py` and run it on macOS, with `rsvg-convert` installed:

```sh
uv run assets/icon/generate.py
```

The key positions are measured from a photo of a real keyboard. The key gaps are a little wider
and the letters larger than the real ones, so both still show at Dock size.

The letters are outlines of Inter Display (`font/`, SIL Open Font License 1.1), cut down to the
six letters used. The SVG files do not need the font installed.

## Install on Linux

The desktop finds the icon through the desktop file, so install both. `qwertty-term-gtk` must be on
the `PATH` of the desktop session.

```sh
mkdir -p ~/.local/share
cp -r assets/linux/share/. ~/.local/share/
```
