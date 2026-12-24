# Protocols lane

## Finished

- `osc/` matches 1.1.0: 8 MiB limit on long commands, `CAN`/`SUB` cancel, unknown sequences,
  digits-only integers, OSC 99 (notifications), OSC 7501 (program status), OSC 3008 renamed to
  `HierarchicalContext` and unescaped, terminators on OSC 52.
- `apc/`: unknown sequences are captured when `unknown_max_bytes` is set.

## Next

- OSC 52 and OSC 5522 replies, and paste, as far as Betamax can see them.

## Decisions to justify

- Unknown OSC and APC capture is off by default, as upstream. Set `unknown_max_bytes` to turn it on.
- Three upstream tests are not ported: "fixed tier does not allocate", "allocation failure falls
  back to fixed buffer" and "allocation failure while growing truncates". Rust's `Vec` does not
  report allocation failure, so there is nothing to test.
