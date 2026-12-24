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

`baseline/` lists what differs today, one file per suite. A test fails only for a difference that is
not listed, and `VT_DIFF_UPDATE=1` never adds one. `VT_DIFF_UPDATE=accept-new` does. Use it when a
suite gains cases or compares something new, and say why in the commit.

If two lanes both lower a baseline and the file conflicts, take either side and run the update again.

| Suite          | Cases                                       | Baseline                  |
| -------------- | ------------------------------------------- | ------------------------- |
| corpus         | `corpus/`, written by hand or captured      | area and case             |
| fuzz           | Ghostty's hand-written fuzzer inputs        | area and case             |
| fuzz-all       | also its 3,900 minimized ones               | number of cases, per area |
| generated-base | 20,000 short streams on small grids         | number of cases, per area |
| generated-wide | 10,000 longer ones with resizes and queries | number of cases, per area |

A count can hide one new failure behind one fix. The suites that list cases cannot.

`writes_can_be_split_or_joined` checks the Rust engine against itself: where a write ends must not
change the result.

## What is compared

`src/state.rs` lists the areas and the lane that owns each. Areas are compared separately, so a
difference in how the formatter writes blanks does not hide one in which cells were erased. `cells`
and `rows` come from the stored grid of the active screen, including scrollback, and not from a
formatter.

Five areas go beyond what is on the screen:

- `render` is everything the 1.1 render state has to draw at the end.
- `dirty` is what each update of it said had changed. The state is updated after every step.
- `row-ids` is which rows kept their identity in each update.
- `settings` and `screens` are state that a program cannot see directly, such as tab stops, margins,
  the saved cursor and the screen that is not showing. They come from the 1.1 binary snapshot.

The product name in the XTVERSION reply is left out, because it differs on purpose.

`tests/input_encoding.rs` compares key, mouse and paste encoding on 1.6 million random events. It has
no baseline, because nothing differs.

## Add a case

Make a directory under `corpus/` with an `input.esc`. `\e`, `\n`, `\r`, `\t`, `\\` and `\xHH` are
bytes, `\{resize 100x30}` resizes the grid, `\{write}` starts a new write, and anything else is text.
An optional `size.txt` holds columns, rows and scrollback bytes, and defaults to `80 24 0`. Reports
print cases in this form, so they can be copied.

`corpus/real_apps/` was captured once by `scripts/capture_real_apps.py`. Tests never run the
programs.

## The reference library

Everything that needs libghostty-vt is behind the `reference` feature, so the workspace builds
without it. `build.rs` looks for `libghostty-vt.a` in `$GHOSTTY_VT_LIB_DIR`, then in
`~/local/ghostty-vt-1.1.0/zig-out/lib`. To build it from a checkout of the `vt-1.1.0` tag:

```sh
mise exec zig@0.17.1 -- zig build -Demit-lib-vt=true -Doptimize=ReleaseFast
```
