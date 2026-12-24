# Stream

The first stack landed at 78b62f4dfa32. It covers synchronous effects, render holds, feed
boundaries, controls, cancellation, modes, colors and Unicode 18. The reply stack (bc8be1b4) adds DCS,
checksums, device and size reports, terminal cursor and reset dispatch, unknown OSC/APC capture,
program status and raw OSC 133 command bytes. The harness now routes resize events
through `TerminalHandler::resize`. Snapshot owns continuation.

## Drag and drop

Local changes `runposkx`, `lqxrsvnr` and `szvxtwll` build on the shared streaming decoder `lurpvwuz`.
Hold for the coordinator's cut of the current engine, then integrate after clipboard.
Enable `EffectKind::Drop` and `EffectKind::Drag` independently, and `WritePty` for wire replies.
Hosts receive `drop_event` and `drag_event`, and call `drop_input` and `drag_input` on the handler.
The engine performs no file or network access. A confirmed drop only permits requests for indices
in its offered MIME list. Remote file and directory requests fail.

- The public types mirror `dnd.zig`. Events own their data to avoid aliasing when a callback
  responds through its handler. Nested replies are delivered when the callback returns.
- Grouped tests cover metadata, chunking, framing, both recorded Kitten conversations, data access,
  the 128-request queue, 1 MiB MIME limits, pre-sent and buffered data limits, thumbnail validation,
  registration across reset, stale replies and cancellation. They exercise the public stream path.
  The 1.1 C API has no drag and drop interface. Direct tests use frozen Zig wire expectations.
- The Rust adapter drains every decoded item immediately, as `dnd_embed.zig` does. The separate
  Zig test accumulating unread bytes across several items targets the lower-level polling API.
  Rust exposes callbacks only. The host owns bytes already delivered.

Opus review found that serving a request from another effect could lose the next request.
The fix defers delivery until that callback returns. Tests cover serving from a bell callback,
the combined thumbnail budget and ignored remote packets. All 32 initial OSC 72 tests passed. The VT
suite passed 2,564 tests in debug, release and slow_runtime_safety (two ignored). Formatting,
pinned Clippy and debug and release reference suites passed before clipboard integration.

Follow-up `kzvqtmns` also checks a reset during MIME acceptance and streaming the second item
of a two-item offer without a PTY callback. All 34 focused OSC 72 tests passed.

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

- The snapshot wrapper covers continuation. Protocols owns clipboard transactions, streaming
  base64 and secure random overrides. Graphics owns the glyph protocol.
- The upstream StringMap URL search tests concern search and click handling. There is no StringMap
  in the Rust stream. GTK codepoint indexing and SIMD UTF-8 counting are outside this engine path.
  The VT decoder has scalar and bulk differential tests.
- Core wired batched SGR updates in 008a43c6. The stream test checks resulting style counts.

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

The follow-up at d38f29e009b0 passed 2,368 active VT tests and the release reference comparison.
Zero stream differences remain across 219 curated cases, 94 seeds, the full fuzz suite, 20,000 base
and 10,000 wide cases. Routing resize through the handler fixed all 78 remaining mode 2048 replies.
The new comparisons still flag dirty rows and row IDs in other lanes. Proof measures parsing speed
after concurrent builds finish.

Follow-up probes cover origin-mode CHA, VPA, HPR and VPR, default cursor blink, mode 5522 with
and without clipboard read support and empty OSC 22 with both terminators. The follow-up passed
2,359 VT tests in release and slow_runtime_safety before the combined rebase.

Reply stack passed 2,177 engine tests in debug, release and slow_runtime_safety plus 353 app unit
tests, the app integrations, fmt, pinned Clippy, Markdown lint and the reference suite.
