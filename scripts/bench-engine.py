#!/usr/bin/env python3
"""Compare the speed of this engine with libghostty 1.1.0, without opening a window.

Makes the input with vtebench's own benchmark scripts, and feeds the same bytes to both engines.
This measures only the engines: no PTY, no drawing. See docs/benchmarks/engine.md.

    scripts/bench-engine.py [--rounds 15] [--lib-dir DIR]

Needs the static library of libghostty (see crates/vt-diff/README.md) and a vtebench checkout, which
scripts/bench-vtebench.sh clones. Set VTEBENCH_DIR if it isn't beside this workspace.
"""

import argparse
import fcntl
import os
import pty
import struct
import subprocess
import sys
import termios
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def fixed_copy(source: Path, target: Path) -> None:
    """Copy the benchmarks. On macOS 26, `ps` pads the tty name, so they can't read the size."""
    old, new = "$(ps -o tty= -p $$)", "$(ps -o tty= -p $$ | tr -d ' ')"
    for path in source.glob("*/*"):
        copy = target / path.relative_to(source)
        copy.parent.mkdir(parents=True, exist_ok=True)
        copy.write_bytes(path.read_bytes().replace(old.encode(), new.encode()))
        copy.chmod(0o755)


def generate(benchmarks: Path, out: Path) -> None:
    """Run each script once in a hidden 80x24 terminal, and keep what it prints."""

    def run(script: Path) -> str:
        done = subprocess.run([script], capture_output=True)
        (out / f"{script.parent.name}.{script.name}").write_bytes(done.stdout)
        return done.stderr.decode()

    scripts = [p for p in benchmarks.glob("*/*") if p.name in ("setup", "benchmark")]
    pid, fd = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
        os.environ["TERM"] = "xterm-256color"
        with ThreadPoolExecutor(4) as pool:
            errors = "".join(pool.map(run, scripts))
        print(errors, end="", flush=True)
        os._exit(1 if errors else 0)
    output = b""
    while True:
        try:
            data = os.read(fd, 65536)
        except OSError:
            break
        if not data:
            break
        output += data
    if os.waitpid(pid, 0)[1] != 0:
        sys.exit(f"a benchmark script failed:\n{output.decode()}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--rounds", type=int, default=15)
    parser.add_argument("--lib-dir", default=Path.home() / "local/ghostty-vt-1.1.0/zig-out/lib")
    parser.add_argument("--only-copy", type=Path, help="only write the fixed benchmarks here")
    args = parser.parse_args()

    vtebench = Path(os.environ.get("VTEBENCH_DIR", ROOT.parent / "vtebench-upstream"))
    if not (vtebench / "benchmarks").is_dir():
        sys.exit(f"no vtebench checkout at {vtebench}")
    if args.only_copy:
        fixed_copy(vtebench / "benchmarks", args.only_copy)
        return
    work = ROOT / "target/engine-bench"
    (work / "input").mkdir(parents=True, exist_ok=True)
    fixed_copy(vtebench / "benchmarks", work / "benchmarks")
    generate(work / "benchmarks", work / "input")

    target = ROOT / "target/ref"
    env = os.environ | {
        "GHOSTTY_VT_LIB_DIR": str(args.lib_dir),
        "CARGO_TARGET_DIR": str(target),
        "ROUNDS": str(args.rounds),
    }
    build = "cargo build --quiet -p vt-diff --release --features reference --example engine_bench"
    subprocess.run(build.split(), cwd=ROOT, env=env, check=True)
    print("load:", *(f"{n:.1f}" for n in os.getloadavg()), file=sys.stderr)
    subprocess.run([target / "release/examples/engine_bench", work / "input"], env=env, check=True)


if __name__ == "__main__":
    main()
