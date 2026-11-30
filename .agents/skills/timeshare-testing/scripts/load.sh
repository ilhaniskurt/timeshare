#!/bin/sh
# Background CPU load for flaky-test hunting: clean workspace builds into a scratch target
# dir, again and again, until stopped.
#
# Usage: load.sh start [JOBS]   (default JOBS=6; prints the pid)
#        load.sh stop           (the loop ends after the current build)
#        load.sh status
#
# Files: target/flaky/loadtarget (scratch build, several GB), target/flaky/load.log,
#        target/flaky/stop-load (the stop marker).
set -eu

root=$(git rev-parse --show-toplevel)
dir="$root/target/flaky"
mkdir -p "$dir"

case "${1:-}" in
    start)
        jobs=${2:-6}
        rm -f "$dir/stop-load"
        (
            while [ ! -e "$dir/stop-load" ]; do
                rm -rf "$dir/loadtarget"
                CARGO_TARGET_DIR="$dir/loadtarget" nice -n 10 \
                    cargo build -j "$jobs" --workspace --all-targets >"$dir/load.log" 2>&1 || true
            done
        ) </dev/null >/dev/null 2>&1 &
        echo "load started (pid $!); stop with: $0 stop"
        ;;
    stop)
        touch "$dir/stop-load"
        echo "stop marker written; the loop ends after the current build"
        ;;
    status)
        if [ -e "$dir/stop-load" ]; then echo "stopped or stopping"; else echo "running or never started"; fi
        cut -d' ' -f1-3 /proc/loadavg
        ;;
    *)
        echo "usage: $0 start [JOBS] | stop | status" >&2
        exit 2
        ;;
esac
