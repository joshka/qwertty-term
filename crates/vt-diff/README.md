# vt-diff

Runs the same input through `qwertty-term-vt` and libghostty-vt 1.1.0, and compares the state they
end up in. libghostty-vt is the reference: where they differ, the Rust engine is wrong unless an
ADR says otherwise.

## Use it

Count what differs, by area, in about ten seconds:

```sh
cargo run -p vt-diff --release --features reference --example triage
```

See what causes the differences in one lane or area, each shrunk to a short input:

```sh
cargo run -p vt-diff --release --features reference --example triage -- core
```

Check that nothing new differs. This is the test to run before landing:

```sh
cargo test -p vt-diff --release --features reference
```

After fixing something, lower the recorded differences in the same commit:

```sh
VT_DIFF_UPDATE=1 cargo test -p vt-diff --release --features reference
```

## Known differences

`baseline/` lists every case that differs today, one file per suite, with a fingerprint of what each
engine produced. A test fails for a case that is not listed, or that now differs in another way.
`VT_DIFF_UPDATE=1` only removes cases that were fixed. `VT_DIFF_UPDATE=accept-new` also adds and
changes them. Use it when a suite gains cases or compares something new, and say why in the commit.

If a baseline conflicts, take either side and run the update again.

| Suite             | Cases                                       | Named by  |
| ----------------- | ------------------------------------------- | --------- |
| corpus            | `corpus/`, written by hand or captured      | path      |
| fuzz              | Ghostty's hand-written fuzzer inputs        | file name |
| fuzz-all          | also its 3,900 minimized ones               | file name |
| generated-base    | 20,000 short streams on small grids         | number    |
| generated-wide    | 10,000 longer ones with resizes and queries | number    |
| generated-options | 5,000 with options changed as they run      | number    |
| generated-glyphs  | 5,000 that register and use glyphs          | number    |
| generated-history | 1,250 that fill the history, at 250 widths  | number    |
| generated-restore | 5,000 that restore a snapshot, then go on   | number    |

The fuzzer inputs must be exactly those of `vt-1.1.0`, so a missing one fails.

A restored terminal may differ in where its pages end. `src/restored.rs` says what is allowed.

`writes_can_be_split_or_joined` checks the Rust engine against itself: where a write ends must not
change the result. A panic fails it.

## What is compared

`src/state.rs` lists the areas and the lane that owns each. Areas are compared separately, so a
difference in how the formatter writes blanks does not hide one in which cells were erased. `cells`
and `rows` come from the stored grid of the active screen, including scrollback, and not from a
formatter.

Seven areas go beyond what is on the screen:

- `render` is everything the 1.1 render state has to draw at the end.
- `dirty` is what each update of it said had changed. The state is updated after every step.
- `view` is what there is to draw after scrolling back, selecting, resizing and returning to the
  bottom, with extra rows captured above and below. It runs last, because it changes the terminal.
- `row-ids` is which rows kept their identity in each update.
- `image-storage` is all Kitty image state on both screens, including animation frames and images
  still being sent.
- `settings` and `screens` are state that a program cannot see directly, such as tab stops, margins,
  the saved cursor and the screen that is not showing. These three come from the 1.1 binary snapshot.

Five areas compare the formatter. `format-plain`, `format-vt` and `format-html` are the whole screen,
trimmed. `format-options` is each of them untrimmed, unwrapped, and for three selections that depend
on the cursor, one of them a block dragged backwards. `format-extras` is the escape sequences with
every extra, which restore state such as modes, tab stops, margins and charsets.

Text is compared byte for byte, and bytes that are not UTF-8 are shown as `\xff`. Title reports are
turned on in both engines; they are off by default.

The product name in the XTVERSION reply is left out, because it differs on purpose.

`input` includes what a few keys and clicks are encoded as, with the options each engine takes from
its own terminal. `tests/input_encoding.rs` compares the encoders themselves on 1.6 million random events.
It has no baseline, because nothing differs.

`tests/log_messages.rs` compares the log messages that the corpus, the fuzzing inputs and generated
input cause. It has no baseline, because nothing differs except what the top of the test lists.

`tests/clipboard.rs` compares OSC 52, OSC 5522 and pasting, which need callbacks that answer. Both
engines get the same scripts, fixed answers and fixed "random" bytes.

`tests/dnd.rs` compares drag and drop, which the C API leaves out. `dnd-reference/` is a small Zig
program that runs the scripts on 1.1.0's own code. What it did is recorded in `baseline/dnd.tsv`, so
the test needs neither Zig nor the library. The top of the test says how to record or see differences.

`tests/write_until.rs` compares where `feed_until` stops, and why, with the C API's
`ghostty_terminal_vt_write_until`. Every input is run four ways: whole and in small pieces, and with
all boundaries or one.

## Check the checks

`scripts/vt_diff_mutations.py` breaks the engine in many ways, one at a time, and fails if the suite
does not notice. Run it after changing what is compared. Add a mutation for anything a review finds
missing.

## Add a case

Make a directory under `corpus/` with an `input.esc`. `\e`, `\n`, `\r`, `\t`, `\\` and `\xHH` are
bytes, `\{resize 100x30}` resizes the grid, `\{set scrollback-lines 5}` changes one of the options in
`src/setting.rs`, `\{write}` starts a new write, and anything else is text.
An optional `size.txt` holds columns, rows and scrollback bytes, and defaults to `80 24 0`. Reports
print cases in this form, so they can be copied.

`corpus/real_apps/` was captured once by `scripts/capture_real_apps.py`. Tests never run the
programs.

## The reference library

Everything that needs libghostty-vt is behind the `reference` feature, so the workspace builds
without it. `build.rs` looks for `libghostty-vt.a` in `$GHOSTTY_VT_LIB_DIR`, then in
`~/local/ghostty-vt-1.1.0-fixes/zig-out/lib`.

That is 1.1.0 with `reference-fixes.patch`, which fixes two drawing bugs that this engine doesn't
have. Without it, thousands of cases would differ for those two reasons, and hide others. Add to the
patch only what this engine fixes on purpose. To build the library from a clone of Ghostty:

```sh
git worktree add --detach ~/local/ghostty-vt-1.1.0-fixes vt-1.1.0
cd ~/local/ghostty-vt-1.1.0-fixes
git apply <this repo>/crates/vt-diff/reference-fixes.patch
mise exec zig@0.17.1 -- zig build -Demit-lib-vt=true -Doptimize=ReleaseFast
```
