#!/bin/sh
# Print release-meta.json for a built binary: {"version": "<v>", "state_schema": <n>}.
#
# Usage: scripts/release-meta.sh [BINARY] [VERSION]
#   BINARY   the built timeshare binary (default: target/release/timeshare)
#   VERSION  the release version (default: the one `BINARY --version` prints)
#
# state_schema is the `data.state_schema` field of `BINARY doctor --json`.
set -eu

bin=${1:-target/release/timeshare}
# doctor runs in another directory, so the binary path must not depend on the cwd.
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")
state_dir=$(mktemp -d)
trap 'rm -rf "$state_dir"' EXIT

if [ $# -ge 2 ]; then
  version=$2
else
  version=$("$bin" --version | sed -n '1s/^[^ ]* \([^ ]*\).*/\1/p')
fi

# doctor may exit non-zero (no timeshare.toml here); only the JSON matters.
doctor=$(cd "$state_dir" && TIMESHARE_STATE_DIR="$state_dir" TIMESHARE_SESSION=release-meta \
  "$bin" doctor --json 2>/dev/null) || true
schema=$(printf '%s' "$doctor" | sed -n 's/.*"state_schema": *\([0-9][0-9]*\).*/\1/p')

if [ -z "$version" ] || [ -z "$schema" ]; then
  echo "release-meta.sh: cannot read version or state_schema from $bin" >&2
  exit 1
fi

printf '{"version": "%s", "state_schema": %s}\n' "$version" "$schema"
