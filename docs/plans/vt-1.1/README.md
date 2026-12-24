# Match libghostty-vt 1.1.0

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

## Port the end state, not the history

Read each file as it is at `vt-1.1.0` and port that. Use `git diff 77190bd02 vt-1.1.0 -- <file>`
to find what changed and the ledger to check that nothing was missed. Do not replay commits in
order: many were reverted or rewritten before the tag. Performance work is the exception, where
the individual commits explain what each change is worth.

Skip Zig-only work: 0.16 and 0.17 migration, `TinyIo`, WebAssembly, C struct layout and Windows.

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

## Work

Every work item is a row in `ledger/<lane>.commits.tsv` or `ledger/<lane>.tests.tsv`, made by
`scripts/upstream_ledger.py`. Set `status` and `evidence` in the same commit as the code:

| Status  | Meaning                                | Evidence                                     |
| ------- | -------------------------------------- | -------------------------------------------- |
| `done`  | the behavior is in the Rust code       | the Rust test name, or the file for a commit |
| `na`    | it cannot apply here                   | why, in a few words                          |
| `later` | it applies but does not affect Betamax | why it can wait                              |

`na` is not for work that is hard. A test that checks C ABI plumbing is `na`; the behavior behind
it is not. Move a row to a different lane by cutting it from one file and pasting it in the other.
`report` prints the counts and `check` finds bad rows.

Do the work that Betamax can see first: printed text, styles, cursor, wrapping, resize, scrollback,
render state, Kitty graphics, key and mouse encoding, and replies to queries.

## Proof

A lane is finished when all of these hold:

1. Every row is `done`, `na` or `later`, and the Rust tests named in it pass.
2. `cargo test -p vt-diff --features reference` shows no divergence that belongs to the lane.
3. Anything the comparison cannot see yet has been given to `proof` as a new check.
4. Parsing, resize and rendering are at least as fast as they were on `main`, with numbers.

At the start of this work, the comparison with 1.1.0 had 54 of 181 curated cases, 5 of 94 fuzzer
seeds and 14,390 generated cases that differed. Most of those come from the formatter now writing
blank styled cells as `ECH` and `CUF`. These numbers only go down. Quote them when you land.

The reference is the authority. If it disagrees with a Rust test, the test is out of date. If the
reference itself looks wrong, match it and write the finding down in `findings.md`; do not report
it upstream.

## Landing

Work in your own jj workspace, `work/vt-<lane>`. Changes land on the `vt-1.1` branch, not `main`:

```sh
jj describe -m "vt: <what changed>"
jj new
scripts/land-vt-1.1.sh
```

Before landing, run the full gate from `docs/threads/README.md`, with clippy on the toolchain CI pins
(`cargo +1.97.0 clippy`), because newer ones report extra lints. The script rebases onto the
latest `vt-1.1`, re-checks the result and pushes. Land small and often, at least after each
subsystem, because the other lanes build on it. Do not push to `main`, merge a pull request or
publish a crate.

The machine is shared by every lane. Use `-p <crate>` while you iterate, run the workspace-wide
gate only before landing, and do not run benchmarks while other lanes are building; ask `proof`.

Have a different model review each large or risky change before it lands: Codex reviews Claude's
work and Claude reviews Codex's. Give the reviewer the upstream file and the Rust diff.

## Status

Keep `status/<lane>.md` short: what is finished, what is next, what is blocking, and any decision
that needs the maintainer. A fresh session has to be able to continue from that file and the
ledger alone.
