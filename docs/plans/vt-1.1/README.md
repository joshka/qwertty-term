# Match libghostty-vt 1.1.0

**Finished on 2026-12-24.** The result is on `main`, and `status/proof.md` has the evidence. The rest
of this file is the plan as it was used.

The goal is that [Betamax](https://github.com/joshka/betamax) produces the same output on
qwertty-term as it does on libghostty-vt 1.1.0. The published Rust bindings do not have a 1.1
release yet ([libghostty-rs#135](https://github.com/Uzaaft/libghostty-rs/issues/135)), so this
engine can be the first way to use 1.1 behavior from Rust.

This plan replaces the thread roster in `docs/threads/README.md` for as long as it runs. That
file's jj discipline and shared invariants still apply.

## Target

| What              | Pin                                                                          |
| ----------------- | ---------------------------------------------------------------------------- |
| Ghostty source    | tag `vt-1.1.0` (`58deb5fb9`), checked out at `~/local/ghostty-vt-1.1.0`      |
| Previous pin      | `77190bd02`, checked out at `~/local/ghostty-pin77190`                       |
| Reference library | `~/local/ghostty-vt-1.1.0/zig-out/lib/libghostty-vt.a` (Zig 0.17.1)          |
| Rust API to match | libghostty-rs `2ebb50de3415da4fe3c473f3a10951347a268c87`, which builds 1.1.0 |
| Betamax on 1.x    | bookmark `exp/libghostty-1.0` in `~/local/betamax`                           |

The pin is frozen. Commits after `vt-1.1.0` change engine behavior, so porting them now would
move the output away from 1.1.0. Treat all of these checkouts as read-only.

## Approach: a catch-up, not a replay

The unit of work is a subsystem at `vt-1.1.0`. Read the Zig file as it is at the tag, write the Rust
that should exist, port that file's tests, then compare with the reference. Commits are a source of
reasons: when code looks odd, `git log -L` or `git blame` usually says why. Do not work through
them in order or account for them one by one.

Skip Zig-only work: 0.16 and 0.17 migration, `TinyIo`, WebAssembly, C struct layout and Windows.

## What changed, and where it should end up

| Area                                                    | At 1.1.0                                                                                | Betamax sees it                    |
| ------------------------------------------------------- | --------------------------------------------------------------------------------------- | ---------------------------------- |
| Scrollback limits                                       | separate byte and line limits, changeable at run time; pruning keeps the page's memory  | how much history survives          |
| Pages                                                   | hyperlink map sized on its own, 64 extra codepoints per cell, rows can be flagged blank | only through resize and speed      |
| Resize and reflow                                       | a reflow clears the whole wrapped prompt line; resize takes options                     | yes                                |
| Resets and clears                                       | `DECSTR` works; `ED 2` pushes a prompt into scrollback only when no command is running  | yes                                |
| Stream                                                  | embedder callbacks, stopping at a sequence boundary, more queries and modes, Unicode 18 | yes: replies, widths, callbacks    |
| Synchronized output                                     | a render hold callback marks the frame to keep while mode 2026 is set                   | yes: which frames get captured     |
| Render state                                            | row identity, rows outside the viewport, one ordered list of image placements           | yes: this is what Betamax draws    |
| Kitty graphics                                          | animation, relative placements, scrolling inside margins, storage generations           | yes                                |
| Formatter                                               | blank styled cells become `ECH` and `CUF`; HTML links use an allowlist                  | only in the comparison and exports |
| Key, mouse, paste                                       | encoder fixes                                                                           | yes                                |
| Snapshot format                                         | new binary format for the whole terminal                                                | no, but it compares hidden state   |
| Page compression, drag and drop, clipboard grants, tmux | new or extended                                                                         | no                                 |

The dependencies run one way: pages, then screen and terminal, then stream, then render state and
graphics, then `api`. Agree an interface once, land its smallest useful form early, and build on
what has landed instead of on a promise.

Order of work:

1. Everything Betamax sees, until its output matches through `api`.
2. The snapshot format, as far as `proof` needs it to compare hidden state.
3. The rest of libghostty 1.1.0, so that Betamax can use all of it. See "Remaining features".

### Remaining features

| Feature                                                                                        | Lane      |
| ---------------------------------------------------------------------------------------------- | --------- |
| Clipboard and paste (OSC 52 and 5522, grants, paste events), callbacks for OSC 99 and OSC 7501 | protocols |
| Drag and drop (`dnd.zig`, `kitty/dnd*.zig`)                                                    | stream    |
| Glyph protocol (`apc/glyph/`)                                                                  | graphics  |
| Restoring a snapshot into a running terminal, and continuations                                | snapshot  |
| Page compression (`compress/`) and returning unused memory to the system (`mem.zig`)           | memory    |
| tmux control mode (`tmux/`)                                                                    | output    |
| All of the above through the libghostty-rs API                                                 | api       |
| All of the above in the comparison with 1.1.0                                                  | proof     |

These lanes write new modules, so they own those files whatever the table below says. The engine as
it matches Betamax today goes to `main` first. Build and test features in your own workspace, but do
not land them until the coordinator says that version has been cut.

## Lanes

Each lane has one writer. Paths are under `crates/qwertty-term-vt/src/` unless they say otherwise.

| Lane      | Owns                                                                                                                |
| --------- | ------------------------------------------------------------------------------------------------------------------- |
| memory    | `page/`, `pagelist/`, new `compress/`                                                                               |
| core      | `terminal/`, `screen/`, `tabstops.rs`                                                                               |
| stream    | `stream.rs`, `stream/`, `parser/`, `modes.rs`, `sgr.rs`, `color/`, `unicode/`, `charsets.rs`, other top-level files |
| graphics  | `kitty/` graphics files                                                                                             |
| protocols | `osc/`, `apc/`, `dcs.rs`, `tmux/`, new clipboard, paste and drag-and-drop modules                                   |
| output    | `formatter.rs`, `search/`, `highlight.rs`, `snapshot.rs`, new `render/`                                             |
| snapshot  | new `snapshot_format/` (the 1.1 binary snapshot) and stream continuation                                            |
| api       | new `crates/qwertty-term-vt-compat`                                                                                 |
| proof     | `crates/vt-diff`, `scripts/`, `docs/benchmarks/`, the Betamax comparison                                            |
| input     | `crates/qwertty-term-input`, `crates/qwertty-term-sprite`                                                           |
| app       | every other crate; starts after the engine lanes settle                                                             |

If you need a change in another lane's files, keep it to the few lines you need, land it as its
own small commit straight away, and tell that lane's thread. If it is more than that, ask the
owner for it and carry on with something else.

`api` is a crate whose public API matches libghostty-rs, backed by `qwertty-term-vt`. Betamax can
then switch engines by renaming one dependency, with no source changes. Crate names cannot contain
"ghostty"; the library target inside it can be called `libghostty_vt` because that is the import
path it stands in for.

## Upstream test list

`ledger/` is a list to consult, not a form to fill in. `<lane>.tests.tsv` lists the upstream tests that
are new or changed, so use it at the end of a subsystem to spot one you missed. Leave the commit
files alone. Do not add rows, trackers or evidence, and do not message another lane about whose row
something is.

## Proof

A lane is finished when all of these hold:

1. The upstream tests for its subsystems are ported and pass, or `status/<lane>.md` lists by group the
   ones that were left out and why.
2. `cargo test -p vt-diff --features reference` shows no divergence that belongs to the lane.
3. Anything the comparison cannot see yet has been given to `proof` as a new check.
4. Parsing, resize and rendering are at least as fast as they were on `main`, with numbers.

At the start of this work, the comparison with 1.1.0 had 54 of 181 curated cases, 5 of 94 fuzzer
seeds and 14,390 generated cases that differed. Most come from the formatter now writing blank
styled cells as `ECH` and `CUF`. Quote the new numbers when you land.

The reference is the authority. If it disagrees with a Rust test, the test is out of date. Never
delete, weaken or ignore a test to get a pass without saying so in the status file. If the reference
itself looks wrong, match it and write that in the status file; do not report it upstream.

## Decisions

Decide anything that can be undone later, and carry on. Write it under "Decisions to justify" in
`status/<lane>.md` when a reader would ask why: a difference from upstream, a public API choice, a new
dependency, `unsafe`, a removed test, a speed trade-off. One or two lines each: what, why, and how
to undo it. Stop only for something that cannot be undone, such as publishing.

## Landing

Work in your own jj workspace, `work/vt-<lane>`. Changes land on the `vt-1.1` branch, not `main`:

```sh
jj describe -m "vt: <what changed>"
jj new
scripts/land-vt-1.1.sh
```

Before landing, run on your own changes: `cargo fmt --all -- --check`, `cargo +1.97.0 clippy` and
tests for each crate you changed, the vt release and `slow_runtime_safety` lanes if you changed the
engine, and `cargo test -p vt-diff --features reference`. Clippy uses the toolchain CI pins because
newer ones report extra lints. The script then rebases onto the latest `vt-1.1`, checks that the whole
workspace builds, re-tests the engine and pushes.

Do not commit changes to `crates/vt-diff/baseline/`; the script lowers those counts as it lands. If
a rebase conflicts there, run `jj restore --from vt-1.1@origin crates/vt-diff/baseline` in the
conflicted change. The exception is a change that adds cases, which needs `accept-new`.

The coordinator runs the full gate from `docs/threads/README.md` on the combined branch, and always
before it goes to `main`. That includes the speed floors in `qwertty-term-termio`, which fail on a
busy machine and are measured on a quiet one. A lane is not blocked by them unless it changed that
crate or the path they measure. Land small and often, at least after each
subsystem, because the other lanes build on it. The coordinator moves `vt-1.1` to `main`, after
running the tests on this Mac. Lanes do not merge to `main`, and nobody publishes a crate.

The machine is shared by every lane. Use `-p <crate>`, set `CARGO_BUILD_JOBS=3`, leave
workspace-wide test runs to the coordinator, and do not run benchmarks while other lanes are
building; ask `proof`.

Work written by Codex needs one review by Claude Opus before each landing, against the Zig file and
not only the diff. Ask for it with `delegate_task`. Claude's work needs a review only where it adds
`unsafe` or changes page memory. One round of review; fix what it finds and land.

Use at most one other agent that edits files, and never two in one workspace. Message another lane
only to agree an interface or report a break. If the same failure survives three attempts, write down
what you know in the status file and ask the owner or the coordinator.

## Status

Keep `status/<lane>.md` short: what is finished, what is next, what is blocking, and any decision
that needs the maintainer. A fresh session has to be able to continue from that file alone.
