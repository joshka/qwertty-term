#!/usr/bin/env python3
"""Run libghostty-rs's own tests and doctests against qwertty-term-vt-compat.

The crate's manifest leaves them out of `cargo test`, because some cannot pass yet. This makes a
copy of the manifest without that and runs everything. `conformance-pending.txt` in the crate lists
the tests that cannot pass yet. The run fails when a test outside the list fails, and when a test
on it passes and should come off.

Usage: scripts/vt_compat_conformance.py [--update]
"""

import os
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "crates/qwertty-term-vt-compat"
PENDING = CRATE / "conformance-pending.txt"
WORK = ROOT / "target/vt-compat-conformance"
RESULT = re.compile(r"^test (.+?) \.\.\. (ok|FAILED)$", re.M)


def write_manifest() -> None:
    package = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]
    text = (CRATE / "Cargo.toml").read_text()
    text = re.sub(r"^(test|doctest) = false\n", "", text, flags=re.M)
    text = re.sub(r"^(\w+)\.workspace = true$", lambda m: f'{m[1]} = "{package[m[1]]}"', text, flags=re.M)
    text = text.replace('path = "../', f'path = "{CRATE.parent}/')
    text = text.replace("[lib]\n", f'[lib]\npath = "{CRATE}/src/lib.rs"\n')
    text = re.sub(r'(\[\[test\]\]\nname = "(\w+)"\n)', rf'\1path = "{CRATE}/tests/\2.rs"\n', text)
    WORK.mkdir(parents=True, exist_ok=True)
    (WORK / "Cargo.toml").write_text(text + "\n[workspace]\n")
    shutil.copy(CRATE / "build.rs", WORK)
    shutil.copy(ROOT / "Cargo.lock", WORK)


def main() -> int:
    write_manifest()
    out = subprocess.run(
        ["cargo", "test", "--offline", "--features", "extra,log,png,tracing", "--no-fail-fast"],
        cwd=WORK,
        env=os.environ | {"CARGO_TARGET_DIR": str(ROOT / "target")},
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    ).stdout
    # Line numbers move when the source is updated, so name a doctest by its item and position.
    results: dict[str, str] = {}
    line = lambda result: int((re.search(r"\(line (\d+)\)", result[0]) or [0, 0])[1])
    # Doctests finish in any order.
    for name, status in sorted(RESULT.findall(out), key=line):
        name = re.sub(r"^\S*/qwertty-term-vt-compat/", "", name)
        base = re.sub(r" \(line \d+\)", "", name)
        key, n = base, 2
        while key in results:
            key, n = f"{base} #{n}", n + 1
        results[key] = status
    # The unit tests, three integration tests and the doctests, which rustdoc may run in groups.
    if len(re.findall(r"^test result:", out, re.M)) < 5:
        sys.exit(f"a test binary did not run:\n{out[-4000:]}")

    failed = {name for name, status in results.items() if status == "FAILED"}
    print(f"{len(results) - len(failed)} passed, {len(failed)} failed")
    lines = PENDING.read_text().splitlines()
    pending = {line for line in lines if line and line[0] != "#"}
    if "--update" in sys.argv[1:]:
        kept = [line for line in lines if not line or line[0] == "#" or line in failed]
        new = [f"# No reason given yet: {name}\n{name}\n" for name in sorted(failed - pending)]
        PENDING.write_text("\n".join(new + kept) + "\n")
        return 0
    for name in sorted(failed - pending):
        print(f"unexpected failure: {name}")
    for name in sorted(pending - failed):
        print(f"no longer fails, remove it from {PENDING.name}: {name}")
    return int(failed != pending)


if __name__ == "__main__":
    sys.exit(main())
