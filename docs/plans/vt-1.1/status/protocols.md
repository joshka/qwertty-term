# Protocols lane

## Finished

- `osc/` matches 1.1.0: 8 MiB limit on long commands, `CAN`/`SUB` cancel, unknown sequences,
  digits-only integers, OSC 99 (notifications), OSC 7501 (program status), OSC 3008 renamed to
  `HierarchicalContext` and unescaped, terminators on OSC 52.
- `apc/`: unknown sequences are captured when `unknown_max_bytes` is set. Kitty graphics bytes go
  straight to the parser, so keys are bounded and payloads over 1 MiB work.
- Links, working directories, notifications and OSC 133 values are kept as raw bytes, as upstream.
- OSC 5522 without clipboard callbacks: a read gets `EPERM` and a write gets `ENOSYS`.

Everything in this lane that can change Betamax's output or replies is done. The corpus cases are
`replies_1_1/osc_*`.

## Next, after Betamax matches

None of these can reach Betamax, which registers no clipboard, notification or drag callback and
leaves the glyph protocol off, as it is by default.

- Clipboard callbacks: serving OSC 52 and OSC 5522 reads and writes, password grants, and paste
  events (`clipboard.zig`, `paste.zig`, `kitty/clipboard_{write,response,grants}.zig`).
- Callbacks for OSC 99 and OSC 7501. Both are parsed. The stream lane has the hooks.
- Drag and drop (`dnd.zig`, `kitty/dnd*.zig`).
- The glyph protocol (`apc/glyph/`). It has never been ported.
- tmux (`tmux/`): `%output` parsing, zero-sized panes, oversized ids and restoring pane state.

`ledger/protocols.tests.tsv` lists the upstream tests for each of these.

## Decisions to justify

- Unknown OSC and APC capture is off by default, as upstream. Set `unknown_max_bytes` to turn it on.
- Three upstream tests are left out: "fixed tier does not allocate", "allocation failure falls back
  to fixed buffer" and "allocation failure while growing truncates". `Vec` does not report
  allocation failure, so there is nothing to test.
- The app also refuses OSC 5522 now. Before, it sent no reply. This lasts until it has clipboard
  callbacks; `kitty_clipboard` in `stream.rs` is the only caller to change.
- The app still gets notifications as text (`take_notification`), with invalid UTF-8 replaced,
  because it only displays them. Callbacks get the raw bytes.
- ConEmu strings (OSC 9;2 and similar), OSC 3008 and OSC 22 still replace invalid UTF-8. Nothing
  reads the first two, and mouse shape names are ASCII.
