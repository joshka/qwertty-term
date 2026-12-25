# Betamax on two engines

This checks that [Betamax](https://github.com/joshka/betamax) draws the same thing on qwertty-term
as on libghostty-vt 1.1.0.

Running a tape twice gives different output even on one engine, because the shell and the clock
differ. So a tape runs once, on libghostty, and every call Betamax makes to the terminal is
recorded with its exact bytes. Both engines then replay that recording. Each step's result is
compared: frame pixels, text, cells, state, title changes, replies, mouse bytes, errors, and the
answers that decide when Betamax captures a frame.

```sh
A=~/local/betamax/work/qwertty-ab        # Betamax on libghostty-vt 1.1.0
B=~/local/betamax/work/qwertty-ab-rust   # Betamax on qwertty-term-vt-compat
scripts/betamax-ab/run.sh build $A $B
scripts/betamax-ab/run.sh record $A      # once, about 90 seconds
scripts/betamax-ab/run.sh compare $A $B  # about 30 seconds
```

`compare $A $A` shows that the comparison itself is repeatable.

To see one difference, use the session and step that `compare` prints. This writes the frame, state,
cells and text at that step:

```sh
$A/target/release/examples/vt_ab show target/betamax-ab/keys.log 41 /tmp/a
$B/target/release/examples/vt_ab show target/betamax-ab/keys.log 41 /tmp/b
```

The tapes are mild. The vt-diff corpus is not, and `corpus_sessions.py` makes a session from each case
in it, with a frame after every few bytes. A case's `set` directives are left out, because Betamax
never changes those options:

```sh
python3 scripts/betamax-ab/corpus_sessions.py crates/vt-diff/corpus target/betamax-ab-corpus
LOGS=target/betamax-ab-corpus scripts/betamax-ab/run.sh compare $A $B
```

`vt_ab bytes <file> <log>` makes a session from any file of terminal output.

Recordings stay in `target/`. They contain this computer's paths and shell output, so do not commit
them.

Seven tapes are skipped: `quick-start` needs the network, `btop` shows the live state of the computer,
and `ratatui-diff-*` needs a program built elsewhere. Animated Kitty images advance with the clock,
so a session that plays one may not repeat exactly.
