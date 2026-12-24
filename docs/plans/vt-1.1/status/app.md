# app lane

Fixes bugs in the macOS app that the 1.1 audit found, with one commit per bug.

Done:

1. Links from terminal output are checked before they open (`crates/qwertty-term/src/links.rs`).
2. Directory names can't add terminal sequences to the directory report in zsh, bash and elvish.
3. Kitty images are drawn. The app never set the cell size, so it drew none before.
4. Kitty animations play.
5. PNG images, and images from files, temporary files and shared memory.
6. Images in the panes of a `tmux -CC` session.
7. The bash title leaves out control characters from the directory before bash 5.2.
8. New tabs, splits and restored sessions keep the directory that zsh, bash and elvish report.
9. OSC 52 copy, with upstream's `clipboard-write` setting.
10. OSC 52 copy from the panes of a `tmux -CC` session.
11. `link-osc8`, upstream's setting to turn OSC 8 links off.
12. Kitty images and animations in the Linux GTK app, checked under Xvfb.

13. Kitty clipboard (OSC 5522) and OSC 52 reads, behind a prompt (`clipboard-read`, default `ask`),
    and paste events (mode 5522). `program_clipboard.rs` decides, and its tests need no window. The
    alert itself has no automatic test.
14. Tests and smokes use a private pasteboard, never the user's (`clipboard::pasteboard`). The
    search and clear-copy smokes used to replace the user's clipboard. All windowed smokes are still
    `#[ignore]`d; those two were not run after the change.

Next: whether programs in `tmux -CC` panes may read the clipboard and use OSC 5522 is Josh's
decision. For now they can only copy with OSC 52.

## Decisions to justify

- A local file or directory that looks harmless is confirmed before it opens. Upstream opens it
  directly. To undo, return `Allow` from `decide_file`.
- A blocked link shows its raw target with invisible characters written out. Upstream first
  simplifies the path.
- New dependency: `objc2-uniform-type-identifiers`, from the family the app already uses. It tells
  scripts and applications from documents.
- The elvish script has the same fix as zsh and bash, which upstream doesn't have.
- `file:///path` and a bare absolute path still count as local directories. Upstream refuses both.
- An unknown `clipboard-read` or `clipboard-write` value asks, so a misspelled `deny` allows nothing.
- The clipboard prompt names the tab. Upstream shows it as a sheet on the window instead. The
  program chooses the title, so it is shortened, quoted and cleaned. As upstream does, the prompt
  leaves out the program's own name.
- A clipboard prompt counts as denied after 60 seconds, and after a denial the pane gets no new
  prompt for 2 seconds. Upstream has neither. One prompt is open at a time for the whole app.
- The prompt shows all the text in a write, and if a write has several plain texts, only the first
  is used. Upstream shows one text.
- `unicode-properties` is a new direct dependency of the app (already in the lockfile), to clean the
  title.
- `rustix` is a new direct dependency of the app, for this machine's name.
- Panes of a `tmux -CC` session refuse images from files and shared memory, because tmux can be
  running on another machine.
- OSC 52 from those panes follows `clipboard-write`, not tmux's `set-clipboard`. tmux passes the
  sequence to a control client whatever `set-clipboard` says. Upstream ignores it.
