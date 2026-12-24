#!/usr/bin/env bash
# Compare Betamax on two terminal engines, using recorded sessions. See README.md here.
#
#   run.sh build <betamax checkout>...            put the tool in each checkout and build it
#   run.sh record <betamax checkout> [tape]...    record sessions (default: every example tape)
#   run.sh compare <checkout A> <checkout B>      replay every session in both and compare
#
# LOGS   where sessions are kept   (default: $PWD/target/betamax-ab)
# JOBS   how many run at once      (default: 4)
set -euo pipefail

# Where a checkout that uses libghostty finds the 1.1.0 library.
reference=${GHOSTTY_VT_LIB_DIR:-$HOME/local/ghostty-vt-1.1.0/zig-out/lib}
export PKG_CONFIG_PATH=$reference/pkgconfig

here=$(cd "$(dirname "$0")" && pwd)
logs=${LOGS:-$PWD/target/betamax-ab}
jobs=${JOBS:-4}
mkdir -p "$logs"
logs=$(cd "$logs" && pwd)
tool=target/release/examples/vt_ab

build() {
    for checkout in "$@"; do
        mkdir -p "$checkout/crates/betamax-core/examples"
        cp "$here/vt_ab.rs" "$checkout/crates/betamax-core/examples/vt_ab.rs"
        (cd "$checkout" && mise exec -- cargo build --release -p betamax-core --example vt_ab)
    done
}

# Tapes that need the network, the live state of this computer, or a program built elsewhere.
skip='quick-start|btop|ratatui-diff'

record_one() {
    local name
    name=$(echo "${1%.tape}" | sed 's|^examples/||; s|/|-|g')
    # Never leave an old recording to be compared as if it were this one.
    rm -f "$logs/$name".{log,a,b}
    if timeout 120 "$tool" record "$1" "$logs/$name.part" >"$logs/$name.out" 2>&1; then
        mv "$logs/$name.part" "$logs/$name.log"
        rm "$logs/$name.out"
    else
        rm -f "$logs/$name.part"
        echo "not recorded: $1: $(head -c 400 "$logs/$name.out" | tr '\n' ' ')"
        return 1
    fi
}

compare_one() {
    local name
    name=$(basename "$1" .log)
    for side in a b; do
        local checkout=$2
        [[ $side == b ]] && checkout=$3
        if ! "$checkout/$tool" replay "$1" "$logs/$name.$side" 2>"$logs/$name.$side.err"; then
            # Without the thread number, so that the same failure can be counted once below.
            echo "FAILED  $name: $(basename "$checkout"): $(sed -n '/./{s/ ([0-9]*) / /;p;}' \
                "$logs/$name.$side.err" | head -2 | tr '\n' ' ')"
            return
        fi
        rm "$logs/$name.$side.err"
    done
    # Both files have a line for the same steps.
    awk -v name="$name" '
        NR == FNR { other[FNR] = $0; next }
        {
            steps++
            if (other[FNR] == $0) next
            split(other[FNR], a, "\t"); split($0, b, "\t")
            differ++
            if (!first) first = a[1]
            count = split(a[3], left, " "); split(b[3], right, " ")
            if (a[2] == "capture") {
                for (i = 1; i <= count; i++) if (left[i] != right[i]) {
                    sub(/=.*/, "", left[i]); kinds[left[i]]++
                }
            } else kinds[a[2]]++
        }
        END {
            if (!differ) { printf "same    %s (%d steps)\n", name, steps; exit }
            printf "DIFFERS %s: %d of %d steps, first at %s;", name, differ, steps, first
            for (kind in kinds) printf " %s %d", kind, kinds[kind]
            print ""
        }' "$logs/$name.a" "$logs/$name.b"
}
export -f record_one compare_one
export logs tool

command=${1:?build, record or compare}
shift
case $command in
build) build "$@" ;;
record)
    cd "$1"
    export BETAMAX_FEATURE_ROOT=$PWD
    shift
    if [[ $# -gt 0 ]]; then
        printf '%s\n' "$@"
    else
        find "$logs" -name '*.log' -delete
        find examples -name '*.tape' -not -path '*/fixtures/*' | grep -Ev "$skip" | sort
    fi | xargs -P "$jobs" -I{} bash -c 'record_one "$1"' _ {}
    ;;
compare)
    a=$(cd "$1" && pwd)
    b=$(cd "$2" && pwd)
    results=$(find "$logs" -name '*.log' | sort |
        xargs -P "$jobs" -I{} bash -c 'compare_one "$@"' _ {} "$a" "$b" | sort)
    grep -v '^FAILED' <<<"$results" || true
    # Engines tend to fail everywhere for one reason, so list reasons rather than sessions.
    grep '^FAILED' <<<"$results" | sed 's/^FAILED  [^:]*: //' | sort | uniq -c |
        sed 's/^ */FAILED /' || true
    echo "$(grep -c '^same' <<<"$results" || true) of $(wc -l <<<"$results" | tr -d ' ') sessions are the same"
    ! grep -qv '^same' <<<"$results"
    ;;
*) echo "unknown command $command" >&2; exit 2 ;;
esac
