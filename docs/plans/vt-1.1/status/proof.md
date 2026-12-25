# proof

## Finished

- `crates/vt-diff` compares 22 areas of state with libghostty-vt 1.1.0. Known differences are in
  `baseline/`, and only a new one fails. Its README has the commands.
- `scripts/land-vt-1.1.sh` runs that comparison before pushing.
- `scripts/betamax-ab/` records Betamax's calls to its terminal once and replays them on two engines.
  All 57 recorded example tapes repeat exactly on 1.1.0 against 1.1.0: frames, text, cells, state,
  titles, replies and mouse bytes.
- Key, mouse and paste encoding match on 1,000,000 key events, 400,000 mouse events and 200,000
  pastes. The same test fails on the encoders from before the `input` lane. Win32 input mode is not
  compared, because it is not ported.

## Counts at the start

Of 30,308 cases (corpus, fuzzer seeds and both generated suites):

| Area         | Lane     | Differ |
| ------------ | -------- | ------ |
| cells        | core     | 7,335  |
| rows         | core     | 4,294  |
| cursor       | core     | 1,242  |
| pen          | core     | 1,719  |
| scrollback   | memory   | 1,462  |
| modes        | stream   | 30,308 |
| input        | stream   | 57     |
| colors       | stream   | 133    |
| reply        | stream   | 3,605  |
| images       | graphics | 1,302  |
| format-plain | output   | 5,024  |
| format-vt    | output   | 22,348 |
| format-html  | output   | 8,030  |

These are higher than the counts in the plan because the old tests compared only text, cursor,
replies and one formatter output. Every case differs in `modes` because modes 2033, 5522 and 9001
do not exist here yet.

## Betamax on this engine

Engine commit `f2460d2b`, through the `api` crate, against libghostty-vt 1.1.0:

| Sessions                                   | Identical  |
| ------------------------------------------ | ---------- |
| Betamax's example tapes                    | 57 of 57   |
| One per `vt-diff` corpus case              | 222 of 222 |
| Generated streams with resizes and queries | 600 of 600 |

Betamax's own tests were run at `4bf3161b`: 369 pass and none fail on either engine.

Before each frame, Betamax asks whether a synchronized update or an animation is running. The replay
now compares those 7,600 answers as well. The 57 tapes never ask for a held frame at a point of their
own, so that is compared only after each write.

## Review of the comparison tools

A review broke the engine in 12 ways, one at a time, and the reference suite missed 10. After the
fixes below it catches all 12, and it passes with none. `scripts/vt_diff_mutations.py` runs them again,
with 75 more for the parser, formatter, images, scrolled views, options, glyphs, clipboards, drag and
drop, history, restoring and compressing, and search and selection.

- Baselines name each case and what it produced, so a fix cannot hide a regression.
- A panic in a split write fails.
- Titles, directories, links and formatter output are compared as bytes.
- Title reports are on in both engines, and the fuzzer inputs are pinned.
- Each engine encodes sample keys and clicks with the options its own terminal asks for.
- The Rust side resizes with a cell size, as the reference does.
- Images are looked up by every ID in the input, placed or not.
- Bells, resets, held frames, and title and directory changes are compared in order.
- Key tests include characters beyond U+FFFF. Pastes reach thousands of characters and include bytes
  that are not UTF-8.
- A failed Betamax recording fails, and never leaves an older one to compare.

None of this found a new difference. The review's one real mismatch, a lossy directory in OSC 7, was
already fixed by `protocols`.

## Differences now

None, in any area, in 39,259 cases. `output` and `core` fixed the last two, `dirty` and `row-ids`. A
later sweep of history has two small ones, and one of restored snapshots has one, below.

The formatter is now also compared untrimmed, unwrapped, with three selections per case, and with
every extra. Nothing differs there either.

Nor does the stored image state of both screens, including animation frames and half-sent images.
That completes the 1.1 snapshot comparison.

What there is to draw is also the same after scrolling back by rows, to a row and by prompts, with
selections, overscan and resizes while scrolled back. Selections that must follow their text through
output and a resize cover tracked pins.

Nor does anything differ in 5,000 new cases that change 16 options as they run, such as scrollback
limits, default modes, colors and cursor, and checksum reports. `vt-diff` sets these on the engine
itself, with a copy of what the `api` crate does.

Nor does the glyph protocol, in 5,000 generated cases with every kind of reply and error, or in the
8 cases in `corpus/glyphs_1_1/`. The C API does not give out registered outlines, so only replies,
redraws and which codepoints are registered are compared. The engine's own tests cover the outlines.

OSC 52, OSC 5522 and pasting match too, with callbacks that answer. `tests/clipboard.rs` compares
every request, reply and paste in 69 written scripts and 20,000 generated ones, about 296,000
requests. `scripts/vt_diff_mutations.py` breaks the clipboard code in 15 ways, and the test notices
each.

Searching, selecting with the mouse, and the stand-alone SGR and OSC parsers match in 43,500 random
sessions through the C API: 1,500 searches, 4,000 of clicks and drags, 30,000 lists of SGR parameters
and 8,000 sessions of 4 OSC commands. `tests/c_api` runs the same calls on both engines and compares
everything they return. It found one difference, now fixed: an OSC 52 clipboard name that is not
UTF-8 means the standard clipboard, and was ignored here. Searches stay on small screens. Where a line
wraps from one page to the next, 1.1.0 finds matches twice and this engine once, on purpose.

Drag and drop matches in 320 written scripts and 10,000 generated ones: every event with its fields,
every byte sent to the program, and whether each input was accepted. The C API leaves it out, so
`tests/dnd.rs` compares with what a small Zig program recorded from 1.1.0's own code. The test notices
19 of 19 breaks. Not compared: answering from inside a callback, which works differently here on
purpose. The engine's own tests cover that.

History is swept at 250 widths with five kinds of text, in 1,250 cases that fill every page the limit
allows. It found that the number of rows kept differed at 185 widths, often by half, and `memory`
fixed that. All 1,250 now keep the same rows. It also found that 1.1.0 takes back the number of a link
that does not fit in the page, and `core` fixed that. Two differences left are listed as known: 1.1.0
redraws only some rows where this engine redraws all. 1.1.0 frees a page and gets a new one at the
same address, so it sees no change of page. Redrawing more is harmless.

Restoring a snapshot matches too, in 5,000 generated cases. Half the snapshots are from each engine,
and both engines restore the same bytes, in one go or record by record. Between records come output,
resizes, replaced and animated images, resets, other screens and compression, and some snapshots
stop partway through a sequence. Each record's progress is compared, then everything that other
cases compare. Compression runs in full and in steps, before the snapshot, between records and as
history arrives. Compressed text reads back the same. The history sweep also compresses a quarter of
its cases one page at a time, and every step reports the same progress. What was allowed to differ,
in `src/restored.rs`, comes from sizing restored pages by their contents, a decision in
`snapshot.md`:

- Pages end at other rows. That moves the breaks that the formatter writes between pages, the numbers
  of links without an ID, and how many steps compression takes.
- A page grows at another time, and is then redrawn.

That decision has one effect worth knowing. Near the scrollback limit, 1.1.0 drops history after a
restore that this engine keeps. For example, with a 10,000-byte limit and 3,111 rows restored, one new
row leaves 1 row in 1.1.0 and 3,112 here. Betamax would show the difference only if it restored
snapshots. The generated cases stay far below the limit, so this is not compared.

One case is listed as known: partway through later output, 1.1.0 drops a link that is still open, and
this engine keeps it. That fits 1.1.0 dropping a link that has no room in a page, but the exact step
was not traced.

## Speed

The final engine (`a38f034f7602`, the code merged to `main` in
[#347](https://github.com/joshka/qwertty-term/pull/347)) compared with libghostty-vt 1.1.0. Below 1
means that this version does less work. Instructions are the main figure, because the computer was
busy and they hardly change with that. The last two columns compare with `main` before this work
(`e0aeaeea`), to show what became slower.

| Work                                       | Instructions, 1.1.0 | Cycles, 1.1.0    | Instructions, `main` | Cycles, `main`   |
| ------------------------------------------ | ------------------- | ---------------- | -------------------- | ---------------- |
| ASCII, with history                        | 1.02, 1.06          | 1.02, 0.90       | 0.51, 0.41           | 0.50, 0.41       |
| Styles: short runs, every cell             | 1.15, 1.17          | 1.15, 1.30       | 0.68, 0.48           | 0.63, 0.44       |
| Styles: short runs with history            | 1.21                | 1.27             | 0.68                 | 0.66             |
| Mixed UTF-8                                | 1.17                | 0.98             | 0.72                 | 0.73             |
| CJK, with history, mixed with ASCII        | 1.11, 1.14, 1.55    | 0.98, 0.94, 1.37 | 0.66, 0.62, 0.53     | 0.68, 0.65, 0.58 |
| Grapheme clusters, links, line drawing     | 1.63, 1.36, 1.07    | 1.44, 1.29, 1.35 | 0.40, 0.33, 0.19     | 0.37, 0.26, 0.22 |
| Cursor moves, redraw, erase                | 0.97, 1.01, 0.84    | 0.83, 1.04, 0.74 | 0.61, 0.45, 0.40     | 0.57, 0.45, 0.38 |
| Scrolling, with history, in a region       | 1.13, 1.18, 1.16    | 0.99, 1.12, 0.97 | 1.00, 1.00, 1.00     | 1.00, 0.94, 1.04 |
| Kitty graphics input                       | 0.97                | 0.92             | 0.23                 | 0.27             |
| Change columns, one screen                 | 1.06 to 1.19        | 0.99 to 1.08     | 0.25 to 0.66         | 0.39 to 1.02     |
| Change columns, 10,000 lines               | 1.17 to 1.49        | 1.06 to 1.22     | 0.15 to 0.35         | 0.13 to 0.29     |
| Format text without wide characters        | 1.04 to 1.31        | 0.90 to 1.23     | 0.33 to 0.58         | 0.32 to 0.53     |
| Format wide text                           | 1.05 to 1.23        | 0.82 to 0.98     | 0.46 to 0.57         | 0.46 to 0.54     |
| Update the render state, every row changed | 0.83 to 0.84        | 0.54 to 0.64     | not in `main`        | not in `main`    |
| The same, with many styles                 | 1.34                | 1.18             | not in `main`        | not in `main`    |

Against 1.1.0, grapheme clusters and CJK mixed with ASCII are furthest behind, at 1.4 times the
cycles. Links, line drawing and styles take 1.15 to 1.35 times. Most other output is within about
10%, or faster. Compared with the old `main`, scrolling takes the same number of instructions, and
everything else in the table takes 0.15 to 0.72 of them. `core.md` lists ideas for the rest.

**Builds.** 1.1.0 is its static library, built with Zig 0.17.1 and `-Doptimize=ReleaseFast`, SIMD on
and the generic macOS CPU target. This version is built with cargo's default release profile: no
link-time optimization, and no CPU setting. The same program measured both.

**Input.** Each engine gets the same bytes in the same 64 KiB writes, on 120 by 40 screens with the
same scrollback limit. 1.1.0 is called through its C API and this version through its Rust API, so
this does not measure our own C-compatible layer. Two kinds of work are not quite alike:

- Formatting writes the same number of bytes, but 1.1.0 fills a buffer that is already there, while
  this version allocates a new string each time.
- Resizing gives 1.1.0 a cell size in pixels as well.

**Conditions.** The counts are the processor's own, per operation, and include the system's work for
the process. The three builds took turns, for 2 rounds of instructions and 3 or 4 of cycles. Other
projects kept the computer very busy throughout. Instruction ratios agreed within about 1% between
rounds, except for work under a microsecond. Cycle ratios moved by about 10%, and by more in a few
cases, so a difference that small in cycles means nothing.

There are no final times on a quiet computer. The last ones that came close are from an earlier build
(`7c82f19b`), before CJK, styles and resizing were made faster. Its times were 1.01 to 1.59 of
1.1.0's for output, apart from erasing (0.80) and Kitty graphics (0.83).

**Not in the table:**

- `throughput_cat_10mib` runs output through this project's PTY pipeline, which libghostty-vt does
  not have. At `7c82f19b` it gave 83, 97 and 106 MiB/s, and 75, 84 and 91 on `main`.
- `dirty_vs_full_steady_state` draws with this project's renderer, which it does not have either. At
  `7c82f19b` it took 184, 103 and 102 microseconds per changed frame, and 102, 104 and 102 on `main`.
  The 184 was disturbed: the full redraw timed with it took twice as long too. Both benchmarks have
  a floor, which passed three times out of three. On a busy computer both have failed on `main` too.
- Changing only the number of rows takes 0.74 to 0.76 of 1.1.0's instructions, and 1.06 to 1.09 of
  `main`'s. Render updates of one row take 1.17 to 1.34 of 1.1.0's, and of none 1.40 to 1.50. All of
  these take under a microsecond.

**Resizing and compression.** Page compression made changing columns on one screen about four times
slower. Part of that was clearing new pages twice, and is fixed. For plain text it now takes as many
cycles as 1.1.0 and the old `main`. The rest is accepted: keeping a spare page ready would avoid it,
but could hold up to 400 KiB per resized screen that the reported memory does not show.

**Link-time optimization.** Measured with `lto = "fat"` and `codegen-units = 1`, but not adopted.
They were only tried together. It helps styles most, and hardly changes the work that is furthest
behind. These ratios compare the optimized build with 1.1.0 and with the default build:

| Work                                 | Instructions, 1.1.0 | Cycles, 1.1.0    | Instructions, default | Cycles, default  |
| ------------------------------------ | ------------------- | ---------------- | --------------------- | ---------------- |
| Styles: short runs, every cell       | 1.06, 1.04          | 0.97, 0.95       | 0.92, 0.88            | 0.88, 0.71       |
| Styles: short runs with history      | 1.11                | 1.12             | 0.91                  | 0.84             |
| Cursor moves                         | 0.90                | 0.75             | 0.93                  | 0.91             |
| Scrolling, with history, in a region | 1.10, 1.13, 1.12    | 1.06, 1.10, 1.04 | 0.97, 0.96, 0.97      | 0.97, 0.95, 0.97 |
| CJK mixed with ASCII, clusters       | 1.53, 1.62          | 1.36, 1.38       | 0.98, 0.99            | 0.99, 0.98       |
| Links, line drawing                  | 1.34, 1.07          | 1.27, 1.32       | 0.99, 1.01            | 0.96, 0.97       |
| Other output                         | 0.82 to 1.15        | 0.69 to 1.07     | 0.97 to 1.01          | 0.92 to 1.06     |
| Change columns                       | 1.04 to 1.39        | not measured     | 0.95 to 0.98          | not measured     |
| Format text                          | 0.93 to 1.24        | not measured     | 0.90 to 0.97          | not measured     |
| Update the render state, all rows    | 0.83 to 1.35        | not measured     | 1.00 to 1.01          | not measured     |

The cost is in building the app, here with 6 jobs, no cache and one build of each kind. The elapsed
times are rough, because the computer was busy:

| Build of `qwertty-term`   | Default, CPU | Optimized, CPU | Default, elapsed | Optimized, elapsed |
| ------------------------- | ------------ | -------------- | ---------------- | ------------------ |
| From nothing              | 129 s        | 108 s          | 59 s             | 191 s              |
| After changing the engine | 44 s         | 53 s           | 28 s             | 123 s              |

The work no longer spreads over several cores, so it takes longer even where it uses less CPU time.
The app shrinks from 10.1 to 8.6 MB.

## Next

Nothing. Replies that need a callback, for the color scheme and custom device attributes, are not in
the comparison.

## Decisions to justify

- `qwertty-term-vt` has a hidden `inspect` module that copies the stored grid out. The snapshot API
  merges details that have to be compared, such as the two kinds of wide spacer. Undo by deleting
  it and reading the binary snapshot instead.
- Betamax is compared by replaying recorded calls, not by running tapes twice, because timing alone
  changes the frames. This does not cover Betamax choosing different calls on the other engine, for
  example when a wait never matches. Betamax's own tests cover that.
- 1.1.0 does not mark a row dirty when a combining character arrives in a later write than its
  base, so its render state keeps showing the base alone. This is fixed here since 2026-12-25, as
  [proposed upstream](https://github.com/ghostty-org/ghostty/pull/15676).
- 1.1.0's render state updates its foreground and background only while both are set. If the
  embedder sets no defaults, a program that sets and then resets one can leave the old color on
  screen, and one that sets only one of them sees no change. This is fixed here since 2026-12-25:
  each color counts by itself, and is white on black if nobody sets it.
- `vt-diff` compares with 1.1.0 plus these two fixes, in `crates/vt-diff/reference-fixes.patch`.
- `vt-diff` now drives the Rust engine through its callbacks, as the `api` crate does, and no longer
  through the queues that the app drains. The engine's own tests still cover the queues.
