#!/usr/bin/env bash
# Lightweight benchmark and size measurement script (docs/09 §2.1).
#
# Measures:
#   1. Ad-blocker filter matching benchmark (browser-blocker example)
#   2. Headless render wall time on a local HTML fixture
#   3. Release binary size (when built)
#   4. 10 loaded tabs headless engine memory (`--bench-tabs 10`) + peak RSS
#   5. 4K scroll frame timing (`--bench-scroll 60 --window-size 3840x2160`)
#   6. GUI idle RSS/CPU when a display is available (macOS Aqua session or
#      Linux with xvfb-run), guarded so failures never break the script
#
# Usage: scripts/bench.sh
# Environment overrides:
#   BENCH_FIXTURE       HTML fixture used for the headless render and
#                       --bench-tabs (default:
#                       crates/browser-engine/tests/fixtures/basic.html)
#   BENCH_TALL_FIXTURE  Tall HTML fixture used for --bench-scroll (default:
#                       generated 80,000 px tall temp page)
#   BENCH_SCROLL_FRAMES Frame count for --bench-scroll (default: 60)
#   BENCH_SKIP_GUI=1    Skip the GUI idle measurement

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/browser-bench-XXXXXX")"
OUT_PNG="${TMP_DIR}/render.png"
GUI_PID=""

cleanup() {
    if [[ -n "${GUI_PID}" ]] && kill -0 "${GUI_PID}" 2>/dev/null; then
        kill -TERM "${GUI_PID}" 2>/dev/null || true
        sleep 0.2 2>/dev/null || true
        kill -KILL "${GUI_PID}" 2>/dev/null || true
        wait "${GUI_PID}" 2>/dev/null || true
    fi
    rm -rf "${TMP_DIR}" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

file_size() {
    local path="$1"
    if stat -c %s "${path}" >/dev/null 2>&1; then
        stat -c %s "${path}"
    else
        stat -f %z "${path}"
    fi
}

# Run a command with a hard wall-clock bound (seconds). Uses GNU timeout when
# available, otherwise a portable background watchdog. Returns 124 on timeout.
run_with_timeout() {
    local seconds="$1"
    shift
    if command -v timeout >/dev/null 2>&1; then
        timeout "${seconds}" "$@"
        return $?
    fi
    if command -v gtimeout >/dev/null 2>&1; then
        gtimeout "${seconds}" "$@"
        return $?
    fi
    "$@" &
    local pid=$!
    local waited=0
    while kill -0 "${pid}" 2>/dev/null; do
        if [[ "${waited}" -ge "${seconds}" ]]; then
            kill -TERM "${pid}" 2>/dev/null || true
            sleep 1 2>/dev/null || true
            kill -KILL "${pid}" 2>/dev/null || true
            wait "${pid}" 2>/dev/null || true
            return 124
        fi
        sleep 1
        waited=$((waited + 1))
    done
    wait "${pid}"
}

FIXTURE="${BENCH_FIXTURE:-crates/browser-engine/tests/fixtures/basic.html}"
if [[ ! -f "${FIXTURE}" ]]; then
    echo "error: fixture not found: ${FIXTURE}" >&2
    exit 1
fi

echo "== Host =="
uname -sm
if command -v uptime >/dev/null 2>&1; then
    uptime
fi

echo
echo "== Ad blocker benchmark =="
cargo run --release -p browser-blocker --example bench

echo
echo "== Headless render timing =="
BIN="target/release/browser"
if [[ ! -x "${BIN}" ]]; then
    cargo build --release --locked -p browser-app --quiet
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
    if command -v sha256sum >/dev/null 2>&1; then
        echo "sha256=$(sha256sum "${BIN}" | awk '{ print $1 }')"
    elif command -v shasum >/dev/null 2>&1; then
        echo "sha256=$(shasum -a 256 "${BIN}" | awk '{ print $1 }')"
    fi
else
    echo "${BIN} not built (run: cargo build --release --locked -p browser-app)"
fi

echo
echo "== 10 loaded tabs (headless engine) =="
TABS_OUT="${TMP_DIR}/bench-tabs.out"
TABS_TIME="${TMP_DIR}/bench-tabs.time"
TABS_STATUS=0
if [[ "$(uname -s)" == "Darwin" ]] && [[ -x /usr/bin/time ]]; then
    run_with_timeout 120 /usr/bin/time -l \
        "${BIN}" --bench-tabs 10 "${FIXTURE}" >"${TABS_OUT}" 2>"${TABS_TIME}" || TABS_STATUS=$?
    cat "${TABS_OUT}" || true
    if [[ "${TABS_STATUS}" -ne 0 ]]; then
        echo "warning: --bench-tabs exited with status ${TABS_STATUS}" >&2
        tail -n 20 "${TABS_TIME}" >&2 || true
    fi
    PEAK_BYTES="$(awk '/maximum resident set size/ { print $1 }' "${TABS_TIME}" | tail -n 1)"
    WALL_S="$(awk '$2 == "real" { print $1 }' "${TABS_TIME}" | tail -n 1)"
    if [[ -n "${PEAK_BYTES}" ]]; then
        echo "bench-tabs peak_rss_bytes=${PEAK_BYTES} wall_s=${WALL_S:-unknown} (macOS /usr/bin/time -l; engine + tab threads, no winit/softbuffer)"
    fi
elif [[ -x /usr/bin/time ]] && /usr/bin/time -v true >/dev/null 2>&1; then
    run_with_timeout 120 /usr/bin/time -v \
        "${BIN}" --bench-tabs 10 "${FIXTURE}" >"${TABS_OUT}" 2>"${TABS_TIME}" || TABS_STATUS=$?
    cat "${TABS_OUT}" || true
    if [[ "${TABS_STATUS}" -ne 0 ]]; then
        echo "warning: --bench-tabs exited with status ${TABS_STATUS}" >&2
        tail -n 20 "${TABS_TIME}" >&2 || true
    fi
    PEAK_KB="$(awk '/Maximum resident set size/ { print $NF }' "${TABS_TIME}" | tail -n 1)"
    WALL_S="$(awk '/Elapsed \(wall clock\)/ { print $NF }' "${TABS_TIME}" | tail -n 1)"
    if [[ -n "${PEAK_KB}" ]]; then
        echo "bench-tabs peak_rss_bytes=$((PEAK_KB * 1024)) wall_s=${WALL_S:-unknown} (Linux /usr/bin/time -v; engine + tab threads, no winit/softbuffer)"
    fi
else
    run_with_timeout 120 "${BIN}" --bench-tabs 10 "${FIXTURE}" || TABS_STATUS=$?
    if [[ "${TABS_STATUS}" -ne 0 ]]; then
        echo "warning: --bench-tabs exited with status ${TABS_STATUS}" >&2
    fi
fi

echo
echo "== 4K scroll frame performance (headless engine, 3840x2160) =="
SCROLL_FRAMES="${BENCH_SCROLL_FRAMES:-60}"
TALL_FIXTURE="${BENCH_TALL_FIXTURE:-}"
if [[ -z "${TALL_FIXTURE}" ]]; then
    TALL_FIXTURE="${TMP_DIR}/tall.html"
    {
        printf '<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8"><title>Bench Tall</title>\n'
        printf '<style>html,body{margin:0;padding:0}section{height:1000px;box-sizing:border-box;padding:24px;border-bottom:1px solid #ddd}section:nth-child(even){background:#f4f4f4}</style>\n'
        printf '</head><body>\n'
        i=1
        while [[ "${i}" -le 80 ]]; do
            printf '<section id="s%s"><h2>Section %s</h2><p>Scroll benchmark paragraph %s with enough text to shape and rasterize.</p></section>\n' "${i}" "${i}" "${i}"
            i=$((i + 1))
        done
        printf '</body></html>\n'
    } >"${TALL_FIXTURE}"
fi
if [[ ! -f "${TALL_FIXTURE}" ]]; then
    echo "error: tall fixture not found: ${TALL_FIXTURE}" >&2
    exit 1
fi
SCROLL_STATUS=0
run_with_timeout 180 "${BIN}" --bench-scroll "${SCROLL_FRAMES}" \
    --window-size 3840x2160 "${TALL_FIXTURE}" || SCROLL_STATUS=$?
if [[ "${SCROLL_STATUS}" -ne 0 ]]; then
    echo "warning: --bench-scroll exited with status ${SCROLL_STATUS}" >&2
fi

echo
echo "== GUI idle measurement =="
if [[ "${BENCH_SKIP_GUI:-0}" == "1" ]]; then
    echo "skipped (BENCH_SKIP_GUI=1)"
elif [[ "$(uname -s)" == "Darwin" ]]; then
    MANAGER="$(launchctl managername 2>/dev/null || true)"
    if [[ "${MANAGER}" != "Aqua" ]]; then
        echo "skipping GUI idle measurement: no Aqua GUI session (launchctl managername=${MANAGER:-unknown})"
    else
        GUI_HOME="${TMP_DIR}/gui-home"
        mkdir -p "${GUI_HOME}/config" "${GUI_HOME}/data" "${GUI_HOME}/cache"
        GUI_LOG="${TMP_DIR}/gui.log"
        HOME="${GUI_HOME}" \
        XDG_CONFIG_HOME="${GUI_HOME}/config" \
        XDG_DATA_HOME="${GUI_HOME}/data" \
        XDG_CACHE_HOME="${GUI_HOME}/cache" \
            "${BIN}" about:blank >"${GUI_LOG}" 2>&1 &
        GUI_PID=$!
        WAITED=0
        while [[ "${WAITED}" -lt 5 ]]; do
            if ! kill -0 "${GUI_PID}" 2>/dev/null; then
                echo "warning: GUI exited before measurement (log: $(tail -n 3 "${GUI_LOG}" 2>/dev/null | tr '\n' ' '))" >&2
                GUI_PID=""
                break
            fi
            sleep 1
            WAITED=$((WAITED + 1))
        done
        if [[ -n "${GUI_PID}" ]] && kill -0 "${GUI_PID}" 2>/dev/null; then
            RSS_KIB="$(ps -o rss= -p "${GUI_PID}" 2>/dev/null | tr -d '[:space:]')" || RSS_KIB=""
            if [[ -n "${RSS_KIB}" ]]; then
                echo "gui_idle_rss_kib=${RSS_KIB} (ps -o rss=; about:blank, ~5s after launch)"
            else
                echo "warning: failed to read GUI idle RSS" >&2
            fi
            CPU_SAMPLES="$(run_with_timeout 20 top -l 4 -pid "${GUI_PID}" -stats pid,cpu 2>/dev/null | awk -v pid="${GUI_PID}" '$1 == pid { print $NF }' | tr '\n' ',' | sed 's/,$//')" || CPU_SAMPLES=""
            if [[ -n "${CPU_SAMPLES}" ]]; then
                echo "gui_idle_cpu_pct_samples=${CPU_SAMPLES} (top -l 4 -pid)"
            else
                echo "warning: top produced no CPU samples" >&2
            fi
            kill -TERM "${GUI_PID}" 2>/dev/null || true
            KILL_WAIT=0
            while kill -0 "${GUI_PID}" 2>/dev/null && [[ "${KILL_WAIT}" -lt 3 ]]; do
                sleep 1
                KILL_WAIT=$((KILL_WAIT + 1))
            done
            if kill -0 "${GUI_PID}" 2>/dev/null; then
                kill -KILL "${GUI_PID}" 2>/dev/null || true
            fi
            wait "${GUI_PID}" 2>/dev/null || true
            GUI_PID=""
        fi
    fi
elif command -v xvfb-run >/dev/null 2>&1; then
    GUI_HOME="${TMP_DIR}/gui-home"
    mkdir -p "${GUI_HOME}/config" "${GUI_HOME}/data" "${GUI_HOME}/cache"
    GUI_LOG="${TMP_DIR}/gui.log"
    GUI_RSS="${TMP_DIR}/gui-rss.txt"
    GUI_CPU="${TMP_DIR}/gui-cpu.txt"
    XVFB_STATUS=0
    run_with_timeout 30 xvfb-run -a sh -c '
        HOME="$1" XDG_CONFIG_HOME="$1/config" XDG_DATA_HOME="$1/data" XDG_CACHE_HOME="$1/cache" "$2" about:blank >"$3" 2>&1 &
        pid=$!
        sleep 5
        if ! kill -0 "$pid" 2>/dev/null; then
            kill -KILL "$pid" 2>/dev/null || true
            exit 1
        fi
        ps -o rss= -p "$pid" >"$4" 2>/dev/null || true
        if command -v top >/dev/null 2>&1; then
            top -b -n 4 -d 1 -p "$pid" 2>/dev/null | awk -v pid="$pid" "\$1 == pid { print \$9 }" >"$5" || true
        fi
        kill -TERM "$pid" 2>/dev/null || true
        sleep 1
        kill -KILL "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    ' sh "${GUI_HOME}" "${BIN}" "${GUI_LOG}" "${GUI_RSS}" "${GUI_CPU}" || XVFB_STATUS=$?
    if [[ "${XVFB_STATUS}" -ne 0 ]]; then
        echo "warning: xvfb GUI measurement failed (status ${XVFB_STATUS}; log: $(tail -n 3 "${GUI_LOG}" 2>/dev/null | tr '\n' ' '))" >&2
    else
        if [[ -s "${GUI_RSS}" ]]; then
            echo "gui_idle_rss_kib=$(tr -d '[:space:]' < "${GUI_RSS}") (ps -o rss=; about:blank, ~5s after launch under Xvfb)"
        else
            echo "warning: GUI idle RSS not captured" >&2
        fi
        if [[ -s "${GUI_CPU}" ]]; then
            echo "gui_idle_cpu_pct_samples=$(tr '\n' ',' < "${GUI_CPU}" | sed 's/,$//') (top -b -n 4 -d 1)"
        fi
    fi
else
    echo "xvfb-run not available; skipping GUI idle measurement (needs a display/Xvfb)."
fi
