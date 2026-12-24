# Parallel thread plan — completing the port

Authored 2026-07-10 (Fable planning pass). This directory turns the remaining port work
(`docs/roadmap.md` + `docs/feature-coverage.md`) into **parallel Claude Code threads**:
long-lived sessions, each with its own jj workspace, territory, model tier, and the full
authority to ship — write code, run gates, push branches, open and merge PRs, and keep its
status file current. Threads replace the single-orchestrator/sub-agent model for the long
tail; each thread may still spawn its own sub-agents internally.

## Thread roster

| ID  | Thread                | Model  | Wave | Territory (crates/dirs)                                  | Spec                    |
| --- | --------------------- | ------ | ---- | -------------------------------------------------------- | ----------------------- |
| T1  | Performance           | Opus   | 1    | `qwertty-term-vt` (perf), `scripts/`, `docs/benchmarks/` | `t1-perf.md`            |
| T2  | Renderer completeness | Opus   | 1    | `qwertty-term-renderer`, renderer-side of `-font`        | `t2-render.md`          |
| T4  | App polish            | Opus   | 1    | `crates/qwertty-term` (the app)                          | `t4-app-polish.md`      |
| T8  | Ops & upstream        | Sonnet | 1    | CI, `docs/upstream/`, bench upkeep, no product code      | `t8-ops-upstream.md`    |
| T3  | Config & keybinds     | Opus   | 2    | config + keybind system + option wiring (app-wide)       | `t3-config-keybinds.md` |
| T5  | VT completeness       | Opus   | 2    | `qwertty-term-vt` (features), `vt-diff`                  | `t5-vt-complete.md`     |
| T6  | Library & publish     | Sonnet | 2    | public API surface, `examples/`, crates.io releases      | `t6-library.md`         |
| T7  | Linux                 | Opus   | 3    | GTK/OpenGL/fontconfig (ADR first — parked)               | `t7-linux.md`           |

**Waves exist to keep crate ownership disjoint.** Wave 1: vt=T1, renderer=T2, app=T4.
Wave 2 (starts as Wave-1 threads drain): app=T3, vt=T5, font/library=T6. Never run two
threads that own the same crate concurrently; anything cross-crate goes through the
file-claim protocol below. 3–4 active threads max — repo contention and human attention
are the real limits, not compute.

Model rationale: Opus for anything requiring design judgment against upstream semantics
(perf forensics, Metal, Binding.zig, engine features, AppKit subtlety). Sonnet where the
spec already encodes the decisions (release mechanics, CI boilerplate, issue liaison).
Threads spawn Sonnet sub-agents for mechanical items regardless of their own tier, and may
spawn Opus sub-agents for a hard item if the thread itself is Sonnet — tier the WORK, not
the seat.

## Launching a thread

```sh
# from an EXISTING workspace checkout (never the repo root):
cd ~/local/ghostty-rs/work/josh
jj workspace add ../<id> --name <id> --revision main
cd ../<id> && claude --model <opus|sonnet>
# first message: Read docs/threads/<spec>.md and docs/threads/README.md, then begin.
```

Threads may also be spawned as Claude Code background-task sessions (chips); the session's
first action is then to create/enter its jj workspace exactly as above, regardless of the
directory it wakes up in.

The spec file is the thread's constitution. On session death/limit, relaunch the same way;
the status file + jj describe + pushed branch are the durable state — a fresh session must
be able to resume from those three alone.

## Resume protocol (the standard nudge)

When told to continue (or just "go"), run this loop — don't wait for item-by-item
direction:

1. Read your `status/<id>.md`, then skim every sibling's **Blockers** and **Inbox** lines.
2. Process your **Inbox** first — you may be someone's blocker; unblocking others is
   higher priority than your own next item.
3. Pick the top **unblocked** backlog item. If your top item is gated, drop to the next
   collision-free one — **never idle**.
4. Ship it via the PR pipeline; self-merge when the gate is green per the merge policy.
5. Update your status file (current item / last merged / blockers / inbox triaged).
6. If genuinely blocked on everything, write **who** you're waiting on in your Blockers
   line and stop — don't spin. Otherwise loop until your backlog drains.

**Who to nudge when the fleet stalls** (heuristic, for the orchestrator/human): grep the
**Blockers** line across `status/*.md`. `none` → that thread just needs the standard loop
above. A line naming another thread → nudge the **named** thread (the unblocker) with the
specific ask, not the blocked one. A red shared CI check blocks everyone — whoever owns the
failing crate fixes it first, P0. Cross-thread asks travel as **Inbox** lines in the
target's status file (append-only; the owner triages into their backlog).

## Autonomy (default posture)

Drive your backlog to done **without waiting for per-item direction** — default to action;
one "go" means "run the loop until you drain, not until the next item."

- **Decide for yourself:** implementation approach, which item is next, how to slice a PR,
  verifying upstream defaults, resolving your own rebases/divergence. Just ship them.
- **Never idle.** Finished an item → immediately take the next unblocked one. Blocked on a
  sibling → route it (Inbox line / tracking issue) and take a *different* unblocked item.
  Never sit and wait for a dependency or for another "go."
- **Escalate only genuine decisions**, and when you do, leave a note and keep moving:
  a product/scope call that's Josh's; a deviation from upstream semantics (write a PROPOSED
  ADR, continue elsewhere); an irreversible/outward-facing action beyond merging your own
  gate-green PRs — publishing, filing issues, deleting, cross-territory edits (route it).
- **Recycle yourself when context gets long** (near compaction / many turns): write a clean
  closeout in your status file and note "respawn to continue." A fresh session resumes from
  status + spec in a few KB — far cheaper than dragging a long transcript. Length, not
  count, is the token cost; keep threads scoped and recycle rather than running forever.
- **Stop only when** your backlog is genuinely drained (proper closeout) **or** everything
  remaining is a real Josh-decision (flag them, stop). Otherwise: keep going.

## Shared invariants (every thread, non-negotiable)

### jj discipline — working-copy safety in parallel workspaces (hard-won)

You share one `.jj` store with sibling thread workspaces, so your working copy can go stale
whenever another thread commits. Follow this and you never lose work:

1. **Snapshot after every batch of edits.** Run any jj command (`jj st` suffices; `jj
   describe -m "…"` is better) so your edits are captured into the working-copy commit. Once
   snapshotted, jj retains them across other threads' concurrent operations. The unsafe
   window is only between "files edited" and "next jj command" — `cargo`/`npx`/`git` do NOT
   snapshot, so run `jj st` right after an Edit/Write burst, *before* your long build/test
   gate.
2. **Don't panic on `working copy is stale`.** `jj workspace update-stale` snapshots your
   current working copy *before* replacing it — your edits are preserved in a commit, not
   discarded. Just run it. (Any older note claiming update-stale *discards* edits is wrong.)
3. **Recover via the op log, staying in jj.** If files look reverted after a reset, run `jj
   op log` to find the `snapshot working copy` operation just before the stale-update; restore
   from its commit (`jj restore --from <commit> <paths>`, or `jj op restore <op-id>` to roll
   the repo back to that point). `jj log --at-op <op> -r @` / `jj evolog -r <change>` help
   locate it; grep a unique token from your edit if needed. **Do NOT fall back to git plumbing
   or scratchpad copies — the state is already in jj.**
4. **Stay in your own workspace.** Only run jj inside your `work/<id>`; never at the repo root
   or against a sibling workspace / `work/josh`. Run jj mutations one at a time; every command
   block starts with `cd .../work/<id> &&` (shell cwd resets between commands).

Also verify commits are NON-empty after `describe` (`jj log -r @ -T 'if(empty,...)'`) and
verify lint/gate BEFORE describing, not after.

### Ship pipeline (jj → GitHub PR)

```sh
jj describe -m "<area>: <summary>"                  # after local gate passes
jj bookmark create <id>/<feature> -r @-             # or move an existing one
jj git push --bookmark <id>/<feature>    # jj >= 0.43 auto-tracks new bookmarks
gh pr create --base main --title "..." --body "...gate evidence..."
# merge policy below; after merge:
jj git fetch && jj rebase -d main ...               # rebase your line onto new main
```

- PR body MUST include the gate evidence block (see below) and the territory statement.
- **Merge policy**: a thread self-merges (`gh pr merge --rebase`) when (a) full gate is
  green locally on a rebase against current main, (b) no open PR or file-claim overlaps
  its files, (c) the PR sat visible ≥ one status-update cycle OR is urgent (crash/regression
  fix — say so). Otherwise leave the PR open and flag Josh in the status file. Josh can
  always review anything; visibility is the point of PRs, not ceremony.
- Small doc-only changes may land direct-to-main (bookmark move + push) — same gate rules
  minus tests.

### The gate (before every describe/PR)

```sh
cargo check --workspace --all-targets   # zero warnings
cargo test --workspace
cargo test -p qwertty-term-vt --release --all-targets   # release lane — NEVER skip
cargo test -p qwertty-term-vt --release --lib --features slow_runtime_safety
                        # paranoid lane (ADR 0001 integrity scans in release) —
                        # this combo caught a real release-only bug on 2026-07-11
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings
cargo run -p qwertty-term --release -- --offscreen-smoke  # + ALL app smokes if app touched
cargo test -p vt-diff            # + --features reference when engine semantics touched
npx markdownlint-cli2 <touched .md>
```

Engine semantic changes additionally require: differential corpus green against the
reference oracle, and new behavior gets a corpus case. Field-bug fixes require the missing
test CLASS, not just the fix. Perf changes require before/after numbers in the PR body.

### Territory & file claims

Your spec's territory is exclusive. For a file OUTSIDE it (e.g. wiring a config option
into another crate): add a line to your status file under `## Claims` naming file + reason
BEFORE editing, check other threads' status files for conflicting claims first, keep the
edit minimal, drop the claim when merged. Two threads wanting the same file at once:
whoever claimed first proceeds; the other queues the item and moves on.

### Status protocol

Each thread owns `docs/threads/status/<id>.md` (create on first session): a 5-line header
(current item, last merged PR, blockers, claims) + an append-only log line per session/
merge ("2026-07-11: merged #12 kitty-image slice 1; next: placements"). Update at minimum
at session start, before ending, and at every merge. Commit it with your PRs (it's in-repo
so every thread and Josh can read the whole board with one glance at the directory). Check
the other status files at session start — that's the coordination read.

### Upstream reference & provenance

Zig source for the engine at `~/local/ghostty-vt-1.1.0`, pinned to the tag `vt-1.1.0`. The other
crates were ported from `2da015cd6`, in `~/local/ghostty` (a main-build checkout for A/B lives at
`~/local/ghostty-main`). Port rule: verify semantics in source, cite `file:line` in the PR;
Zig `assert` evaluates in ReleaseSafe (never wrap side effects in `debug_assert!`); match
numeric truncation semantics exactly (see memory notes in `docs/orchestration.md`).
New analysis goes to `docs/analysis/<area>.md`, commit-stamped. The product name is
**qwertty-term** (trademark) — never introduce "ghostty" into user-facing strings, crate
names, or binary names; upstream attribution in docs/LICENSE stays.

### Escalation

Blocked > 1 session on a design call → write the decision as a mini-ADR draft in
`docs/adr/`, put PROPOSED in your status file, continue on other backlog. Never invent a
deviation from upstream semantics without an ADR. If a fix belongs to another thread's
territory: file it as a line in THEIR status file under `## Inbox`, don't fix it yourself.
