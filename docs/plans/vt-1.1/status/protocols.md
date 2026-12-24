# Protocols lane

## Finished

- `osc/` matches 1.1.0: 8 MiB limit on long commands, `CAN`/`SUB` cancel, unknown sequences,
  digits-only integers, OSC 99 (notifications), OSC 7501 (program status), OSC 3008 renamed to
  `HierarchicalContext` and unescaped, terminators on OSC 52.
- `apc/`: unknown sequences are captured when `unknown_max_bytes` is set. Kitty graphics bytes go
  straight to the parser, so keys are bounded and payloads over 1 MiB work.
- Links, working directories, notifications, OSC 133 values, ConEmu strings (OSC 9), mouse shape
  names (OSC 22), OSC 99 and OSC 3008 metadata, and OSC 7501 reports are kept as raw bytes, as
  upstream.
- Clipboard: OSC 52 and OSC 5522 reads and writes through the `clipboard_read` and
  `clipboard_write` callbacks, passwords that skip the permission prompt, a size limit, and
  `TerminalHandler::paste` with Kitty paste events (`clipboard.rs`, `paste.rs`,
  `kitty/clipboard/`, `stream/clipboard.rs`). Without a callback, OSC 52 is ignored, and OSC 5522
  replies `EPERM` to a read and `ENOSYS` to a write.
- OSC 99 notifications reach the optional `kitty_notification` callback, which Josh asked for. 1.1.0
  has none: it parses the notification and drops it. The engine passes on each sequence as sent and
  never replies. Joining chunks and answering queries are up to the embedder.
- OSC 7501 reports, queries and the clear on a full reset reach the `program_status` callback.

Everything in this lane that can change Betamax's output or replies is done. The corpus cases are
`replies_1_1/osc_*`.

## Next

Nothing. The api lane adds the libghostty-rs side of the clipboard, and proof adds it to the
comparison. Drag and drop moved to stream, the glyph protocol to graphics, and tmux to output.

## Decisions to justify

- Unknown OSC and APC capture is off by default, as upstream. Set `unknown_max_bytes` to turn it on.
- Three upstream tests are left out: "fixed tier does not allocate", "allocation failure falls back
  to fixed buffer" and "allocation failure while growing truncates". `Vec` does not report
  allocation failure, so there is nothing to test.
- The app refuses OSC 5522, where it used to send no reply. It still takes OSC 52 writes from
  `take_clipboard`. It gets the rest by registering the clipboard callbacks.
- A reply to a clipboard read is sent after the callback returns, not from inside the reply call as
  in 1.1.0. The bytes and their order are the same. It keeps `write_pty` from running while the
  embedder's callback is still borrowed.
- `qwertty-term-vt` now depends on `qwertty-term-input`, so that the rule for unsafe pastes exists
  once, and on `getrandom` for one-time passwords. On platforms other than Unix and Windows, an
  embedder has to call `set_random_source`, or paste events fail.
- Upstream tests about failed allocations, and about freeing a write on exit, are left out. Rust
  handles both.
- OSC 66 text that is not UTF-8 is rejected by the standalone OSC parser. 1.1.0 accepts it.
- The app still gets notifications as text (`take_notification`), with invalid UTF-8 replaced,
  because it only displays them. Callbacks get the raw bytes.
- API breaks since `main` that need a release note: `osc::Command` now has bytes instead of text in
  `MouseShape` and the `Conemu*` strings, and `HierarchicalContext::metadata` (OSC 3008, once
  `ContextSignal`) is bytes too. `stream::Handler::clipboard` has a `terminator` argument.
