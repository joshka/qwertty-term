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
with 21 more for the parser, formatter, images, scrolled views and options, in under two minutes.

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

None, in any area, in 39,259 cases. `output` and `core` fixed the last two, `dirty` and `row-ids`.

The formatter is now also compared untrimmed, unwrapped, with three selections per case, and with
every extra. Nothing differs there either.

Nor does the stored image state of both screens, including animation frames and half-sent images.
That completes the 1.1 snapshot comparison, except for the unfinished input a snapshot keeps: this
engine does not store it yet.

What there is to draw is also the same after scrolling back by rows, to a row and by prompts, with
selections, overscan and resizes while scrolled back. Selections that must follow their text through
output and a resize cover tracked pins.

Nor does anything differ in 5,000 new cases that change 16 options as they run, such as scrollback
limits, default modes, colors and cursor, and checksum reports. `vt-diff` sets these on the engine
itself, with a copy of what the `api` crate does.

## Next

1. The glyph protocol (`GHOSTTY_TERMINAL_OPT_GLYPH_PROTOCOL`), once `set_glyph_protocol` lands.
2. Drag and drop (OSC 72), once it lands. The 1.1.0 C API has no drop or drag callbacks, so only the
   disabled case can be compared through it, and `replies_1_1/osc_no_callback` does. The rest needs
   a small Zig program that sets the handler's effects.
3. Replies that need a callback: color scheme and custom device attributes.
4. Speed, once other lanes have stopped building.

## Decisions to justify

- `qwertty-term-vt` has a hidden `inspect` module that copies the stored grid out. The snapshot API
  merges details that have to be compared, such as the two kinds of wide spacer. Undo by deleting
  it and reading the binary snapshot instead.
- Betamax is compared by replaying recorded calls, not by running tapes twice, because timing alone
  changes the frames. This does not cover Betamax choosing different calls on the other engine, for
  example when a wait never matches. Betamax's own tests cover that.
- 1.1.0 does not mark a row dirty when a combining character arrives in a later write than its
  base, so its render state keeps showing the base alone. This engine does the same. The bug is
  upstream's, and fixing it here would make Betamax's output differ.
- 1.1.0's render state updates its foreground and background only while both are set. If the
  embedder sets no defaults, a program that sets and then resets one can leave the old color on
  screen. This engine does the same, so that Betamax's output matches.
- `vt-diff` now drives the Rust engine through its callbacks, as the `api` crate does, and no longer
  through the queues that the app drains. The engine's own tests still cover the queues.
