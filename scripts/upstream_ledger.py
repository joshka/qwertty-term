#!/usr/bin/env python3
"""Count and track the upstream work between two Ghostty revisions.

Every non-merge upstream commit, and every Zig test that is new or changed, is assigned to
exactly one lane. Each lane has two TSV files so that parallel work never edits the same file:

    docs/plans/vt-1.1/ledger/<lane>.commits.tsv   status  sha  date  churn  also  subject  evidence
    docs/plans/vt-1.1/ledger/<lane>.tests.tsv     status  kind  file  test  evidence

`status` is one of todo, done, na, later. Anything but `todo` needs `evidence`.

    scripts/upstream_ledger.py generate   # add missing rows; keeps existing status and evidence
    scripts/upstream_ledger.py report     # progress table
    scripts/upstream_ledger.py check      # exit 1 on a bad, missing or duplicated row
    scripts/upstream_ledger.py check --complete   # also exit 1 while any row is todo
"""

import csv
import os
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

BASE = "77190bd02"
HEAD = "vt-1.1.0"
UPSTREAM = Path(
    os.environ.get("GHOSTTY_SRC", Path.home() / "local/ghostty-vt-1.1.0")
)
LEDGER = Path(__file__).resolve().parent.parent / "docs/plans/vt-1.1/ledger"
STATUSES = {"todo", "done", "na", "later"}

# First match wins. Paths are relative to the upstream root.
RULES = [
    ("graphics", r"src/terminal/kitty/(graphics|windows)"),
    ("protocols", r"src/terminal/kitty/(clipboard|dnd)"),
    ("protocols", r"src/terminal/(osc|dcs|apc|tmux)(/|\.zig)"),
    ("protocols", r"src/terminal/(clipboard|paste|dnd)\.zig"),
    ("output", r"src/terminal/(render|formatter|highlight|search)(/|\.zig)"),
    ("snapshot", r"src/terminal/(snapshot/|stream_continuation\.zig)"),
    ("api", r"src/terminal/(c/|lib|main\.zig|build_options)"),
    (
        "memory",
        r"src/terminal/(PageList|page|hash_map|ref_counted_set|bitmap_allocator|size|mem"
        r"|compress|style|hyperlink|point|fraction)(/|\.zig)",
    ),
    ("memory", r"src/datastruct/"),
    ("core", r"src/terminal/(Terminal|Screen|ScreenSet|Selection\w*|Tabstops)\.zig"),
    ("stream", r"src/terminal/"),
    ("stream", r"src/(unicode|simd)/"),
    ("input", r"src/input(/|\.zig)"),
    ("api", r"(include/ghostty/vt|src/lib/|src/lib_vt\.zig|test/abi/|example/)"),
    ("sprite", r"src/font/sprite"),
    ("app", r"src/(termio|renderer|font|config|shell-integration|os|cli|synthetic)(/|\.zig)"),
    ("app", r"src/(Surface|App|apprt|Command|pty|main|global|surface_mouse)[^/]*\.zig"),
    ("app", r"src/(apprt|a11y|benchmark|crash|terminfo|inspector)/"),
    ("app", r"macos/"),
]
LANES = [
    "memory", "core", "stream", "graphics", "protocols", "output", "snapshot",
    "api", "input", "sprite", "app", "none",
]  # fmt: skip
COMMIT_FIELDS = ["status", "sha", "date", "churn", "also", "subject", "evidence"]
TEST_FIELDS = ["status", "kind", "file", "test", "evidence"]


def git(*args):
    return subprocess.run(
        ["git", "-C", str(UPSTREAM), *args], check=True, capture_output=True, text=True
    ).stdout


def lane_for(path):
    for lane, pattern in RULES:
        if re.match(pattern, path):
            return lane
    return "none"


def commits():
    log = git(
        "log", "--no-merges", "--reverse", "--no-renames", "--numstat",
        "--format=%x01%h%x00%cs%x00%s", f"{BASE}..{HEAD}",
    )  # fmt: skip
    for entry in log.split("\x01")[1:]:
        header, *stats = entry.strip("\n").split("\n")
        sha, date, subject = header.split("\0")
        churn = Counter()
        for line in filter(None, stats):
            added, deleted, path = line.split("\t")
            lines = sum(int(n) for n in (added, deleted) if n != "-")
            churn[lane_for(path)] += max(lines, 1)
        # The lane is where most of the change is, but a commit that touches any ported
        # code never lands in `none`.
        ported = {k: v for k, v in churn.items() if k != "none"}
        ranked = sorted(ported, key=lambda k: (-ported[k], LANES.index(k)))
        lane = ranked[0] if ranked else "none"
        yield lane, {
            "status": "na" if lane == "none" else "todo",
            "sha": sha,
            "date": date,
            "churn": str(sum(ported.values())),
            "also": ",".join(ranked[1:]),
            "subject": subject.replace("\t", " "),
            "evidence": "touches no ported code" if lane == "none" else "",
        }


TEST = re.compile(r'^(\s*)test\s+(?:"((?:[^"\\]|\\.)*)"|(\w+))\s*\{(.*?)^\1\}', re.M | re.S)


# Zig 0.17 and API plumbing that rewrote test bodies without changing what they check.
PLUMBING = [
    (r"const (?:io|io_impl|alloc)(?:: [\w.]+)? = [\w.]+;", ""),
    (r"\b(?:testing|std\.testing|tl)\.io\b,?", ""),
    (r"\b(?:io_impl|io),", ""),
    (r"\bstd\.testing\b", "testing"),
    (r"\btesting\.allocator\b", "alloc"),
    (r"max_scrollback_bytes", "max_scrollback"),
    (r"\.codepoint = \.\{ \.data = ((?:[^{}()]|\([^()]*\))+?) \}", r".codepoint = \1"),
    (r"codepoint\.data\b", "codepoint"),
    (r"&?([\w.?]+)\.(?:data|page\(\))(?=[.;,)])", r"\1.PAGE"),
    (r"\.PAGE\.capacity\b|\.capacity\(\)", ".capacity"),
    (r"\.initAlloc\(alloc, (.+?)\);", r".init(.{ .allocator = alloc, .handler = \1 });"),
    (r"= \.init\(\.\{\}\);", "= .init(.{ .handler = .{} });"),
    (r"init\(alloc, \.\{ \.cols = (\w+), \.rows = (\w+) \}\)", r"init(alloc, \1, \2, null)"),
    (
        r"init\(alloc, \.\{ \.cols = (\w+), \.rows = (\w+), \.max_size = (\w+) \}\)",
        r"init(alloc, \1, \2, \3)",
    ),
    (r"\bstd\.ArrayList\(Pin\) = \.empty", "PinMap.Map = .empty"),
    (r"pin_map\.items\.len|pin_map\.count\(\)", "pin_map.LEN"),
    (r"@(?:intFromEnum|backingInt)\b", "@ENUMINT"),
    (r"@(?:enumFromInt|fromBackingInt)\b", "@INTENUM"),
    (r"\[:0\]const u8", "[]const u8"),
    (r"\bstd\.(?:fmt\.bufPrint|mem\.print)", "PRINT"),
    (r"\.init(Empty|Full)\b", lambda m: ".(" + m[1].lower() + ")"),
    (r"//[^\n]*", ""),
]


def normalize(body):
    for pattern, replacement in PLUMBING:
        body = re.sub(pattern, replacement, body)
    return re.sub(r"[\s,]+", "", body)


def tests_at(rev, path):
    try:
        source = git("show", f"{rev}:{path}")
    except subprocess.CalledProcessError:
        return {}
    found, seen = {}, Counter()
    for match in TEST.finditer(source):
        name = match[2] or match[3]
        seen[name] += 1
        key = name if seen[name] == 1 else f"{name} (#{seen[name]})"
        found[key] = normalize(match[4])
    return found


def tests():
    changed = git("diff", "--name-only", "--no-renames", BASE, HEAD, "--", "src").split("\n")
    for path in changed:
        lane = lane_for(path)
        if not path.endswith(".zig") or lane == "none":
            continue
        old, new = tests_at(BASE, path), tests_at(HEAD, path)
        for name, body in new.items():
            if old.get(name) == body:
                continue  # Same test, apart from plumbing.
            yield lane, {
                "status": "todo",
                "kind": "changed" if name in old else "new",
                "file": path.removeprefix("src/"),
                "test": name.replace("\t", " "),
                "evidence": "",
            }


def read(path):
    if not path.exists():
        return []
    with path.open(newline="") as f:
        return list(csv.DictReader(f, delimiter="\t", quoting=csv.QUOTE_NONE))


def write(path, fields, rows):
    with path.open("w", newline="") as f:
        f.write("\t".join(fields) + "\n")
        for row in rows:
            f.write("\t".join(row[k] for k in fields) + "\n")


KINDS = {
    "commits": (COMMIT_FIELDS, lambda r: r["sha"], commits),
    "tests": (TEST_FIELDS, lambda r: (r["file"], r["test"]), tests),
}


def load(kind):
    return {lane: read(LEDGER / f"{lane}.{kind}.tsv") for lane in LANES}


def generate():
    for kind, (fields, key, source) in KINDS.items():
        # Rows moved by hand to another lane stay there.
        known = {key(row): (lane, row) for lane, rows in load(kind).items() for row in rows}
        out = defaultdict(list)
        for lane, row in source():
            if key(row) in known:
                lane, old = known[key(row)]
                row = row | {"status": old["status"], "evidence": old["evidence"]}
            out[lane].append(row)
        for lane, rows in out.items():
            write(LEDGER / f"{lane}.{kind}.tsv", fields, rows)


def report():
    for kind in KINDS:
        print(f"\n{kind:<10} {'total':>6} {'done':>6} {'na':>6} {'later':>6} {'todo':>6}")
        total = Counter()
        for lane, rows in load(kind).items():
            count = Counter(r["status"] for r in rows)
            total += count
            if rows:
                print(f"{lane:<10} {len(rows):>6} " + cells(count))
        print(f"{'all':<10} {sum(total.values()):>6} " + cells(total))


def cells(count):
    return " ".join(f"{count[s]:>6}" for s in ("done", "na", "later", "todo"))


def check(complete):
    problems = []
    for kind, (_, key, source) in KINDS.items():
        seen = Counter()
        for lane, rows in load(kind).items():
            for row in rows:
                where = f"{lane}.{kind}: {key(row)}"
                seen[key(row)] += 1
                if row["status"] not in STATUSES:
                    problems.append(f"{where}: unknown status {row['status']!r}")
                elif row["status"] != "todo" and not row["evidence"]:
                    problems.append(f"{where}: {row['status']} without evidence")
                elif complete and row["status"] == "todo":
                    problems.append(f"{where}: still todo")
        problems += [f"{kind}: {k} appears {n} times" for k, n in seen.items() if n > 1]
        problems += [f"{kind}: {key(r)} missing" for _, r in source() if key(r) not in seen]
    print("\n".join(problems) or "ledger ok")
    return bool(problems)


if __name__ == "__main__":
    command = sys.argv[1] if len(sys.argv) > 1 else ""
    if command == "generate":
        generate()
        report()
    elif command == "report":
        report()
    elif command == "check":
        sys.exit(check("--complete" in sys.argv))
    else:
        sys.exit(__doc__)
