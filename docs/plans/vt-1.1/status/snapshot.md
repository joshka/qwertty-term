# Snapshot comparison

Use `qwertty_term_vt::snapshot_format::State::decode(&bytes)?` on a complete vt-1.1.0
snapshot and `State::capture(&terminal)` on the Rust side. Compare `header` and `screens`.
Screen keys are in primary/alternate order. Rows include history oldest first and omit
trailing default cells. Compare `continuation` separately because a bare Rust terminal
does not own parser input.

The C constructor sets `shell_redraws_prompt` to false (c/terminal.zig:1057). Set that on
the Rust oracle before feeding it. The `live_reference_state` fixture came from the pinned
C library. On 04720949, 31 of 34 probes matched, including row history, DECSET 12,
animation, relative placements and a chunked frame. CSI 2, 3 and 6 SP q differed only in
`cursor_is_default`. The stream handler still needs to call `Terminal::set_cursor_style`.
The decoder runs only when called. The pinned decoder confirmed the capacity boundaries
for ten 700-byte links and 25 clusters of 18 combining marks.

## Decisions to justify

- Compare resolved styles, links and full logical rows, ignoring page counts. Image pins
  still use page ordinals. Revisit if different native page layouts affect image comparisons.
- Read page rows and tracked pins under immutable borrows using existing unsafe iterators.
  Replace those walks if the memory lane provides safe iterators.
- Keep encoding helpers test-only for golden bytes, malformed records and round trips.
  The local jj bookmark `joshka/snapshot-resume-wip` preserves unfinished live restore
  and stream tracking. Do not land it wholesale. Reuse the corrected bitmap packing here.
- Preserve actual live cells in capture so split wide characters and oversized graphemes
  remain visible as engine differences. The memory lane owns those two fixes.

## Deferred coverage

Live resume, compression, concurrent PTY input during history loading, allocator failure
injection and C reader/writer tests are outside the comparison scope. Capture now reads the native cursor
defaults, scrollback row limit and Kitty animation and placement data. One mutated input
in the review sample was accepted only by Rust. Its cause remains unknown. No maintainer
decision is pending.

Before reviving restore, handle full hyperlink maps, missing image payloads, mixed-width
history and one-row margin scrolling. Recheck default cursor settings, scrollback limits
and continued writes after resize against the reference.
