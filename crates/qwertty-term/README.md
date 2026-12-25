# qwertty-term

A terminal for macOS: a Rust rewrite of [Ghostty](https://ghostty.org), with its own engine, fonts
and Metal renderer.

**This is experimental.** It works well enough for daily use, but expect bugs, missing features and
breaking changes. If you want a finished terminal, use Ghostty.

Version 0.5.0 (2026-12-25) follows [Ghostty `44d45fd`][app] (2026-12-24), except for
[these changes][left]. Its engine matches [libghostty 1.1.0][engine] (2026-12-10).

[left]: https://github.com/joshka/qwertty-term/blob/main/docs/upstream/drift.md#the-app-up-to-44d45fd82
[app]: https://github.com/ghostty-org/ghostty/commit/44d45fd828674ec65077366c9aa725a7e4741c71
[engine]: https://github.com/ghostty-org/ghostty/commit/58deb5fb92503433c9da25047f9e7932b0ef1a2c

It has tabs, splits, search, a quick terminal, ligatures, emoji, images, shell integration, keybinds,
themes and `tmux -CC`. [Feature coverage][coverage] lists what is missing.

[coverage]: https://github.com/joshka/qwertty-term/blob/main/docs/feature-coverage.md

## Install

You need macOS 13 or later.

### With Homebrew

For Macs with Apple silicon:

```sh
brew install --cask joshka/tap/qwertty-term
```

The app isn't notarized by Apple, so macOS blocks it the first time. To allow it:

1. Open qwertty-term, and close the warning.
2. In System Settings > Privacy & Security, scroll down and click Open Anyway.

`brew upgrade --cask qwertty-term` updates it. Quit and reopen the app afterwards. If you installed
it with `cargo xtask install` before, remove that app first.

### From source

From a [checkout](https://github.com/joshka/qwertty-term), this builds `qwertty-term.app` and puts it
in the Applications folder. It takes a few minutes, and needs Rust and the Xcode command line tools.

```sh
cargo xtask install
```

- **Update:** pull, run the same command again, then quit and reopen the app.
- **Options:** `--dir ~/Applications` installs it for you alone, and `--profile release` builds
  faster, for a larger and slightly slower app.
- **Permissions:** macOS asks once before programs in the terminal use the camera, your Documents
  folder and so on. By default the app isn't signed with a certificate, so macOS asks again after
  each update. To avoid that, sign with one of your own, for example the "Apple Development" one
  that Xcode makes. `security find-identity -v -p codesigning` lists them.

  ```sh
  cargo xtask install --sign "Apple Development: you@example.com (ABCDE12345)"
  ```

  The first time, macOS asks whether `codesign` may use the key: choose Always Allow. Use the same
  certificate for each update.
- **Messages:** warnings, for example about the config, go nowhere when Finder starts the app. To see
  them, run `/Applications/qwertty-term.app/Contents/MacOS/qwertty-term` in another terminal.
- **Remove:** quit the app and move it from the Applications folder to the Trash. To remove its
  settings and permissions too:

  ```sh
  rm -r ~/.config/qwertty-term
  defaults delete net.joshka.qwertty-term
  tccutil reset All net.joshka.qwertty-term
  ```

An app built like this is for the Mac that built it. It isn't notarized, so other Macs block it.

`cargo install qwertty-term` installs the last release as a plain program, without the app bundle.

## Configuration

The config is TOML and lives at `~/.config/qwertty-term/config.toml`. Cmd-Shift-, loads it again.
Import an existing Ghostty config with `qwertty-term +import-ghostty-config`.

## License

MIT. This is a port of Ghostty, © Mitchell Hashimoto and contributors, also MIT. It isn't affiliated
with the Ghostty project. See [`LICENSE`](https://github.com/joshka/qwertty-term/blob/main/LICENSE).
