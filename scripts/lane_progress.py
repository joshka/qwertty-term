#!/usr/bin/env python3
"""Print a Markdown progress table for the vt-1.1 lanes. Read-only; safe to run at any time.

"Landed" counts commits on `vt-1.1` that touch files the lane owns, whoever wrote them;
"waiting" is what the lane's workspace has on top of the branch.
"""

import json
import re
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORK = ROOT.parent
VT = "crates/qwertty-term-vt/src/"
LANES = {
    "memory": [VT + "page/", VT + "pagelist/"],
    "core": [VT + "terminal/", VT + "screen/"],
    "stream": [VT + "stream", VT + "parser/", VT + "modes.rs", VT + "color/", VT + "unicode/"],
    "graphics": [VT + "kitty/"],
    "protocols": [VT + "osc/", VT + "apc/", VT + "dcs.rs", VT + "tmux/"],
    "output": [VT + "formatter", VT + "search/", VT + "render/", VT + "snapshot.rs"],
    "snapshot": [VT + "snapshot_format/"],
    "api": ["crates/qwertty-term-vt-compat/"],
    "proof": ["crates/vt-diff/", "docs/benchmarks/"],
    "cleanup": ["crates/qwertty-term-input/", "crates/qwertty-term-sprite/"],
}
STORE = subprocess.run(["jj", "--ignore-working-copy", "-R", str(ROOT), "git", "root"],
                       capture_output=True, text=True, check=True).stdout.strip()
SKIP = {"target", ".jj", ".git", "node_modules"}


def git(*args):
    run = subprocess.run(["git", f"--git-dir={STORE}", *args], capture_output=True, text=True)
    if run.returncode:
        raise SystemExit(f"error: git {' '.join(args[:3])}: {run.stderr.strip()}")
    return run.stdout


def commit(revset):
    run = subprocess.run(["jj", "--ignore-working-copy", "-R", str(ROOT), "log", "--no-graph",
                          "-r", revset, "-T", "commit_id"], capture_output=True, text=True)
    if run.returncode:
        raise SystemExit(f"error: jj log -r {revset}: {run.stderr.strip()}")
    return run.stdout.strip()


def sizes(diff):
    added = removed = tests = 0
    for line in diff.splitlines():
        if line.startswith("+") and not line.startswith("+++"):
            added += 1
            tests += bool(re.match(r"\+\s*#\[test\]", line))
        elif line.startswith("-") and not line.startswith("---"):
            removed += 1
    return added, removed, tests


def last_edit(path):
    newest = 0
    for directory, names, files in path.walk():
        names[:] = [n for n in names if n not in SKIP]
        for name in files:
            try:
                newest = max(newest, (directory / name).stat().st_mtime)
            except OSError:
                pass
    return f"{int((time.time() - newest) / 60)} min ago" if newest else "?"


links_file = WORK / ".vt-1.1-lane-links.json"  # optional, local only
links = json.loads(links_file.read_text()) if links_file.exists() else {}
branch = commit("vt-1.1@origin")
main = commit("main@origin")
print(f"Branch `vt-1.1` is {git('rev-list', '--count', f'{main}..{branch}').strip()} commits "
      f"ahead of main at {branch[:8]}. Time: {time.strftime('%H:%M')}\n")
print("| Lane | Commits landed | Waiting to land | Tests landed | Tests waiting | Last edit |")
print("| --- | --- | --- | --- | --- | --- |")
for lane, paths in LANES.items():
    paths = [f":(glob){p}**" if p.endswith("/") else f":(glob){p}*" for p in paths]
    landed = git("rev-list", "--count", f"{main}..{branch}", "--", *paths).strip()
    _, _, tests_in = sizes(git("diff", main, branch, "--", *paths))
    head = commit(f"vt-{lane}@")
    base = git("merge-base", branch, head).strip()
    plus, minus, tests_out = sizes(git("diff", base, head, "--", ":(glob)**/*.rs"))
    waiting = f"+{plus:,} / -{minus:,}"
    name = f"[{lane}]({links[lane]})" if lane in links else lane
    print(f"| {name} | {landed} | {waiting} | {tests_in} | {tests_out} | "
          f"{last_edit(WORK / f'vt-{lane}')} |")

print("\nLatest landings:\n")
print(git("log", "-8", "--format=- %h %s (%cr)", f"{main}..{branch}") or "none")
names = {"cleanup": ("cleanup", "input")}
for lane in LANES:
    found = [base / "docs/plans/vt-1.1/status" / f"{name}.md"
             for base in (WORK / f"vt-{lane}", ROOT) for name in names.get(lane, (lane,))]
    text = next((f.read_text() for f in found if f.exists()), "no status yet")
    print(f"\n--- {lane} status\n{text if len(text) < 1100 else text[:1100] + ' [cut]'}")
