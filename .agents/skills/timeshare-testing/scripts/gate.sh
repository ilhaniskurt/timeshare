#!/bin/sh
# The local gate: what CI checks, at limited parallelism, with all output in one log.
#
# Usage: gate.sh [--e2e] [--release] [--jobs N]   (default N=3)
#
# Runs, with --locked as CI does: cargo fmt --check, clippy -D warnings, cargo nextest
# (profile ci), cargo deny check, typos. --e2e adds the e2e tests, --release adds the release
# clippy that CI also runs. Coverage is not part of the gate (scripts/coverage.sh). A missing tool (cargo-deny, typos) is reported as
# SKIPPED, not as a pass. Full output: target/gate.log. Prints one line per step.
set -u

root=$(git rev-parse --show-toplevel)
cd "$root" || exit 2
jobs=3
e2e=0
release=0
while [ $# -gt 0 ]; do
    case "$1" in
        --e2e) e2e=1 ;;
        --release) release=1 ;;
        --jobs) jobs=$2; shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done

mkdir -p target
log=target/gate.log
: >"$log"
failed=0

step() {
    label=$1
    shift
    echo "=== $label: $*" >>"$log"
    if "$@" >>"$log" 2>&1; then
        echo "ok      $label"
    else
        echo "FAILED  $label (see $log)"
        failed=1
    fi
}

optional() {
    tool=$1
    label=$2
    shift 2
    if command -v "$tool" >/dev/null 2>&1; then
        step "$label" "$@"
    else
        echo "SKIPPED $label ($tool is not installed)"
    fi
}

step fmt cargo fmt --check
step clippy cargo clippy -j "$jobs" --workspace --all-targets --locked -- -D warnings
if [ "$release" = 1 ]; then
    step clippy-release cargo clippy -j "$jobs" --workspace --all-targets --release --locked -- -D warnings
fi
# In nextest, -j is --test-threads. --build-jobs limits the compile.
step tests cargo nextest run --build-jobs "$jobs" -j "$jobs" --workspace --locked --profile ci
if [ "$e2e" = 1 ]; then
    [ -d fixtures/vite-min/node_modules ] || step npm-ci npm ci --prefix fixtures/vite-min
    step e2e env TIMESHARE_E2E=1 cargo nextest run --build-jobs "$jobs" -j "$jobs" \
        -p timeshare-cli --locked --profile ci -E 'binary(/^e2e_/)'
fi
optional cargo-deny deny cargo deny check
optional typos typos typos

grep -E '^(FAIL|        FAIL|error(\[|:))' "$log" | head -20
exit "$failed"
