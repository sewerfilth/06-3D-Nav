#!/usr/bin/env bash
# Install Python 3 and/or Rust for 06-3D-Nav.
#
# Idempotent — skips anything already present. Asks before invoking
# sudo. Picks the platform's native package manager (Homebrew on
# macOS; apt / dnf / pacman / zypper on Linux).
#
# Override flags:
#   --skip-python    don't install Python
#   --skip-rust      don't install Rust
#   --yes            don't prompt; assume yes (for CI / unattended)

set -euo pipefail

cyan()   { printf '\033[36m%s\033[0m\n' "$*"; }
green()  { printf '\033[32m%s\033[0m\n' "$*"; }
red()    { printf '\033[31m%s\033[0m\n' "$*"; }
yellow() { printf '\033[33m%s\033[0m\n' "$*"; }

WANT_PY=1
WANT_RUST=1
ASSUME_YES=0
for arg in "$@"; do
    case "$arg" in
        --skip-python) WANT_PY=0 ;;
        --skip-rust)   WANT_RUST=0 ;;
        --yes|-y)      ASSUME_YES=1 ;;
        --help|-h)
            grep '^# ' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
    esac
done

confirm() {
    if [ "$ASSUME_YES" = "1" ]; then return 0; fi
    read -r -p "$1 [Y/n] " ans
    case "$ans" in n|N|no|NO) return 1 ;; *) return 0 ;; esac
}

# ── Detect platform ────────────────────────────────────────────────
OS="$(uname -s)"
DISTRO=""
PKG=""
case "$OS" in
    Darwin)
        DISTRO="macos"
        PKG="brew"
        ;;
    Linux)
        if   command -v apt    >/dev/null 2>&1; then DISTRO="debian";  PKG="apt"
        elif command -v dnf    >/dev/null 2>&1; then DISTRO="fedora";  PKG="dnf"
        elif command -v pacman >/dev/null 2>&1; then DISTRO="arch";    PKG="pacman"
        elif command -v zypper >/dev/null 2>&1; then DISTRO="suse";    PKG="zypper"
        elif command -v apk    >/dev/null 2>&1; then DISTRO="alpine";  PKG="apk"
        else
            red "[install] no supported package manager found on this Linux."
            yellow "         install Python 3 and Rust manually, then re-run start-viewer.sh"
            exit 1
        fi
        ;;
    *)
        red "[install] unsupported OS: $OS"
        yellow "         on Windows use scripts/install-deps.bat instead"
        exit 1
        ;;
esac

cyan "[install] platform: $DISTRO (package manager: $PKG)"

# ── Homebrew on macOS ──────────────────────────────────────────────
ensure_brew() {
    if command -v brew >/dev/null 2>&1; then return 0; fi
    yellow "[install] Homebrew not found"
    if ! confirm "Install Homebrew? (curl-pipe-shell from brew.sh)"; then
        red "[install] Homebrew required to bootstrap on macOS — aborting"
        exit 1
    fi
    /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
    # Add brew to PATH for the rest of this session if it isn't already.
    if [ -x /opt/homebrew/bin/brew ]; then
        eval "$(/opt/homebrew/bin/brew shellenv)"
    elif [ -x /usr/local/bin/brew ]; then
        eval "$(/usr/local/bin/brew shellenv)"
    fi
}

# ── Python 3 ───────────────────────────────────────────────────────
install_python() {
    if [ "$WANT_PY" = "0" ]; then
        echo "[install] python: skipped via --skip-python"; return
    fi
    if command -v python3 >/dev/null 2>&1; then
        green "[install] python3 already present: $(python3 --version)"
        return
    fi
    yellow "[install] python3 not found"
    if ! confirm "Install python3 via $PKG?"; then return; fi
    case "$PKG" in
        brew)   ensure_brew; brew install python ;;
        apt)    sudo apt update && sudo apt install -y python3 ;;
        dnf)    sudo dnf install -y python3 ;;
        pacman) sudo pacman -S --noconfirm python ;;
        zypper) sudo zypper install -y python3 ;;
        apk)    sudo apk add python3 ;;
    esac
    if command -v python3 >/dev/null 2>&1; then
        green "[install] python3 installed: $(python3 --version)"
    else
        red "[install] python3 install reported success but the binary isn't on PATH"
        yellow "         open a new shell and re-check, or install manually."
    fi
}

# ── Rust (rustup) ──────────────────────────────────────────────────
install_rust() {
    if [ "$WANT_RUST" = "0" ]; then
        echo "[install] rust: skipped via --skip-rust"; return
    fi
    if command -v cargo >/dev/null 2>&1 && command -v rustc >/dev/null 2>&1; then
        green "[install] rust already present: $(cargo --version)"
        return
    fi
    yellow "[install] cargo not found"
    if ! confirm "Install Rust via rustup (curl-pipe-shell from sh.rustup.rs)?"; then return; fi

    # rustup-init is the official path — works on every Unix.
    if ! command -v curl >/dev/null 2>&1; then
        red "[install] curl is required to fetch rustup — install it first"
        exit 1
    fi
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --profile default

    # Source the env file rustup just wrote.
    if [ -f "$HOME/.cargo/env" ]; then
        # shellcheck disable=SC1091
        . "$HOME/.cargo/env"
    fi
    if command -v cargo >/dev/null 2>&1; then
        green "[install] rust installed: $(cargo --version)"
    else
        yellow "[install] rust installed — open a new shell so PATH picks up ~/.cargo/bin"
    fi
}

install_python
install_rust

cyan "[install] done. Next: ./scripts/start-viewer.sh"
