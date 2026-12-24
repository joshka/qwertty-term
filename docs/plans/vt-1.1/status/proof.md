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
fixes below it catches all 12, and it passes with none. `scripts/vt_diff_mutations.py` runs them again
in about two minutes.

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

Of 34,122 cases, 1,576 differ in `dirty` (`output`) and 22 in `row-ids` (`core`). Every other area is
0. Neither area changes what is drawn:

- `dirty`: nearly all are the redraw hint 1.1.0 gives for rows with image placeholders. A few clears
  of blank rows mark one row fewer.
- `row-ids`: after a resize with an open hyperlink, 1.1.0 gives every row a new identity and this
  engine gives one only to some.

## Next

1. Formatter extras, untrimmed, unwrapped and selected output, for `output`.
2. Snapshots through `State::decode` and `State::capture`, `feed_until` stop positions, and a
   placement whose pin became garbage.
3. Speed, once other lanes have stopped building.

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
- `vt-diff` now drives the Rust engine through its callbacks, as the `api` crate does, and no longer
  through the queues that the app drains. The engine's own tests still cover the queues.
