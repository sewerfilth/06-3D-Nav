#!/usr/bin/env bash
# Start the 06-3D-Nav web viewer locally.
#
# Verifies dependencies, serves crates/viz/web/ over HTTP, and opens
# the page in your default browser.
#
#   Required:   one static HTTP server (python3 ≥ 3.4, python 2, or npx)
#   Suggested:  cargo (to build new bakes via `nav` CLI)
#
# Port override:    NAV_VIEWER_PORT=9000 ./scripts/start-viewer.sh
# No-build mode:    NAV_VIEWER_SKIP_BUILD=1 ./scripts/start-viewer.sh
# Skip browser:     NAV_VIEWER_NO_OPEN=1 ./scripts/start-viewer.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
WEB_DIR="$REPO_ROOT/crates/viz/web"
PORT="${NAV_VIEWER_PORT:-8067}"

cyan() { printf '\033[36m%s\033[0m\n' "$*"; }
red()  { printf '\033[31m%s\033[0m\n' "$*"; }
yellow() { printf '\033[33m%s\033[0m\n' "$*"; }

cyan "[viewer] 06-3D-Nav — dependency check"

# ── 0a. Verify install-deps has run (Python is required) ─────────────
if ! command -v python3 >/dev/null 2>&1 \
    && ! command -v python >/dev/null 2>&1 \
    && ! command -v npx >/dev/null 2>&1; then
    red "[viewer] no static HTTP server available."
    yellow "         run scripts/install-deps.sh first, then re-run this script."
    exit 1
fi

# ── 0b. Resolve the WoW data directory ───────────────────────────────
#     Precedence: NAV_DATA_DIR env > ~/.06-3d-nav/config > GUI picker
CFG_FILE="$HOME/.06-3d-nav/config"
if [ -z "${NAV_DATA_DIR:-}" ] && [ -f "$CFG_FILE" ]; then
    NAV_DATA_DIR="$(grep '^NAV_DATA_DIR=' "$CFG_FILE" | head -1 | cut -d= -f2-)"
fi

pick_data_dir_gui() {
    # Returns chosen path on stdout, exit 0; non-zero if cancelled
    # or no GUI tool is available.
    case "$(uname -s)" in
        Darwin)
            osascript <<'APPLESCRIPT'
try
    set chosen to POSIX path of (choose folder with prompt "06-3D-Nav: select your WoW TBC Data folder (containing common.MPQ, expansion.MPQ, patch.MPQ, etc.)")
    return chosen
on error number -128
    return ""
end try
APPLESCRIPT
            ;;
        Linux)
            if command -v zenity >/dev/null 2>&1; then
                zenity --file-selection --directory \
                    --title="06-3D-Nav — select WoW TBC Data folder" \
                    --text="Pick the folder that contains common.MPQ / expansion.MPQ / patch.MPQ" \
                    2>/dev/null
            elif command -v kdialog >/dev/null 2>&1; then
                kdialog --getexistingdirectory "$HOME" \
                    --title "06-3D-Nav — select WoW TBC Data folder" 2>/dev/null
            elif command -v yad >/dev/null 2>&1; then
                yad --file-selection --directory \
                    --title="06-3D-Nav — select WoW TBC Data folder" 2>/dev/null
            else
                return 1
            fi
            ;;
        *) return 1 ;;
    esac
}

if [ -z "${NAV_DATA_DIR:-}" ] || [ ! -d "${NAV_DATA_DIR:-/nonexistent}" ]; then
    yellow "         data dir  —  not set; opening folder picker…"
    PICKED="$(pick_data_dir_gui || true)"
    PICKED="${PICKED%/}"
    if [ -z "$PICKED" ]; then
        red "         no folder picked."
        yellow "         set it later with: scripts/set-data-dir.sh /path/to/Data"
        yellow "         or run with: NAV_DATA_DIR=/path/to/Data $0"
    elif [ -d "$PICKED" ]; then
        NAV_DATA_DIR="$PICKED"
        mkdir -p "$(dirname "$CFG_FILE")"
        # Replace any existing NAV_DATA_DIR line; create if absent.
        if [ -f "$CFG_FILE" ] && grep -q '^NAV_DATA_DIR=' "$CFG_FILE"; then
            tmp="$(mktemp)"
            sed "s|^NAV_DATA_DIR=.*|NAV_DATA_DIR=$NAV_DATA_DIR|" "$CFG_FILE" > "$tmp"
            mv "$tmp" "$CFG_FILE"
        else
            printf '%s\nNAV_DATA_DIR=%s\n' "# 06-3D-Nav configuration." "$NAV_DATA_DIR" >> "$CFG_FILE"
        fi
        green "         data dir  ✓  $NAV_DATA_DIR  (saved to $CFG_FILE)"
        export NAV_DATA_DIR
    fi
elif [ -n "${NAV_DATA_DIR:-}" ] && [ -d "$NAV_DATA_DIR" ]; then
    echo "         data dir  ✓  $NAV_DATA_DIR"
    export NAV_DATA_DIR
fi

# ── 1. Web dir presence ──────────────────────────────────────────────
if [ ! -d "$WEB_DIR" ]; then
    red "[viewer] missing $WEB_DIR — did you extract the project correctly?"
    exit 1
fi
echo "         web dir   ✓  $WEB_DIR"

# ── 2. Pick a static HTTP server ────────────────────────────────────
SERVER_CMD=()
SERVER_MODE="static"
# Prefer the Rust backend when cargo is available + a data dir is
# configured. `nav serve` enables the Parse / Generate buttons by
# actually running the extraction; the static-file fallbacks (python,
# npx) only serve pre-baked artifacts.
if command -v cargo >/dev/null 2>&1 && [ -n "${NAV_DATA_DIR:-}" ] && [ -d "${NAV_DATA_DIR:-}" ]; then
    echo "         backend   ✓  nav serve (cargo + data dir present)"
    SERVER_CMD=(cargo run --release --quiet -p nav-cli -- serve --addr "127.0.0.1:$PORT" --data-dir "$NAV_DATA_DIR")
    SERVER_MODE="nav-serve"
elif command -v python3 >/dev/null 2>&1; then
    PYVER="$(python3 --version 2>&1 | awk '{print $2}')"
    echo "         python3   ✓  v$PYVER (static fallback)"
    SERVER_CMD=(python3 -m http.server "$PORT" --bind 127.0.0.1)
elif command -v python >/dev/null 2>&1; then
    echo "         python    ✓  (legacy, static fallback)"
    SERVER_CMD=(python -m SimpleHTTPServer "$PORT")
elif command -v npx >/dev/null 2>&1; then
    echo "         npx       ✓  (static fallback)"
    SERVER_CMD=(npx --yes http-server -p "$PORT" -c-1)
else
    red   "         no HTTP server found"
    cat <<EOF >&2

  Install one of:
    - python3        macOS:    brew install python
                     Debian:   sudo apt install python3
                     Fedora:   sudo dnf install python3
    - Node.js (npx)  https://nodejs.org

  Or serve $WEB_DIR/viewer.html via any other static host.
EOF
    exit 1
fi

# ── 3. Optional: cargo (only required if you'll bake new artifacts) ─
if command -v cargo >/dev/null 2>&1; then
    CARGOVER="$(cargo --version | awk '{print $2}')"
    echo "         cargo     ✓  v$CARGOVER (bakes available)"
    if [ "${NAV_VIEWER_SKIP_BUILD:-0}" != "1" ] && [ -f "$REPO_ROOT/Cargo.toml" ]; then
        echo "         cargo check…"
        (cd "$REPO_ROOT" && cargo check --workspace --quiet 2>&1 | sed 's/^/                  /')
    fi
else
    yellow "         cargo     —  (not found; viewer still runs, but you won't be able to bake new artifacts)"
fi

# ── 4. Manifest check ───────────────────────────────────────────────
if [ -f "$WEB_DIR/manifest.json" ]; then
    MAPCOUNT="$(grep -c '"id":' "$WEB_DIR/manifest.json" || true)"
    echo "         manifest  ✓  ($MAPCOUNT maps)"
else
    yellow "         manifest  —  no manifest.json in $WEB_DIR"
    yellow "                     copy manifest.example.json → manifest.json and edit paths"
fi

URL="http://localhost:$PORT/viewer.html"

# ── 4b. Stop any existing listener on $PORT so we don't fail to bind ─
# Previous nav serve / python http.server runs sometimes survive when
# this script is interrupted before its EXIT trap fires; without this
# the new server hits `Address already in use` and exits silently.
if command -v lsof >/dev/null 2>&1; then
    EXISTING="$(lsof -ti tcp:"$PORT" 2>/dev/null || true)"
    if [ -n "$EXISTING" ]; then
        yellow "         port $PORT  ·  already bound by PID(s): $(echo "$EXISTING" | tr '\n' ' ')— killing"
        echo "$EXISTING" | xargs kill -9 2>/dev/null || true
        # Give the kernel a beat to release the socket.
        for _ in 1 2 3 4 5; do
            sleep 0.2
            if ! lsof -ti tcp:"$PORT" >/dev/null 2>&1; then break; fi
        done
    fi
fi

cyan "[viewer] starting ${SERVER_CMD[0]} (mode: $SERVER_MODE) on port $PORT"
# `nav serve` runs from the workspace root so cargo can find the
# manifest; the static fallbacks chdir into the web dir.
if [ "$SERVER_MODE" = "nav-serve" ]; then
    cd "$REPO_ROOT"
else
    cd "$WEB_DIR"
fi
"${SERVER_CMD[@]}" >/tmp/06-3d-nav-server.log 2>&1 &
SERVER_PID=$!
trap 'kill $SERVER_PID 2>/dev/null || true' EXIT INT TERM

# Wait until the server actually accepts a connection — covers the
# tiny startup window where `open` would race the listener and the
# tab would show "can't connect."
ready=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if command -v curl >/dev/null 2>&1; then
        if curl -fsS --max-time 1 "$URL" >/dev/null 2>&1; then ready=1; break; fi
    else
        sleep 0.2
        if kill -0 "$SERVER_PID" 2>/dev/null; then ready=1; break; fi
    fi
    sleep 0.2
done
if [ "$ready" = "0" ]; then
    yellow "[viewer] server didn't respond yet — opening browser anyway; refresh if it 404s"
fi

# Auto-launch the browser unless explicitly suppressed.
if [ "${NAV_VIEWER_NO_OPEN:-0}" != "1" ]; then
    cyan "[viewer] opening $URL in your default browser"
    if   command -v open     >/dev/null 2>&1; then open "$URL"
    elif command -v xdg-open >/dev/null 2>&1; then xdg-open "$URL"
    elif command -v wslview  >/dev/null 2>&1; then wslview "$URL"
    else
        yellow "[viewer] couldn't auto-open — paste this URL into your browser:"
        printf '          %s\n' "$URL"
    fi
else
    cyan "[viewer] auto-open suppressed (NAV_VIEWER_NO_OPEN=1). URL: $URL"
fi

cyan "[viewer] running on $URL — Ctrl-C to stop"
wait $SERVER_PID
