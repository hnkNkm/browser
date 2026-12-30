#!/usr/bin/env bash
# Lightweight benchmark and size measurement script (docs/09 §2.1).
#
# Measures:
#   1. Ad-blocker filter matching benchmark (browser-blocker example)
#   2. Headless render wall time on a local HTML fixture
#   3. Release binary size (when built)
#   4. GUI RSS measurement instructions when xvfb-run is available
#
# Usage: scripts/bench.sh
# Environment overrides:
#   BENCH_FIXTURE  HTML fixture used for the headless render (default:
#                  crates/browser-engine/tests/fixtures/basic.html)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

FIXTURE="${BENCH_FIXTURE:-crates/browser-engine/tests/fixtures/basic.html}"
OUT_PNG="$(mktemp -t browser-bench-render-XXXXXX.png)"
trap 'rm -f "${OUT_PNG}"' EXIT

file_size() {
    local path="$1"
    if stat -c %s "${path}" >/dev/null 2>&1; then
        stat -c %s "${path}"
    else
        stat -f %z "${path}"
    fi
}

echo "== Ad blocker benchmark =="
cargo run --release -p browser-blocker --example bench

echo
echo "== Headless render timing =="
if [[ ! -f "${FIXTURE}" ]]; then
    echo "error: fixture not found: ${FIXTURE}" >&2
    exit 1
fi
BIN="target/release/browser"
if [[ ! -x "${BIN}" ]]; then
    cargo build --release -p browser-app --quiet
fi
if /usr/bin/time -f "wall=%es" true >/dev/null 2>&1; then
    /usr/bin/time -f "wall=%es maxrss=%MKB" \
        "${BIN}" --headless-render "${OUT_PNG}" --window-size 1024x768 "${FIXTURE}"
else
    START="$(date +%s.%N)"
    "${BIN}" --headless-render "${OUT_PNG}" --window-size 1024x768 "${FIXTURE}"
    END="$(date +%s.%N)"
    awk -v start="${START}" -v end="${END}" 'BEGIN { printf "wall=%.3fs\n", end - start }'
fi
if [[ -s "${OUT_PNG}" ]]; then
    echo "rendered ${FIXTURE} -> ${OUT_PNG} ($(file_size "${OUT_PNG}") bytes)"
else
    echo "warning: headless render produced no output" >&2
    exit 1
fi

echo
echo "== Release binary size =="
if [[ -f "${BIN}" ]]; then
    ls -l "${BIN}"
    echo "bytes=$(file_size "${BIN}")"
else
    echo "${BIN} not built (run: cargo build --release -p browser-app)"
fi

echo
echo "== GUI RSS measurement =="
if command -v xvfb-run >/dev/null 2>&1; then
    echo "xvfb-run available. Measure GUI idle RSS under Xvfb with:"
    echo "  xvfb-run -a sh -c '${BIN} about:blank & pid=\$!; sleep 3; grep VmRSS /proc/\$pid/status; kill \$pid'"
else
    echo "xvfb-run not available; GUI RSS measurement needs a display/Xvfb."
fi
