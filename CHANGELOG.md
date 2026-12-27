# Changelog

<!-- This file is hand-maintained (release-plz `changelog_update = false`).
Disable markdownlint here — changelog content routinely trips line-length,
bare-url, list-style, and duplicate-heading rules, and shouldn't block CI. -->
<!-- markdownlint-disable -->

All notable changes to the qwertty-term crate family. Nine of the ten
crates share one workspace version and release together (`qwertty-term-gtk`, the Linux
GTK4 host, from 0.5.0 on). `qwertty-term-vt-compat` has its own version, and is a
pre-release until libghostty-rs releases the API it copies. This project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html); pre-1.0, a minor
bump (`0.x.0`) may carry breaking changes and a patch bump (`0.x.y`) is
additive.

## [0.5.1](https://github.com/joshka/qwertty-term/compare/qwertty-term-v0.5.0...qwertty-term-v0.5.1) - 2026-12-27

### Changed

- The crates are licensed as MIT, like Ghostty. Their manifests and READMEs said
  MIT OR Apache-2.0, which didn't match the `LICENSE` file.

### Fixed

- `qwertty-term-vt-compat` 0.5.0-alpha.2: compiles on Windows. CI now runs its tests and
  those of `qwertty-term-vt` there. Kitty images from files and shared memory still
  only work on Linux and macOS.
- `qwertty-term-font`: characters missing from a configured font come from the built-in
  one before the system's fonts, as in Ghostty. Bold italic text is bold in a family with
  only a regular face, and the default font no longer shows emoji that it has as text.

## [0.5.0](https://github.com/joshka/qwertty-term/compare/qwertty-term-v0.4.0...qwertty-term-v0.5.0) - 2026-12-25

### Added

- **`qwertty-term-vt` matches libghostty 1.1.0.** Its output is compared with
  the original library's on generated input. The differences that remain are
  listed in `docs/plans/vt-1.1/status`.
- **`qwertty-term-vt`, new features:**
  - Kitty animations, relative placements, and images from files and shared
    memory if the embedder allows them.
  - Snapshots, which save a terminal and restore it later.
  - Compression of scrollback, and a limit on scrollback in lines as well as
    bytes.
  - The glyph protocol, drag and drop, OSC 5522 clipboard access and OSC 99
    notifications, through callbacks.
  - A viewer for tmux control mode, in `tmux::viewer`.
  - Shorter ways to do common things: `Terminal::grid_ref` reads a cell,
    `key_encode_options` and `mouse_encode_options` give the settings for encoding
    input, `Stream::with_options`, `resize` and `take_output` save going through
    the handler, and `TerminalSearch::run` searches everything.
  - `TerminalHandler::discard_pending` drops replies and events that you don't poll for.
  - `TerminalHandler::effect_handler` gives your callbacks back, so you can read their state.
  - Log messages about input that is ignored, through `Terminal::set_log`. They are
    those of libghostty 1.1.0, and are discarded by default.
- **`qwertty-term` (app):**
  - Kitty images and animations, also in the panes of a `tmux -CC` session.
  - Programs can copy and read the clipboard, with OSC 52 and the Kitty
    clipboard protocol (OSC 5522). By default the app asks before one reads it.
    `clipboard-read` and `clipboard-write` allow, deny or ask, and
    `clipboard-write-limit-bytes` limits a Kitty write. If the config has errors,
    the app never lets programs use the clipboard without asking.
    In the panes of a `tmux -CC` session, only OSC 52 works.
  - Panes of a `tmux -CC` session get typed characters outside ASCII, and pastes
    of any length.
  - `scrollback-limit-lines` limits scrollback in lines. `scrollback-limit-bytes` is
    the new name of `scrollback-limit`, which still works. Both can be
    `"unlimited"`.
  - Scrollback is compressed while nothing happens in a pane, which uses less
    memory. `scrollback-compression = false` turns it off.
  - `vt-window-resize-allowed` lets programs resize a window that has a single
    pane, with `CSI 8 t`. It is off by default.
  - Two actions for shortcuts: `move_tab_to_new_window`, and `set_window_theme`,
    which switches between light and dark until the app quits.
  - `window-close-tab-focus = "left"` shows the tab on the left after you close one.
  - `theme` can be a path that starts with `~/`.
  - The menu bar has everything the app can do, with the shortcuts from your config.
    Items that can't do anything at the moment are gray. Cmd-W is now called Close.
    Hold Option to see Close Tab in its place, which closes all panes of a tab, and
    Close All Windows in place of Close Window.
  - Menu items have icons on macOS 26 and later.
  - A right click on a pane also offers Select All, Find, Clear Screen and Reset
    Terminal, and one on a tab Close Tabs to the Right. The Dock menu has New Window
    and New Tab.
  - The shortcut for the quick terminal, Cmd-backtick, can be changed with `keybind`.
  - `link-osc8` turns off links that programs mark with OSC 8.
  - Programs can ask whether the terminal is light or dark, and be told when it
    changes (mode 2031).
  - The app has an icon.
  - `cargo xtask install`, in a checkout, builds the app and puts it in the
    Applications folder. The README of `qwertty-term` says how to update and remove it.
  - Clicking the app's icon in the Dock opens a window if there is none.
- **Linux (`qwertty-term-gtk` and the OpenGL renderer):** Kitty images and
  animations. The app has an icon and a desktop file, in `assets/linux`.
- **`qwertty-term-vt-compat`** is a new crate with the API of libghostty-rs on this
  engine. A program that uses libghostty-rs can switch by changing one line in its
  `Cargo.toml`. It is a pre-release, `0.5.0-alpha.1`, because libghostty-rs has not
  released this API yet.

### Fixed

- `qwertty-term-vt`: an accent or another combining character that arrives in a later write
  than its letter is drawn at once.
- `qwertty-term-vt`: if the embedder sets no default foreground and background, the render state
  still follows what a program sets and resets.
- `qwertty-term` (app): a `theme` that isn't in your own themes folder is looked up in an installed
  Ghostty. The app looked in a folder that only exists on the developer's computer.
- A right click on a pane opens its menu.
- A tab without a title shows the app's name, and no ghost.
- `qwertty-term-vt`: a cell, pin, selection, highlight or search match that outlived
  its terminal could read freed memory, without any `unsafe` in the caller. Now it
  doesn't compile, or is recognized as out of date.
- `qwertty-term` (app): mouse events that a program has turned off are no longer sent.
  The last request wins, as in Ghostty.
- `qwertty-term-vt`: `CSI > 1 ; 2 u`, a Kitty keyboard push with more than one
  parameter, now pushes 0 instead of nothing. Numbers in Kitty image commands can
  have a sign and underscores. Both are as in Ghostty.
- `qwertty-term` (app): quitting asks first if programs are running, as
  `confirm-close-surface` says.
- `qwertty-term` (app): pasted text is cleaned as Ghostty does it. Control characters become
  spaces, and without bracketed paste a newline is sent as Enter. Cmd-V in a
  `tmux -CC` pane now follows the bracketed paste mode of the program in it.
- Shells no longer get the `OSC7577_TOKEN` of a terminal that qwertty-term was
  started from. On Linux, they no longer inherit files that the app has open.
- **Keyboard on macOS:**
  - Text that an input method composes, for example in Japanese or Chinese, is drawn
    at the cursor, and the list of candidates opens there. So are accents typed with
    two keys.
  - Backspace on the last letter of a composition, for example in Japanese, no
    longer deletes the character before it too.
  - Option+Backspace deletes a word again in programs that use the Kitty keyboard
    protocol.
  - Unicode Hex Input types emoji.
  - The app recognizes the numeric keypad, F13 to F20, Help and Menu. The keypad's
    Enter key now works.
  - Programs that ask for every key, for key releases or for modifier keys get
    them. Before, typed text was always sent as plain text.
  - Ctrl+Shift with a letter or a symbol works, for example undo in Emacs.
  - Arrow keys still move the cursor when they end a composition.
  - A held letter repeats, instead of showing a menu of accents.
  - In a split, a shortcut that sends text goes to the pane with the focus. Before,
    it always went to the first pane.
  - Shortcuts follow the keyboard layout. They used the places of the letters on a U.S.
    keyboard, so on a French one Cmd-Z closed the pane.
  - These shortcuts work: Cmd-K clears the screen, Cmd-A selects everything, Shift
    with an arrow key changes the selection, Cmd-J scrolls to it and Cmd-E searches
    for it. Cmd-Shift-Up and Cmd-Shift-Down jump between shell prompts.
  - Cmd-Shift-W closes the window with all its tabs, Cmd-Option-Shift-W closes all
    windows and Cmd-comma opens the config in the default text editor.
  - Cmd-Option-W closes the whole tab. In a split it closed only one pane.
  - Copy, paste and font size shortcuts in the quick terminal act on it, and not on the
    tab behind it.
- **Mouse on macOS:**
  - Programs that ask for it hear of movement without a button, of drags with the
    right and middle button, and of the buttons on the side of a mouse.
  - The wheel is reported where the mouse is. It was always the top left corner.
  - Shift with a click or a drag selects text without the program seeing it too.
  - Links are underlined when the mouse is over them with Cmd held.
  - While a program uses the mouse, Cmd-click goes to the program, as in Ghostty.
    Cmd-Shift-click opens the link.
- Emoji with a skin tone, joined emoji such as families, flags, and accents on
  fallback fonts draw completely. Everything after the first codepoint was lost.
- A character that no font has shows as U+FFFD instead of a blank, as in Ghostty.
- The background and underline of a wide character cover both of its cells.
- Emoji are centered in their cells and aligned to whole pixels, which makes them
  sharper.
- Emoji no longer have dark edges. Their partly transparent pixels were drawn too
  dark.
- The last output of a program that exits straight away is no longer lost on
  Linux. ([#346](https://github.com/joshka/qwertty-term/pull/346))
- An environment variable that isn't UTF-8 no longer crashes the app when a tab
  opens. Programs get it unchanged. `qwertty-term-termio` has a new
  `Config::env_os` for such variables.
- `qwertty-term` (app): bash, fish, Nushell and Elvish get shell integration, as zsh
  already did. Apple's own `/bin/bash` still needs the script loaded by hand.
- `qwertty-term` (app): shells are login shells, as in Ghostty, so they read files such as
  `~/.zprofile`. Started from Finder, the app opens them in the home directory and sets `LANG`.
- New tabs open in the current directory.
  ([#345](https://github.com/joshka/qwertty-term/pull/345))
- `qwertty-term` (app): a new tab in full screen can no longer end the app if
  macOS loses track of the windows in the group.
- `qwertty-term` (app): a new window opens next to the current one instead of
  exactly on top of it, typing removes the bell mark, and reloading the config
  applies `window-save-state` to open windows.
- Links to local files are checked before they open, and a program can no longer
  set a directory on another host.
  ([#340](https://github.com/joshka/qwertty-term/pull/340))
- `qwertty-term` (app): a URL that wraps onto the next row is one link. Before, a
  click opened only the part in one row.
- `qwertty-term +import-ghostty-config` imports every setting that the app has,
  and the new values of `copy-on-select`.
- Scrollback keeps as many rows as libghostty 1.1.0 does.
  ([#344](https://github.com/joshka/qwertty-term/pull/344))
- On Linux, pasted text is cleaned of control characters, and the app asks before
  it pastes text that could run a command.
- On Linux, programs in hidden tabs get answers from the terminal, and can no
  longer fill memory with output. Closing a tab or window asks first if a program
  is running, and closing it ends the program.
- On Linux, every keyboard layout types its characters, keys follow the modes that
  a program sets, and the mouse wheel scrolls.
- On Linux, new tabs start your own shell instead of `sh`, and load the shell
  integration for bash, zsh, fish, Nushell and Elvish (Elvish needs a line in
  `rc.elv`). In `qwertty-term-termio`, `PasswdEntry` has the new field
  `shell`.
- The bash script reports the right exit status of each command, and no longer
  runs its hooks twice when it is loaded twice. The Nushell script loads again.
- `qwertty-term` (app): a program that uses synchronized output (mode 2026) no
  longer flickers, because half-finished screens aren't drawn. If the program
  takes longer than a second, its pane is drawn anyway.
- `qwertty-term` (app): the other windows and tabs no longer stop being drawn when the first
  window is closed, minimized or hidden.
- Icons and other symbols shrink to one cell if there is text right after them,
  as in Ghostty. They were drawn over the next character.
- On Linux, the memory of a closed tab is freed.
- `qwertty-term` (app): searching a long scrollback no longer stops the app while you type,
  also if there are very many matches. The matches and the counter follow new output.

### Changed

- **Tabs on macOS are one flat row in the title bar.** Each is as wide as its title, and
  a line marks the selected one. They can be dragged within the row, to another window
  or out to a new one. `macos-titlebar-style = "native"` brings back the tabs that macOS
  draws.
- `qwertty-term-vt`: control sequences, such as colors and cursor moves, are handled faster.
- `qwertty-term-vt`: Kitty images sent as base64 are decoded faster, with SIMD where the CPU has it.
- **Option now acts as Alt on U.S. keyboards**, as in Ghostty (`qwertty-term` on
  macOS). With the keyboard layouts U.S. and U.S. International, Option+B sends
  Alt+B to programs instead of typing `∫`, and Option+E no longer starts an
  accent. Other layouts, including ABC, stay as they were.
  - To get the old behavior back, put `macos-option-as-alt = false` in the config.
  - `true` makes Option act as Alt on every layout, and `"left"` or `"right"` only
    that Option key.
  - `+import-ghostty-config` imports the setting.
- Shaders are compiled once instead of once per window and tab, the cache of
  shaped text no longer grows without limit, and the emoji font is found by its
  name.
- `qwertty-term` (app): a pane is drawn only when something in it has changed, and
  hidden tabs, windows and panes free the GPU memory of their frames.
- **`qwertty-term` (app): a new pane keeps 50 MB of scrollback instead of 10 MB,** as in
  Ghostty. That is about five times as many lines. Idle panes compress it. Use
  `scrollback-limit-bytes = 10000000` to go back.
- **Breaking:** `Engine::search_all` in `qwertty-term` is gone. Use `search_start`,
  `search_step`, `search_select` and `search_visible`.
- Text in a fallback font, such as Chinese, Japanese or Hindi, is resized to match
  the main font, and on macOS all text is centered in its cell, as in Ghostty.
- **Breaking:** dependencies that appear in public signatures moved to new
  major versions:
  - `qwertty-term-renderer`: `OpenGL::from_glow` and
    `OpenGL::set_default_framebuffer` (Linux) take `glow` 0.18 types.
  - `qwertty-term`: `config::parse` returns a `toml` 1.x error.
- **Breaking:** `qwertty-term-vt`: `SnapshotRow` has a new field, `wrapped`.
  `Screen::snapshot_line` is new, and returns every row of a wrapped line.
- `qwertty-term-vt`: a resize without enough memory returns `ResizeError::OutOfMemory` and
  changes nothing. It used to panic.
- `qwertty-term` (app): emoji and other symbols made of several characters take the same
  width as in Ghostty. `grapheme-width-method = "legacy"` brings back the old width for new panes.
- `qwertty-term` (app): a clipboard prompt of a program in another tab waits until you go to
  that tab, which is marked.
- **Breaking:** `qwertty-term-vt`: `Terminal::new` returns a `Result`, and an error for zero
  columns or rows instead of a panic.
- **Breaking:** `qwertty-term-vt`: `Options::max_scrollback` is now
  `max_scrollback_bytes` and `max_scrollback_lines`, each an `Option` where
  `None` is unlimited. Replace `max_scrollback: n` with
  `max_scrollback_bytes: Some(n)`. This applies to `terminal::Options` and
  `screen::Options`, and the default limit stays the same.
- **Breaking:** safer types in `qwertty-term-vt`
  ([#364](https://github.com/joshka/qwertty-term/pull/364)):
  - `terminal.cols` and `terminal.rows` are now `cols()` and `rows()`. To change
    them, call `resize`.
  - `screen.pages` and `screen.cursor` are now `pages()` and `cursor()`, and are read
    only. To change something, use:
    - `Terminal::set_scrollback_max_bytes`, `set_scrollback_max_lines`,
      `set_cursor_style` and `scroll_viewport`.
    - `Screen::track`, `track_highlight`, `search_from_end`, `scrollbar`, `scroll`,
      `mark_all_dirty`, `add_image` and `delete_images`.
  - `cursor.page_pin`, `page_row` and `page_cell` are gone. Use
    `terminal.grid_ref(point)`.
  - `screen.selection` is now `selection()`. To change it, call `select(..)`.
  - `PageList::get_cell` returns a `Cell<'_>` that borrows the page list. Read what
    you need before you feed the terminal again.
  - `PageList::track_pin`, `untrack_pin` and `tracked_pins` are gone. Use
    `screen.track(pin)`, which returns a `TrackedPin`. Read it with
    `pages().resolve(&tracked)`, and drop it when you are done.
  - `Selection::track`, `tracked`, `deinit` and `contained_row_cached` are gone. The
    screen tracks its own selection. Use `contained_row` for a row.
  - `Selection::order` and the calls that use it panic if the selection is not in
    the page list. Before, that was undefined behavior.
  - `highlight::Tracked` holds two `TrackedPin`s. `Tracked::init` and `deinit` are
    gone: call `Screen::track_highlight`, and drop the result. `Untracked::track`
    returns an `Option`.
  - `PageListSearch::deinit` is gone. Drop the search.
  - `ResizeCursor::pin` is private. Use `ResizeCursor::new(x, y)`.
  - `Placement::deinit` and `ImageStorage::add_placement` are private. To place an
    image, feed the Kitty command for it.
  - `pagelist::SplitError` has a new variant, `InvalidPin`.
  - `MouseEvent` and `MouseFormat` are the same types here and in
    `qwertty-term-input`. Remove code that converts between them.
- **Breaking:** matching libghostty 1.1.0 changed these APIs
  ([#339](https://github.com/joshka/qwertty-term/pull/339)):
  - `qwertty-term-input`: `mouse_encode::Size` has a `padding` field, without
    which mouse reports were off by the window padding. Set it to the pixels
    between the window edges and the grid, or to `Padding::default()` if there
    are none.
  - `qwertty-term-vt`: `kitty::image::Limits::ALL` is gone. Use
    `Limits::all_with_temp_dir(std::env::temp_dir())`. In a `Limits` literal,
    replace `temporary_file: true` with `temporary_directory: Some(path)`, and
    `false` with `None`.
  - `qwertty-term-vt`: `formatter::Content::Range { tl, br }` is now
    `Content::Selection(selection)`. Turn each point into a pin with
    `screen.pages().pin(point)`, and pass `Selection::init(tl, br, false)`.
  - `qwertty-term-vt`: title reports (`CSI 21 t`) are off by default. Call
    `TerminalHandler::set_title_reporting(true)` to answer them.
  - `qwertty-term-vt`, OSC: text from a program is now bytes, because it need
    not be UTF-8. Use `String::from_utf8_lossy(&value)` where you need a `str`.
    - `osc::Command`: `ChangeWindowTitle`, `ChangeWindowIcon`, `ReportPwd`,
      `HyperlinkStart`, `ShowDesktopNotification`, `MouseShape`, and the
      `Conemu*` variants that hold text, including
      `ConemuChangeTabTitle::Value`.
    - `SemanticPrompt::options_unvalidated` and its `aid`, `cmdline`,
      `cmdline_url` and `err` methods, and both fields of `KittyDndProtocol`.
    - `Command::ContextSignal(ContextSignal)` is now
      `Command::HierarchicalContext(HierarchicalContext)`. Its `metadata` is
      bytes, and its text methods return an `UnescapedString`, which you can
      compare with a `str` or turn into one with `to_string()`.
    - `Command::ClipboardContents` has a `terminator` field. Add `..` to the
      pattern, or end your reply with that terminator.
  - `qwertty-term-vt`, `stream::Handler`: if you implement these methods, change
    their signatures. `report_pwd`, `show_desktop_notification` and
    `start_hyperlink` take `&[u8]` instead of `&str`, and `clipboard` has a third
    argument, `terminator: osc::Terminator`.
  - `qwertty-term-vt`, APC and DCS: `apc::Command::KittyRaw` and `GlyphRaw` are
    now `Kitty` and `Glyph`, which hold the parsed command instead of bytes.
    `dcs::Command::TmuxRaw(TmuxEvent)` is now `Tmux(tmux::Notification)`. Match
    `Notification::Enter` and `Notification::Exit` instead of the `TmuxEvent`
    variants.
  - `qwertty-term-vt`, Kitty images:
    - `ImageStorage::add_image` takes a `&mut PageList` as a new first argument.
      For the images of a screen, call `Screen::add_image(image)`.
    - `Screen::kitty_images_dirty` is gone, and `ImageStorage::dirty` is a `u64`
      that changes with the images instead of a `bool`. Keep the last value of
      `screen.kitty_images.dirty` and compare it, instead of clearing a flag.
    - `Limits` is no longer `Copy`, and `LoadingImage::init` takes `&Limits`.
      Clone it to keep a second one.
    - `RenderImagePlacement::grid_col` is an `i32`, and negative if the image
      starts left of the grid.
    - `command::Control::Delete` holds a `DeleteCommand`. Read the old value
      from its `action`. `Delete::AnimationFrames` holds an `AnimationFrames`
      instead of a `bool`. Read the `bool` from its `delete`.
    - `command::AnimationFrameComposition`: `frame` and `edit_frame` are replaced
      by `dest_frame` (the `c` key) and `source_frame` (the `r` key). `gap_ms` is
      an `i32` in `AnimationControl` and `AnimationFrameLoading`.
  - `qwertty-term-vt`, search: `PageListSearch::feed` takes the `&PageList` to
    search, and `ViewportSearch::update` takes `&PageList` instead of
    `&mut PageList`.
  - `qwertty-term-vt`, colors: `DynamicPalette` is no longer `Copy`, and `new` is
    no longer `const`. Clone it instead. Its `original` is an `OriginalPalette`,
    which derefs to a `Palette`.
  - `qwertty-term-vt`, tmux: `tmux::Variable::MouseAnyFlag` is gone. tmux
    sets it when any mouse mode is on, so ask for `MouseStandardFlag`,
    `MouseButtonFlag` and `MouseAllFlag` and check whether one is set.
  - `qwertty-term-vt`, Unicode: `GraphemeBreakClass::IndicConjunctBreakLinker` is
    split into `IndicConjunctBreakLinkerExtend` and
    `IndicConjunctBreakLinkerOther`. `BreakState` has `AfterLinker` and
    `ExtendedPictographicAfterLinker` instead of its two `IndicConjunctBreak*`
    variants. Match both of the new classes, and pass a `BreakState` on without
    looking inside it.
  - `qwertty-term-vt`, page memory: `page::hash::hash_bytes(seed, bytes)` is gone.
    Use `Wyhash::new(seed)`, `update(bytes)` and `finish()`.
    `offset_map::OffsetHashMap` and `Map` have a third parameter, the maximum
    load in percent. Write `OffsetHashMap<K, V, 80>`.
- **Breaking:** these public structs have new fields. If you write one as a
  literal, end it with `..Default::default()` where the type has a default, or
  set the new fields.
  - `qwertty-term-vt`: `terminal::Options`, `terminal::Flags`, `Terminal`,
    `modes::ModeValues`, `screen::Resize`, `screen::cursor::CursorCopy`,
    `page::Capacity`, and in `kitty`: `Image`, `LoadingImage`, `ImageStorage`,
    `RenderImagePlacement`, `command::Response`, `command::Transmission`,
    `command::AnimationFrameLoading`, `command::AnimationFrameComposition` and
    `command::AnimationControl`.
  - `qwertty-term-renderer`: `FrameOptions::force_full_rebuild`. Use `false`.
  - `qwertty-term`: `Config` has seven new options.
- **Breaking:** these public enums in `qwertty-term-vt` have new variants. Add a
  `_` arm to a `match` that lists every variant: `osc::Command`, `apc::Command`,
  `dcs::Decrqss`, `modes::Mode`, `stream::DeviceStatusReq`,
  `stream::ModifyKeyFormat`, `stream::SizeReportStyle`,
  `terminal::ScrollViewport`, `tmux::Notification`, `osc::ClipboardStatus`,
  `kitty::image::Error`, `kitty::storage::Location`, `pagelist::IncreaseCapacity`,
  `page::ReflowManagedError` and `page::IntegrityError`. The numbers behind the
  variants of these enums, of `tmux::Variable` and of the two Unicode enums above
  changed too, so don't store them.
- **Breaking:** `qwertty-term-vt`: `Terminal`, `Screen`, `PageList` and the types
  that hold one or point into one are no longer `UnwindSafe` or `RefUnwindSafe`.
  The same goes for `Engine` in `qwertty-term` and `FfiSurface` in
  `qwertty-term-ffi`. Wrap them in `std::panic::AssertUnwindSafe` to use them in
  `catch_unwind`. `formatter::Content` is no longer `Send` or `Sync`, because it
  can hold a selection. Build it on the thread that uses it.
- **Breaking:** `qwertty-term`: `engine::pwd_path_from_osc7` takes bytes and the
  local host name, and returns `None` for a path on another host. Pass
  `(value.as_bytes(), host.as_bytes())`. `frame_dump::FrameDump::from_env` takes
  the tab and surface IDs for its file names. `app::run` and `AppDelegate::new`
  have a new `smoke_images` argument. Use `false`.
- **`qwertty-term` (app): selecting text now copies it by default,** to a separate selection
  clipboard, as in Ghostty. The system clipboard stays as it is. Cmd-Shift-V, **Edit > Paste
  Selection** and the middle mouse button paste the text. Before, the middle button pasted
  what was selected in the same pane.
  - `copy-on-select` also takes `"none"`, `"primary"` (the default), `"clipboard"` and
    `"both"`.
  - **`copy-on-select = true` has a new meaning:** it is now the same as `"primary"`. Use
    `"clipboard"` to keep copying to the system clipboard. `false` still copies nothing.
- On Linux, selecting text copies it to the primary selection, and copying no longer changes
  the primary selection.

## [0.4.0](https://github.com/joshka/qwertty-term/compare/qwertty-term-v0.3.0...qwertty-term-v0.4.0) - 2026-07-15

### Added

- **Linux font discovery (ADR 003 P2):** a fontconfig-backed system-font
  discovery module, wired into the font collection and resolver, plus a FreeType
  `Face::load_by_name` path and configurable glyph load flags
  (`freetype-load-flags` / `force-autohint`). Linux can now find and load system
  fonts by name and tune hinting.
  ([#245](https://github.com/joshka/qwertty-term/pull/245),
  [#248](https://github.com/joshka/qwertty-term/pull/248),
  [#260](https://github.com/joshka/qwertty-term/pull/260),
  [#264](https://github.com/joshka/qwertty-term/pull/264))
- **Window appearance & layout options (app):**
  - `window-theme` — `auto`/`system`/`light`/`dark`, mapped to `NSAppearance`.
    ([#251](https://github.com/joshka/qwertty-term/pull/251))
  - `window-step-resize`, `macos-window-shadow`, and `macos-window-buttons`.
    ([#246](https://github.com/joshka/qwertty-term/pull/246))
  - `window-subtitle`, `window-new-tab-position`, and `window-show-tab-bar`.
    ([#243](https://github.com/joshka/qwertty-term/pull/243))
- **tmux control mode — parser groundwork (ADR 004):** the pure control-mode
  protocol parsers land in `qwertty-term-vt` — the notification state machine,
  the window-layout parser + pane checksum, and format-variable parse/encode.
  These are compiled-in but runtime-inert until a `tmux -CC` session begins; the
  native viewer that renders tmux windows as tabs/splits is still to come.
  ([#257](https://github.com/joshka/qwertty-term/pull/257),
  [#259](https://github.com/joshka/qwertty-term/pull/259),
  [#261](https://github.com/joshka/qwertty-term/pull/261))
- **VT config seams:** `title-report` and `image-storage-limit` engine seams so
  the app can wire those configuration keys through to the terminal.
  ([#249](https://github.com/joshka/qwertty-term/pull/249))

### Changed

- **XTGETTCAP:** terminfo capability queries now answer the full ghostty
  terminfo table (268 capabilities plus the `TN`/`Co`/`RGB` query specials),
  up from 6 hardcoded answers.
  ([#241](https://github.com/joshka/qwertty-term/pull/241))
- **Performance:** scrolling within a DECSTBM scroll region now uses an in-place
  fast path (ported from upstream Ghostty `cursorScrollRegionUp`), avoiding a
  pin walk, cursor re-resolution, and per-cell clear on every region scroll.
  ([#266](https://github.com/joshka/qwertty-term/pull/266))

### Fixed

- **Font zoom:** re-upload the glyph atlas and adopt fresh cell metrics on a font
  rebuild (`cmd`-`+`/`-` zoom, display-scale, or `font-family` change), fixing
  garbled/doubled glyphs in the live window.
  ([#253](https://github.com/joshka/qwertty-term/pull/253))
- **XTWINOPS:** size and title report ops (`CSI 14/16/18/21 t`) are gated on
  exactly one parameter, so `CSI 14;2 t` no longer emits a spurious report
  (matching upstream).
  ([#244](https://github.com/joshka/qwertty-term/pull/244))

## [0.3.0](https://github.com/joshka/qwertty-term/compare/qwertty-term-v0.2.0...qwertty-term-v0.3.0) - 2026-07-14

### Added

- **Linux headless rendering:** the renderer now builds and renders on Linux via
  `Engine<Software>` over a FreeType backend — the first non-macOS render path
  (ADR 003 P1). ([#209](https://github.com/joshka/qwertty-term/pull/209))
- **Clickable links:** URLs — both OSC 8 hyperlinks and regex-detected links —
  are underlined on hover and open on `cmd`-click.
  ([#210](https://github.com/joshka/qwertty-term/pull/210),
  [#220](https://github.com/joshka/qwertty-term/pull/220))
- **`write_screen_file` / `write_selection_file` keybind actions** to dump the
  visible screen or the current selection to a file.
  ([#214](https://github.com/joshka/qwertty-term/pull/214))
- **Configurable selection:** `selection-word-chars` and the click-repeat
  interval are now honored, driving word/line selection gestures.
  ([#205](https://github.com/joshka/qwertty-term/pull/205))

### Changed

- The active text selection is cleared after a copy, matching common terminal
  behavior. ([#225](https://github.com/joshka/qwertty-term/pull/225))
- **Performance:** bulk multibyte UTF-8 is decoded in a scalar fast path,
  improving wide/CJK throughput.
  ([#227](https://github.com/joshka/qwertty-term/pull/227))
- **Performance:** scrolling within a scroll region is optimized (ported from
  upstream Ghostty). ([#204](https://github.com/joshka/qwertty-term/pull/204))

### Fixed

- **`qwertty-term-vt`:** reject pages with a stale width when reusing them in
  `grow_prune`, closing a latent grid-corruption path.
  ([#222](https://github.com/joshka/qwertty-term/pull/222))

## [0.2.0](https://github.com/joshka/qwertty-term/releases/tag/qwertty-term-v0.2.0) - 2026-07-13

The big feature release: kitty image rendering, the full keybind system, the
config surface with live reload, hyperlinks and terminal queries, and the
embeddability API. One small breaking change to a `qwertty-term-vt` snapshot
type bumps the minor version (see Breaking); everything else is additive.

<!-- No compare link vs 0.1.0: the initial release predates crate tags, so there
is no `qwertty-term-v0.1.0` to diff against. This heading links to the 0.2.0 tag. -->

### Breaking

- **`qwertty-term-vt`:** `snapshot::SnapshotCursor` gained a `blinking: bool`
  field. Code that *reads* a `SnapshotCursor` is unaffected; code that
  *constructs* one via a struct literal must add `blinking` (typically
  `blinking: false`). The type is an engine output, so most consumers only
  read it. This addition is why the release is `0.2.0` rather than `0.1.1`.

### Added

#### qwertty-term-vt

- `Stream<TerminalHandler>::terminal()`, `terminal_mut()`, and `into_terminal()`
  accessors, replacing the `stream.handler.terminal` reach-through (still works).
- `SnapshotCursor::blinking` (DEC private mode 12) so a renderer can gate the
  cursor blink phase; the phase itself is injected renderer-side, keeping the
  snapshot deterministic.
- OSC 8 hyperlinks; OSC 4/10/11/12 + kitty OSC 21 color-query replies; complete
  DECRQSS (DECSCUSR, DECSLRM gating); DSR strictness (reject `CSI ? 6 n`, add
  `CSI ? 996 n`); XTWINOPS size reports (`CSI 14/16/18/21 t`); XTGETTCAP
  terminfo replies; mouse tracking flags (`mouse_event`/`mouse_format`) and
  OSC 22 `mouse_shape`.

#### qwertty-term-renderer

- `Engine::render(snapshot, grid, opts) -> Frame` — the one-call render path;
  typed `engine::Frame` readback (`bgra()`/`into_bgra()`/`to_rgba()`);
  `Engine::for_grid`/`with_backend_for_grid` (cell geometry read from the grid);
  and `FullSnapshot::capture_live`.
- Kitty graphics image rendering: transmit → texture → placement quads,
  scrollback tracking + viewport clip/cull, delete/eviction + storage-limit,
  z-order buckets, and live-app rendering via `SnapshotWindow`.

#### qwertty-term-font

- Optional FreeType face path (ADR 003) behind the `freetype` feature; the
  CoreText backend remains the macOS default.

#### qwertty-term-input

- Keyboard binding system ported from `Binding.zig`: the trigger/action model,
  `Set::parse_and_put` (sequences, chains, unbind), and the default keymap.

#### qwertty-term (app)

- Keybind dispatch (leader sequences, `chain=` multi-action, `esc:`/`csi:` byte
  actions), a config-reload action, `+import-ghostty-config`, OSC-synced tab
  titles, bell + desktop notifications, clipboard hardening, mouse behaviors
  (context menu, hide-while-typing), the quick terminal, splits and
  window-save-state, and selection gestures.

### Fixed

- **`qwertty-term-vt`:** reject non-ASCII OSC color specs instead of panicking;
  preserve aliased selection pins in `Screen::select`; handle stored grapheme
  breaks on a mode-2027 toggle; zero-capacity / growth-doubling latent bugs.
- **`qwertty-term-sprite`:** correct the cursor-height regression in
  `adjust-cursor-height`. ([#158](https://github.com/joshka/qwertty-term/pull/158))

### Documentation

- Per-crate READMEs; an embedding guide (`docs/embedding.md`); docs.rs built for
  a darwin target (with the `freetype` feature) so the macOS-only renderer and
  font API is documented; intra-doc link fixes.

## 0.1.0 - 2026-07-08

Initial release of all eight crates: `qwertty-term`, `qwertty-term-vt`,
`qwertty-term-font`, `qwertty-term-renderer`, `qwertty-term-termio`,
`qwertty-term-input`, `qwertty-term-sprite`, `qwertty-term-ffi`.
