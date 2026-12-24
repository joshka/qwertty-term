#!/usr/bin/env bash
# Land the current jj workspace's changes on the shared `vt-1.1` integration branch.
#
# Run it from your own work/<name> checkout with your change(s) described and @ empty on top.
# Run the lane checks first (docs/plans/vt-1.1/README.md); this rebases onto whatever landed since,
# re-checks the combination, and pushes. One landing runs at a time; others wait their turn.
set -euo pipefail

root=$(jj workspace root)
cd "$root"
lock="$root/../.vt-1.1-land.lock"

if [[ $(jj log --no-graph -r @ -T 'if(empty, "empty", "full")') != empty ]]; then
  echo "error: @ has changes; describe it, then run: jj new" >&2
  exit 1
fi

waited=0
until mkdir "$lock" 2>/dev/null; do
  if ((waited % 60 == 0)); then
    echo "waiting for: $(cat "$lock/owner" 2>/dev/null || echo unknown)" >&2
  fi
  sleep 5
  waited=$((waited + 5))
done
trap 'rm -f "$lock/owner"; rmdir "$lock"' EXIT
echo "$root pid $$ since $(date +%H:%M:%S)" >"$lock/owner"

jj git fetch
jj rebase -b @ -d vt-1.1@origin
stack='vt-1.1@origin..@-'
if [[ -z $(jj log --no-graph -r "$stack" -T 'commit_id.short() ++ " "') ]]; then
  echo "nothing to land" >&2
  exit 1
fi
if [[ -n $(jj log --no-graph -r "($stack) & (conflicts() | description(exact:\"\") | empty())" \
  -T 'commit_id.short() ++ " "') ]]; then
  echo "error: the stack has a conflicted, undescribed or empty commit; fix it and rerun" >&2
  jj log -r "$stack"
  exit 1
fi

# Documents and scripts cannot break the build, so do not hold the lock for one.
code=$(jj diff --from 'vt-1.1@origin' --to @- --name-only | sed -E '/^(docs|scripts)\//d')
if [[ -n $code ]]; then
  cargo fmt --all -- --check
  cargo check --workspace --all-targets
  cargo test -p qwertty-term-vt --lib
  cargo test -p vt-diff
  # Fails for a difference from libghostty-vt that is not in crates/vt-diff/baseline/, and lowers
  # the baseline for the ones that were fixed. Only this script does that, so lanes never conflict
  # on it.
  if ! VT_DIFF_UPDATE=1 cargo test -p vt-diff --release --features reference; then
    jj restore crates/vt-diff/baseline
    exit 1
  fi
fi
if [[ $(jj log --no-graph -r @ -T 'if(empty, "empty", "full")') != empty ]]; then
  jj describe -m "vt-diff: lower the known differences"
  jj new
fi

jj bookmark set vt-1.1 -r @-
jj git push --bookmark vt-1.1
jj log --no-graph -r 'vt-1.1' -T '"landed " ++ commit_id.short() ++ " " ++ description.first_line() ++ "\n"'
