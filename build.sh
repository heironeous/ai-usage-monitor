#!/usr/bin/env bash
#
# Builds the standalone Linux release executable for AI Usage Monitor.
#
# Compiles a release binary and copies it to ./dist/ai-usage-monitor.
#
# Usage:
#   ./build.sh [OPTIONS]
#
# Options:
#   -r, --run           Launch the built executable automatically after building.
#   -o, --open-folder   Open the ./dist folder in your file manager after building.
#   -s, --stop-running  Stop any currently running ai-usage-monitor process first.
#   -i, --install       Install binary to ~/.local/bin and .desktop entry to ~/.local/share/applications.
#   -h, --help          Show this help message and exit.

set -euo pipefail

RUN=false
OPEN_FOLDER=false
STOP_RUNNING=false
INSTALL=false

usage() {
    cat <<'EOF'
Usage: ./build.sh [OPTIONS]

Builds the standalone Linux release executable for AI Usage Monitor and copies
it to ./dist/ai-usage-monitor.

Options:
  -r, --run           Launch the built executable automatically after building.
  -o, --open-folder   Open the ./dist folder in your file manager after building.
  -s, --stop-running  Stop any currently running ai-usage-monitor process first.
  -i, --install       Install to ~/.local/bin/ai-usage-monitor and add a desktop launcher.
  -h, --help          Show this help message and exit.
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -r|--run)
            RUN=true
            shift
            ;;
        -o|--open-folder)
            OPEN_FOLDER=true
            shift
            ;;
        -s|--stop-running)
            STOP_RUNNING=true
            shift
            ;;
        -i|--install)
            INSTALL=true
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Error: Unknown option '$1'" >&2
            echo "Run './build.sh --help' for usage." >&2
            exit 1
            ;;
    esac
done

# Enable colored output when writing to a terminal unless NO_COLOR is set
if [[ -t 1 && -z "${NO_COLOR:-}" ]]; then
    C_CYAN=$'\033[36m'
    C_GREEN=$'\033[32m'
    C_YELLOW=$'\033[33m'
    C_GRAY=$'\033[90m'
    C_RED=$'\033[31m'
    C_RESET=$'\033[0m'
else
    C_CYAN=""
    C_GREEN=""
    C_YELLOW=""
    C_GRAY=""
    C_RED=""
    C_RESET=""
fi

die() {
    echo "${C_RED}Error: $*${C_RESET}" >&2
    exit 1
}

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$PROJECT_ROOT"

echo "${C_CYAN}==> Building AI Usage Monitor (release)...${C_RESET}"

# Ensure cargo is available (check default rustup path as fallback)
if ! command -v cargo >/dev/null 2>&1; then
    if [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
        export PATH="${HOME}/.cargo/bin:${PATH}"
        echo "${C_GRAY}    Added ${HOME}/.cargo/bin to PATH${C_RESET}"
    else
        die "Rust 'cargo' was not found on PATH. Install Rust from https://rustup.rs/ first."
    fi
fi

# Verify a C linker is available
if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
    die "No C linker (cc/gcc/clang) was found on PATH. Install gcc or clang first."
fi

cargo build --release

BUILT_BIN="${PROJECT_ROOT}/target/release/ai-usage-monitor"
if [[ ! -f "$BUILT_BIN" ]]; then
    die "Expected executable not found at ${BUILT_BIN}"
fi

if [[ "$STOP_RUNNING" == true ]]; then
    if command -v pkill >/dev/null 2>&1; then
        if pkill -x "ai-usage-monitor" 2>/dev/null; then
            echo "${C_GRAY}    Stopped running ai-usage-monitor process${C_RESET}"
            sleep 0.3
        fi
    fi
fi

DIST_DIR="${PROJECT_ROOT}/dist"
mkdir -p "$DIST_DIR"

OUT_BIN="${DIST_DIR}/ai-usage-monitor"
# Replace atomically so overwriting never fails with ETXTBSY if an instance is running
TMP_BIN="${OUT_BIN}.tmp.$$"
cp -f "$BUILT_BIN" "$TMP_BIN"
chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$OUT_BIN"

SIZE_BYTES=$(stat -c '%s' "$OUT_BIN" 2>/dev/null || wc -c < "$OUT_BIN")
SIZE_MB=$(awk -v b="$SIZE_BYTES" 'BEGIN { printf "%.2f", b / 1048576 }')

echo ""
echo "${C_GREEN}Build succeeded! (${SIZE_MB} MB)${C_RESET}"
echo "${C_YELLOW}Run executable: ${OUT_BIN}${C_RESET}"

if [[ "$INSTALL" == true ]]; then
    LOCAL_BIN_DIR="${HOME}/.local/bin"
    LOCAL_APP_DIR="${HOME}/.local/share/applications"
    mkdir -p "$LOCAL_BIN_DIR" "$LOCAL_APP_DIR"

    INSTALLED_BIN="${LOCAL_BIN_DIR}/ai-usage-monitor"
    TMP_INST="${INSTALLED_BIN}.tmp.$$"
    cp -f "$OUT_BIN" "$TMP_INST"
    chmod 755 "$TMP_INST"
    mv -f "$TMP_INST" "$INSTALLED_BIN"

    DESKTOP_SRC="${PROJECT_ROOT}/packaging/ai-usage-monitor.desktop"
    DESKTOP_DST="${LOCAL_APP_DIR}/ai-usage-monitor.desktop"
    if [[ -f "$DESKTOP_SRC" ]]; then
        sed "s|^Exec=.*|Exec=${INSTALLED_BIN}|" "$DESKTOP_SRC" > "$DESKTOP_DST"
        chmod 644 "$DESKTOP_DST"
    fi

    echo "${C_GREEN}Installed to: ${INSTALLED_BIN}${C_RESET}"
    echo "${C_GRAY}    Desktop launcher: ${DESKTOP_DST}${C_RESET}"
fi

if [[ "$OPEN_FOLDER" == true ]]; then
    if command -v xdg-open >/dev/null 2>&1; then
        nohup xdg-open "$DIST_DIR" >/dev/null 2>&1 &
    else
        echo "${C_YELLOW}Warning: 'xdg-open' not found; cannot open ${DIST_DIR}.${C_RESET}" >&2
    fi
fi

if [[ "$RUN" == true ]]; then
    echo "${C_CYAN}Launching AI Usage Monitor...${C_RESET}"
    nohup "$OUT_BIN" >/dev/null 2>&1 &
fi
