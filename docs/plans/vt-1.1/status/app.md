# app lane

Fixes bugs in the macOS app that the 1.1 audit found, with one commit per bug.

Done:

1. Links from terminal output are checked before they open (`crates/qwertty-term/src/links.rs`).
2. Directory names can't add terminal sequences to the directory report in zsh, bash and elvish.
3. Kitty images are drawn. The app never set the cell size, so it drew none before.
4. Kitty animations play.

Next, in this order:

1. PNG images, and images from files, temporary files and shared memory.
2. Images in the panes of a `tmux -CC` session.
3. New tabs, splits and restored sessions keep the directory that zsh, bash and elvish report.
4. OSC 52 copy, with upstream's `clipboard-write` setting. Reads stay refused.

## Decisions to justify

- A local file or directory that looks harmless is confirmed before it opens. Upstream opens it
  directly. To undo, return `Allow` from `decide_file`.
- A blocked link shows its raw target with invisible characters written out. Upstream first
  simplifies the path.
- New dependency: `objc2-uniform-type-identifiers`, from the family the app already uses. It tells
  scripts and applications from documents.
- The elvish script has the same fix as zsh and bash, which upstream doesn't have.

## Known gaps

- `link-osc8`, upstream's setting to turn OSC 8 links off, is not ported.
- The GTK app now sets the cell size, but that was only type-checked for Linux, not run.
