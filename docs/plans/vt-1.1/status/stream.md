# Stream

The first stack landed at 78b62f4dfa32. It covers synchronous effects, render holds, feed
boundaries, controls, cancellation, modes, colors and Unicode 18. The reply stack (bc8be1b4) adds DCS,
checksums, device and size reports, terminal cursor and reset dispatch, unknown OSC/APC capture,
program status and raw OSC 133 command bytes. Proof is routing harness resize events
through `TerminalHandler::resize`. Clipboard grants, drag and drop and the glyph glossary
remain parked pending Betamax parity. Snapshot owns continuation.

## Decisions to justify

- The app keeps its draining queues. Installing callbacks switches to synchronous delivery so a
  frame can be captured mid-feed. The library compatibility identifier is confined to the callback
  reply path. The app sets its own XTGETTCAP name explicitly. A bare
  library stream leaves it unset. Native DA1 replies preserve every feature. Only the C adapter
  bounds its fixed-size array to 64.
- Title reports require opt-in. The app test now enables readback explicitly. Primary device
  attributes still have the original `da_primary_reply` test. The old private-6 rejection test
  became `decxcpr_extended_cursor_position` and `cpr_and_decxcpr_relative_to_origin` per 1.1.
- Unicode 18 changes GB9c to track linker context independently of emoji state. The shorter kernel
  retains the previous tests and adds `unicode_18_linker_context`. All 1,620 transitions and
  2,097,152 property lookups matched the pin. Dev dependencies unicode-segmentation 1.14 and
  unicode-width 0.2.3 move with the tables so the exhaustive cross-checks use the same data.
- `feed_until_fuzz_corpus` requires the external Zig fixtures. Set `GHOSTTY_FUZZ_CORPUS_DIR`
  to the pin's `test/fuzz-libghostty/corpus` and run with `--include-ignored` (3,271 files passed).
- Zig failing-allocator and C-layout tests have no Rust equivalent here. Rust allocation failure
  aborts. The C adapter owns ABI checks. GTK text indexing is outside Betamax.

## Test scope

- The snapshot wrapper covers continuation. The protocol parsers cover kitty color and clipboard
  refusal. Clipboard transactions and grants, their streaming base64 tests, secure random overrides,
  drag and drop and font glyphs await the corresponding host features after Betamax parity.
- The upstream StringMap URL search tests concern search and click handling. There is no StringMap
  in the Rust stream. GTK codepoint indexing and SIMD UTF-8 counting are outside this engine path.
  The VT decoder has scalar and bulk differential tests.
- SGR action dispatch uses the handler fallback until the terminal exposes batched attributes.
  The resulting style count is tested, but the number of transient lookups is not.

## Claims

The protocols lane handed off DCS parsing. App changes configure the terminal name and test
name and title reports.

## Verification

Opus checked the parser, Unicode, boundaries, modes, effects, queries and checksum logic against
the frozen Zig. Added all 19 uucode linker cases, combined DCS-to-OSC stops, state assertions and
the numeric-except action for CSI > n. Raw OSC 133 command bytes include invalid UTF-8.
All 270 static XTGETTCAP values, 32 checksum flag combinations and 25 targeted reply probes matched
the reference. The checksum traversal and SGR style test use the existing unsafe page accessors
under an immutable borrow. Replace those reads when safe page views are available.

The combined branch at 17d0d5354042 has zero known differences on 219 curated cases, 94 seeds,
the full fuzz suite and 20,000 base cases. All 78 differences in 10,000 wide cases are mode 2048
resize replies. The harness calls the terminal directly, bypassing the stream handler. The landing
script owns baseline reductions. Proof measures parsing speed after concurrent builds finish.

Follow-up probes for origin-mode CHA, VPA, HPR and VPR, default cursor blink, mode 5522 without a
clipboard read effect and empty OSC 22 all passed against the combined branch.

Reply stack passed 2,177 engine tests in debug, release and slow_runtime_safety plus 353 app unit
tests, the app integrations, fmt, pinned Clippy, Markdown lint and the reference suite.
