#!/bin/sh
# Measure line coverage and refresh the README badge.
#
# Usage: scripts/coverage.sh [--html] [--min PERCENT]
#   --html          also write an HTML report to target/llvm-cov/html and print its path
#   --min PERCENT   exit 1 when line coverage is below PERCENT (CI uses 90)
#
# Needs: cargo-llvm-cov, cargo-nextest, python3, and the rustup component
# llvm-tools-preview. Set TIMESHARE_E2E=1 to include the e2e tests.
#
# Writes:
#   target/llvm-cov/lcov.info   for coverage viewers
#   docs/badges/coverage.svg    the README badge (line coverage)
#
# Fakes and test code are not measured: they would raise the number without
# showing that the product code is tested.
set -eu

cd "$(dirname "$0")/.."

html=0
min=0
while [ $# -gt 0 ]; do
    case "$1" in
        --html) html=1 ;;
        --min)
            [ $# -ge 2 ] || { echo "--min needs a value" >&2; exit 2; }
            min=$2
            shift
            ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done

ignore='(/tests/|/testing/|/fixtures/)'
out=target/llvm-cov
mkdir -p "$out" docs/badges

cargo llvm-cov clean --workspace
cargo llvm-cov nextest --workspace --no-report --profile ci
cargo llvm-cov report --ignore-filename-regex "$ignore" --lcov --output-path "$out/lcov.info"
cargo llvm-cov report --ignore-filename-regex "$ignore" --json --summary-only --output-path "$out/summary.json"

if [ "$html" = 1 ]; then
    cargo llvm-cov report --ignore-filename-regex "$ignore" --html
    echo "html report: $out/html/index.html"
fi

python3 -I - "$out/summary.json" docs/badges/coverage.svg "$min" <<'PY'
import json
import sys

summary, target, minimum = sys.argv[1], sys.argv[2], float(sys.argv[3])
with open(summary) as f:
    pct = json.load(f)["data"][0]["totals"]["lines"]["percent"]

value = f"{pct:.1f}%"
label = "coverage"
colours = [(90, "#4c1"), (80, "#97ca00"), (70, "#a4a61d"), (60, "#dfb317"), (50, "#fe7d37")]
colour = next((c for limit, c in colours if pct >= limit), "#e05d44")
lw = 62
vw = 10 + 7 * len(value)
w = lw + vw
svg = f"""<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="20" role="img" aria-label="{label}: {value}">
<title>{label}: {value}</title>
<linearGradient id="s" x2="0" y2="100%"><stop offset="0" stop-color="#bbb" stop-opacity=".1"/><stop offset="1" stop-opacity=".1"/></linearGradient>
<clipPath id="r"><rect width="{w}" height="20" rx="3" fill="#fff"/></clipPath>
<g clip-path="url(#r)"><rect width="{lw}" height="20" fill="#555"/><rect x="{lw}" width="{vw}" height="20" fill="{colour}"/><rect width="{w}" height="20" fill="url(#s)"/></g>
<g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11"><text x="{lw / 2}" y="14">{label}</text><text x="{lw + vw / 2}" y="14">{value}</text></g>
</svg>
"""
with open(target, "w") as f:
    f.write(svg)
print(f"line coverage {value} -> {target}")
if pct < minimum:
    sys.exit(f"line coverage {pct:.2f}% is below the minimum {minimum:g}%")
PY
