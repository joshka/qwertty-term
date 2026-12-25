# Rust ports of Ghostty

The [README](../README.md#other-rust-ports-of-ghostty) lists other Rust ports of Ghostty and their
size. This page says how that was measured. What a project covers and which Ghostty it follows come
from its own files. We haven't built or tested the other projects.

## Measured commits

Lines on 2026-12-25, at the newest commit of each default branch:

| Project                                                                         | Commit                                                                                              | Files | Code    | Tests   | Generated |
| ------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ----: | ------: | ------: | --------: |
| [qwertty-term](https://github.com/joshka/qwertty-term)                          | [`0f2624c`](https://github.com/joshka/qwertty-term/commit/0f2624c653bc)                             | 600   | 118,192 | 90,645  | 7,817     |
| [AirelyDev/rustty](https://github.com/AirelyDev/rustty)                         | [`37fbe6b`](https://github.com/AirelyDev/rustty/commit/37fbe6b)                                     | 1,232 | 265,905 | 239,005 | 7,165     |
| [autistic-computer/ghostty-rs](https://github.com/autistic-computer/ghostty-rs) | [`a052fdd`](https://github.com/autistic-computer/ghostty-rs/commit/a052fdd)                         | 769   | 183,379 | 106,402 | 27,106    |
| [ddidderr/ghostty-rs](https://github.com/ddidderr/ghostty-rs)                   | [`c7b3166`](https://github.com/ddidderr/ghostty-rs/commit/c7b3166)                                  | 573   | 118,955 | 64,519  | 3,319     |
| [hakergeniusz/libphantom](https://github.com/hakergeniusz/libphantom)           | [`5962ae7`](https://github.com/hakergeniusz/libphantom/commit/5962ae7)                              | 450   | 69,288  | 43,813  | 3,112     |
| [lassejlv/rustty](https://github.com/lassejlv/rustty)                           | [`2744800`](https://github.com/lassejlv/rustty/commit/2744800)                                      | 769   | 181,474 | 104,504 | 27,106    |
| [Ghostty](https://github.com/ghostty-org/ghostty) (Zig)                         | [`44d45fd`](https://github.com/ghostty-org/ghostty/commit/44d45fd828674ec65077366c9aa725a7e4741c71) | 846   | 170,579 | 122,035 | 2,356     |

qwertty-term was measured on the branch that added this page's README section.

## Rules

[`scripts/count_port_lines.py`](../scripts/count_port_lines.py) applies the same rules to each
checkout:

- It counts Rust, or Zig for Ghostty itself. Swift, C, shaders and scripts are left out.
- Blank lines and comments, including doc comments, don't count.
- Tests are `#[test]` functions, `#[cfg(test)]` items and Zig `test` blocks, and everything in
  `test`, `tests`, `benches` and `fuzz` directories or in files named like `foo_test.rs`.
- Generated files are counted apart, and aren't in the README. These are Unicode and Nerd Font
  tables, C bindings and embedded text. The script lists them.
- `vendor` directories and hidden directories are skipped.

To measure again, clone the projects and run:

```sh
python3 -I scripts/count_port_lines.py path/to/checkout path/to/another
```

## Reading the numbers

- autistic-computer/ghostty-rs [started from](https://github.com/autistic-computer/ghostty-rs/blob/a052fdd/NOTICE.md)
  lassejlv/rustty, so most of their code is the same.
- Our macOS app is in Rust, so it counts. The other projects that run on macOS use Ghostty's Swift
  app, which doesn't.
- Some projects replace a C or Zig library with their own Rust, and others use a crate. That changes
  the size, but not what the terminal can do.
- Tools for comparing with Ghostty, and prototypes, count as code unless they are in a test
  directory.
