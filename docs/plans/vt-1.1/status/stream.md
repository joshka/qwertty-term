# Stream

Local changes cover synchronous effects, render holds, feed boundaries, parser controls and
cancellation, mode queries, device and size reports, DCS replies, checksums, colors and Unicode 18.
Core's terminal methods are needed for resize, visibility, cursor/column operations, soft reset,
ASCII printing and checksum state. Its SGR serialization fixes two DECRQSS tests. Protocols supplies
bulk OSC, unknown strings, program status and command bytes. Clipboard grants and drag and drop are
parked until Betamax matches. The glyph glossary is still a stub.

## Decisions to justify

- The app keeps its draining queues. Installing callbacks switches to synchronous delivery so a
  frame can be captured mid-feed. The library compatibility identifier is confined to the callback
  reply path. The app keeps its own product identity.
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

## Claims

The protocols lane handed off DCS parsing. App changes cover only the title opt-in test and docs.

## Verification

Opus checked the parser, Unicode, boundaries, modes, effects, queries and checksum logic against
the frozen Zig. Added all 19 uucode linker cases, combined DCS-to-OSC stops, state assertions and
the numeric-except action for CSI > n. Raw OSC 133 command bytes await the protocol decoder.
All 270 static XTGETTCAP values, 32 checksum flag combinations and 25 targeted reply probes matched
the reference. The checksum traversal and SGR style test use the existing unsafe page accessors
under an immutable borrow. Replace those reads when safe page views are available.

The first stack exposes effects and feed boundaries, updates Unicode and palettes, and adds modes.
The pending reply change is separate. With that change, 48 of 181 curated cases, 5 of 94 seeds
and 14,390 generated cases differed before core integration. DECSTR still needs the core reset.
Both release lanes passed 1,742 tests and failed only decrqss_responses and
decrqss_largest_response on missing underline style and overline in Terminal::print_attributes.

First stack alone passed 1,685 VT unit tests in release and with slow_runtime_safety. The expanded
reference suite passed. Mode mismatches fell from 214 to 1 curated, 4,001 to 0 fuzz, 20,000 to 891
base and 10,000 to 519 wide. Sampled remaining mode differences all reduce to DECSTR. Fuzz cell
mismatches fell from 1,963 to 413. Baselines only decreased. The coordinator owns quiet speed runs.

Three concurrent landings conflicted on baseline TSVs. Refresh them with the reply change.
