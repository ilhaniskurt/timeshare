#!/bin/sh
# Run one compiled test binary COUNT times and keep the output of each failed run.
#
# Usage: loop.sh NAME COUNT TEST_BINARY [TEST_ARGS...]
#   NAME         label for the logs
#   TEST_BINARY  the test target name, e.g. cli_up, cli_dev, view_pty, e2e_sessions, ports
#   TEST_ARGS    passed to the binary, e.g. a test name filter and --exact
#
# Build the binaries first: cargo build -j 3 --workspace --all-targets
# For e2e binaries, run with TIMESHARE_E2E=1 in the environment.
#
# Failed runs: target/flaky/runs/NAME-I.log, with the load average at the start of the run.
set -u

[ $# -ge 3 ] || { echo "usage: $0 NAME COUNT TEST_BINARY [TEST_ARGS...]" >&2; exit 2; }
name=$1
count=$2
bin=$3
shift 3

root=$(git rev-parse --show-toplevel)
runs="$root/target/flaky/runs"
mkdir -p "$runs"

# Newer cargo puts test binaries in target/debug/build/<crate>/<hash>/out/, older cargo in
# target/debug/deps/. Take the newest of both.
target=$(cargo metadata --format-version 1 --no-deps 2>/dev/null |
    python3 -I -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])') || target="$root/target"
exe=$(ls -t "$target"/debug/build/*/*/out/"$bin"-* "$target"/debug/deps/"$bin"-* 2>/dev/null |
    grep -v '\.d$' | head -1)
[ -n "$exe" ] && [ -x "$exe" ] || { echo "no test binary $bin under $target/debug; build first" >&2; exit 2; }
echo "binary: $exe"

# cargo runs a test binary with its package root as the working directory. Do the same.
src=$(ls "$root"/crates/*/tests/"$bin".rs 2>/dev/null | head -1)
[ -n "$src" ] || { echo "no crates/*/tests/$bin.rs" >&2; exit 2; }
crate_dir=$(dirname "$(dirname "$src")")

pass=0
fail=0
i=1
while [ "$i" -le "$count" ]; do
    out="$runs/$name-$i.log"
    load=$(cut -d' ' -f1-3 /proc/loadavg)
    if (cd "$crate_dir" && "$exe" "$@") >"$out" 2>&1; then
        pass=$((pass + 1))
        rm -f "$out"
    else
        fail=$((fail + 1))
        echo "load at start: $load" >>"$out"
        echo "FAIL run $i (load $load): $out"
    fi
    i=$((i + 1))
done
echo "$name: pass=$pass fail=$fail"
[ "$fail" -eq 0 ]
