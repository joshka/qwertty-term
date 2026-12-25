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
15. OSC 52 reads from the panes of a `tmux -CC` session, with the same prompt and rules. The reply
    goes through tmux's `send-keys`.
16. Typing and pasting in `tmux -CC` panes. The pane gets every byte unchanged. Before, only ASCII
    arrived, and tmux rejected a paste of about 10 KB or more.

Known gaps in `tmux -CC` panes:

- A read gets no answer if tmux or another client could answer too, because a program must not get
  two replies. That is when `set-clipboard` is `on` and `get-clipboard` isn't `off` (before tmux
  3.7, whenever `set-clipboard` is `on`), or when another client in control mode is connected to the
  server, in any session.
- The reply is dropped if the pane is in copy mode or synchronized with others when the user
  answers. tmux would run it as commands, or send it to the other panes too.
- tmux is busy while it passes a large reply on: about a second for each megabyte of text.
- OSC 5522 isn't supported. tmux tells programs so, and doesn't pass on that they turned on its
  paste events.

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
- If a pane other than the tab's focused one asks, the prompt says so and shows that pane's title.
- A clipboard prompt counts as denied after 60 seconds. After a denial the pane gets no new prompt
  for 2 seconds, and each further denial doubles that, up to 10 minutes, until the user allows
  something, closes the pane or reloads the config. All panes of a `tmux -CC` session count as one.
  Upstream has none of this. One prompt is open at a time for the whole app.
- A prompt waits until the user goes to the tab. Upstream waits for the pane. Another pane of the
  same tab can ask at once, and the prompt names it. The tab gets the mark of the bell, and the Dock
  icon bounces once if the user is in another app. The 60 seconds start when the prompt opens.
- The prompt shows exactly what will be written, with all its text. If several entries are the same
  type on the pasteboard, only the first is written. Upstream shows one text.
- The prompt writes out invisible characters in text as `\u{…}`. Upstream shows the text as it is.
- A write leaves out entries whose names aren't MIME types, such as `public.utf8-plain-text`, and is
  refused with `ENOSYS` if none are left. A read of one finds nothing. Upstream accepts those names.
- If the config has errors, a reload can only make the clipboard settings stricter, and at startup
  nothing is allowed without asking. A readable `deny` still counts. Other settings still fall back
  to their defaults. Upstream skips only the bad line.
- Images of more than 64 Mi pixels aren't shown in the prompt, only listed with their size.
- `objc2-image-io` is a new dependency, from the family the app already uses. It reads an image's
  size without decoding it and makes the small version for the prompt.
- `unicode-properties` is a new direct dependency of the app (already in the lockfile), to clean the
  title.
- `rustix` is a new direct dependency of the app, for this machine's name.
- Panes of a `tmux -CC` session refuse images from files and shared memory, because tmux can be
  running on another machine.
- OSC 52 from those panes follows `clipboard-write`, not tmux's `set-clipboard`. tmux passes the
  sequence to a control client whatever `set-clipboard` says. Upstream ignores it.
