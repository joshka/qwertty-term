# proof

## Finished

- `crates/vt-diff` compares 21 areas of state with libghostty-vt 1.1.0. Known differences are in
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

Replayed through the `api` crate before it landed, against libghostty-vt 1.1.0:

- Example tapes: 57 of 57 identical (1,972 captures, 1,366 distinct frames).
- One session per `vt-diff` corpus case, which reaches rarer sequences: 191 of 218 identical. The
  rest are query replies and DECSTR (`stream`), the cursor column after two reflow cases, and one
  replaced kitty image.

## Next

1. Run Betamax's own tests on the `api` crate.
2. Compare options that are off by default: title reports, checksum reports, size and attribute
   callbacks. Also viewport scrolling, tracked pins and scrollback limits changed at run time.
3. Speed, once other lanes have stopped building.

## Decisions to justify

- `qwertty-term-vt` has a hidden `inspect` module that copies the stored grid out. The snapshot API
  merges details that have to be compared, such as the two kinds of wide spacer. Undo by deleting
  it and reading the binary snapshot instead.
- Generated suites record how many cases differ, not which. A fix can therefore hide one new
  failure. The alternative is a baseline of over a megabyte that every lane would conflict on.
- Betamax is compared by replaying recorded calls, not by running tapes twice, because timing alone
  changes the frames. This does not cover Betamax choosing different calls on the other engine, for
  example when a wait never matches. Betamax's own tests cover that.
- 1.1.0 does not mark a row dirty when a combining character arrives in a later write than its
  base, so its render state keeps showing the base alone. This engine does the same. The bug is
  upstream's, and fixing it here would make Betamax's output differ.
