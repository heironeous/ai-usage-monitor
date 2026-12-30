#!/usr/bin/env bash
#
# Builds the Linux release executable for AI Usage Monitor, detects the host OS,
# and optionally packages it as a .deb or .rpm in ./dist/ (or installs locally).
#
# Mirrors build.ps1 on Windows with Linux OS detection & packaging support.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$SCRIPT_DIR"

RUN=false
OPEN_FOLDER=false
STOP_RUNNING=false
INSTALL=false
PACKAGE_MODE="auto" # auto | deb | rpm | both | none

usage() {
    cat <<'EOF'
Usage: ./build.sh [OPTIONS]

Builds the release executable for AI Usage Monitor into ./dist/ai-usage-monitor
and packages it for .deb or .rpm based on the detected Linux distribution.

Options:
  -r, --run              Launch the built executable after building
  -o, --open-folder      Open the ./dist folder in the desktop file manager
  -s, --stop-running     Stop any running ai-usage-monitor process before copying
  -i, --install          Install to ~/.local/bin/ai-usage-monitor and add a desktop launcher
      --package <MODE>   Packaging mode: auto (default), deb, rpm, both, or none
      --deb              Shorthand for --package deb
      --rpm              Shorthand for --package rpm
      --no-package       Shorthand for --package none (binary only)
  -h, --help             Show this help message
EOF
}

# Colors (disabled automatically when stdout is not a TTY or NO_COLOR is set)
if [[ -t 1 && -z "${NO_COLOR:-}" ]]; then
    C_CYAN='\033[0;36m'
    C_GREEN='\033[0;32m'
    C_YELLOW='\033[0;33m'
    C_RED='\033[0;31m'
    C_GRAY='\033[0;90m'
    C_RESET='\033[0m'
else
    C_CYAN=''
    C_GREEN=''
    C_YELLOW=''
    C_RED=''
    C_GRAY=''
    C_RESET=''
fi

info()  { printf '%b%s%b\n' "$C_CYAN" "$*" "$C_RESET"; }
ok()    { printf '%b%s%b\n' "$C_GREEN" "$*" "$C_RESET"; }
warn()  { printf '%b%s%b\n' "$C_YELLOW" "$*" "$C_RESET"; }
err()   { printf '%b%s%b\n' "$C_RED" "$*" "$C_RESET" >&2; }
muted() { printf '%b%s%b\n' "$C_GRAY" "$*" "$C_RESET"; }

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
        --package)
            if [[ $# -lt 2 ]]; then
                err "Error: --package requires a value (auto, deb, rpm, both, or none)."
                exit 2
            fi
            PACKAGE_MODE="$2"
            shift 2
            ;;
        --package=*)
            PACKAGE_MODE="${1#*=}"
            shift
            ;;
        --deb)
            PACKAGE_MODE="deb"
            shift
            ;;
        --rpm)
            PACKAGE_MODE="rpm"
            shift
            ;;
        --no-package)
            PACKAGE_MODE="none"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            err "Unknown option: $1"
            usage >&2
            exit 2
            ;;
    esac
done

case "$PACKAGE_MODE" in
    auto|deb|rpm|both|none) ;;
    *)
        err "Invalid --package value '$PACKAGE_MODE'. Expected: auto, deb, rpm, both, or none."
        exit 2
        ;;
esac

# --- OS & Distribution Detection ---------------------------------------------

detect_linux_pkg_format() {
    local os_release="${OS_RELEASE_FILE:-/etc/os-release}"
    local id=""
    local id_like=""
    local pretty_name="Linux"

    if [[ -r "$os_release" ]]; then
        while IFS='=' read -r key val; do
            val="${val%\"}"
            val="${val#\"}"
            val="${val%\'}"
            val="${val#\'}"
            case "$key" in
                ID)          id="${val,,}" ;;
                ID_LIKE)     id_like="${val,,}" ;;
                PRETTY_NAME) pretty_name="$val" ;;
            esac
        done < "$os_release"
    fi

    DETECTED_DISTRO="$pretty_name"
    local combined=" $id $id_like "

    case "$id" in
        debian|ubuntu|linuxmint|pop|elementary|zorin|kali|raspbian|mx|deepin|neon)
            DETECTED_PKG_FORMAT="deb"
            return 0
            ;;
        fedora|rhel|centos|rocky|almalinux|ol|opensuse*|sles|nobara|bazzite|mageia|amzn)
            DETECTED_PKG_FORMAT="rpm"
            return 0
            ;;
    esac

    if [[ "$combined" == *" debian "* || "$combined" == *" ubuntu "* ]]; then
        DETECTED_PKG_FORMAT="deb"
        return 0
    fi
    if [[ "$combined" == *" fedora "* || "$combined" == *" rhel "* || "$combined" == *" suse "* || "$combined" == *" centos "* ]]; then
        DETECTED_PKG_FORMAT="rpm"
        return 0
    fi

    if command -v dpkg-deb >/dev/null 2>&1; then
        DETECTED_PKG_FORMAT="deb"
        return 0
    fi
    if command -v rpmbuild >/dev/null 2>&1; then
        DETECTED_PKG_FORMAT="rpm"
        return 0
    fi

    DETECTED_PKG_FORMAT="unsupported"
}

KERNEL_NAME="${BUILD_SH_UNAME:-$(uname -s)}"
DETECTED_DISTRO="$KERNEL_NAME"
DETECTED_PKG_FORMAT="unsupported"

if [[ "$KERNEL_NAME" != "Linux" ]]; then
    warn "Platform '$KERNEL_NAME' is not supported yet."
    case "$KERNEL_NAME" in
        MINGW*|MSYS*|CYGWIN*)
            muted "    On Windows, please run .\\build.ps1 in PowerShell instead."
            ;;
    esac
    exit 1
fi

detect_linux_pkg_format

# Allow dry-run OS detection checks (used for automated verification)
if [[ "${BUILD_SH_DETECT_ONLY:-0}" == "1" ]]; then
    echo "kernel=$KERNEL_NAME distro=$DETECTED_DISTRO format=$DETECTED_PKG_FORMAT"
    if [[ "$PACKAGE_MODE" == "auto" && "$DETECTED_PKG_FORMAT" == "unsupported" ]]; then
        warn "Packaging for '$DETECTED_DISTRO' is not supported yet."
    fi
    exit 0
fi

# --- Preflight Checks --------------------------------------------------------

cd "$PROJECT_ROOT"

info "==> Building AI Usage Monitor (release) on $DETECTED_DISTRO..."

if ! command -v cargo >/dev/null 2>&1; then
    if [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
        export PATH="${HOME}/.cargo/bin:${PATH}"
        muted "    Added ${HOME}/.cargo/bin to PATH"
    else
        err "Rust 'cargo' was not found on PATH. Install Rust from https://rustup.rs/ first."
        exit 1
    fi
fi

if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
    err "No C linker (cc/gcc/clang) was found on PATH. Install gcc or clang first."
    exit 1
fi

# --- Build Release Binary ----------------------------------------------------

cargo build --release --locked

BUILT_BIN="$PROJECT_ROOT/target/release/ai-usage-monitor"
if [[ ! -f "$BUILT_BIN" ]]; then
    err "Expected executable not found at $BUILT_BIN"
    exit 1
fi

DIST_DIR="$PROJECT_ROOT/dist"
mkdir -p "$DIST_DIR"
OUT_BIN="$DIST_DIR/ai-usage-monitor"

if [[ "$STOP_RUNNING" == true ]]; then
    if command -v pkill >/dev/null 2>&1; then
        if pkill -x "ai-usage-monitor" 2>/dev/null; then
            muted "    Stopped running ai-usage-monitor process"
            sleep 0.3
        fi
    fi
fi

# Replace atomically so overwriting never fails with ETXTBSY if an instance is running
TMP_BIN="${OUT_BIN}.tmp.$$"
cp -f "$BUILT_BIN" "$TMP_BIN"
chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$OUT_BIN"

SIZE_HUMAN="$(du -h "$OUT_BIN" | awk '{print $1}')"
echo ""
ok "Build succeeded! ($SIZE_HUMAN)"
warn "Run directly: $OUT_BIN"

# --- Optional Local User Install ---------------------------------------------

if [[ "$INSTALL" == true ]]; then
    LOCAL_BIN_DIR="${HOME}/.local/bin"
    LOCAL_APP_DIR="${HOME}/.local/share/applications"
    LOCAL_ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
    mkdir -p "$LOCAL_BIN_DIR" "$LOCAL_APP_DIR" "$LOCAL_ICON_DIR"

    INSTALLED_BIN="${LOCAL_BIN_DIR}/ai-usage-monitor"
    TMP_INST="${INSTALLED_BIN}.tmp.$$"
    cp -f "$OUT_BIN" "$TMP_INST"
    chmod 755 "$TMP_INST"
    mv -f "$TMP_INST" "$INSTALLED_BIN"

    ICON_SRC="${PROJECT_ROOT}/packaging/ai-usage-monitor.svg"
    ICON_DST="${LOCAL_ICON_DIR}/ai-usage-monitor.svg"
    if [[ -f "$ICON_SRC" ]]; then
        install -m 0644 "$ICON_SRC" "$ICON_DST"
    fi

    DESKTOP_SRC="${PROJECT_ROOT}/packaging/ai-usage-monitor.desktop"
    DESKTOP_DST="${LOCAL_APP_DIR}/ai-usage-monitor.desktop"
    if [[ -f "$DESKTOP_SRC" ]]; then
        sed "s|^Exec=.*|Exec=${INSTALLED_BIN}|" "$DESKTOP_SRC" > "$DESKTOP_DST"
        chmod 644 "$DESKTOP_DST"
    fi

    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$LOCAL_APP_DIR" >/dev/null 2>&1 || true
    fi

    ok "Installed to: ${INSTALLED_BIN}"
    muted "    Desktop launcher: ${DESKTOP_DST}"
    muted "    Application icon: ${ICON_DST}"
fi

# --- Optional .deb / .rpm Packaging ------------------------------------------

toml_section_value() {
    local section="$1"
    local key="$2"
    awk -v sec="$section" -v k="$key" '
        { sub(/\r$/, "") }
        /^\[/ { in_sec = ($0 == "[" sec "]"); next }
        in_sec && $0 ~ "^" k "[[:space:]]*=" {
            sub(/^[^"]*"/, "")
            sub(/".*$/, "")
            print
            exit
        }
    ' "$PROJECT_ROOT/Cargo.toml"
}

build_deb_with_dpkg() {
    local pkg_name pkg_version pkg_desc pkg_maintainer pkg_section pkg_priority arch
    pkg_name="$(toml_section_value "package" "name")"
    pkg_version="$(toml_section_value "package" "version")"
    pkg_desc="$(toml_section_value "package" "description")"
    pkg_maintainer="$(toml_section_value "package.metadata.deb" "maintainer")"
    pkg_section="$(toml_section_value "package.metadata.deb" "section")"
    pkg_priority="$(toml_section_value "package.metadata.deb" "priority")"

    pkg_name="${pkg_name:-ai-usage-monitor}"
    pkg_version="${pkg_version:-0.1.0}"
    pkg_desc="${pkg_desc:-AI Usage Monitor}"
    pkg_maintainer="${pkg_maintainer:-AI Usage Monitor Maintainers}"
    pkg_section="${pkg_section:-utils}"
    pkg_priority="${pkg_priority:-optional}"

    if command -v dpkg >/dev/null 2>&1; then
        arch="$(dpkg --print-architecture)"
    else
        case "$(uname -m)" in
            x86_64)    arch="amd64" ;;
            aarch64)   arch="arm64" ;;
            armv7l)    arch="armhf" ;;
            i386|i686) arch="i386" ;;
            *)         arch="$(uname -m)" ;;
        esac
    fi

    local deb_dir="$PROJECT_ROOT/target/debian"
    mkdir -p "$deb_dir"
    local deb_file="$deb_dir/${pkg_name}_${pkg_version}-1_${arch}.deb"

    local stage_dir
    stage_dir="$(mktemp -d)"
    (
        trap 'rm -rf "$stage_dir"' EXIT
        mkdir -p "$stage_dir/DEBIAN" \
                 "$stage_dir/usr/bin" \
                 "$stage_dir/usr/share/applications" \
                 "$stage_dir/usr/share/icons/hicolor/scalable/apps"
        chmod 0755 "$stage_dir" \
                   "$stage_dir/DEBIAN" \
                   "$stage_dir/usr" \
                   "$stage_dir/usr/bin" \
                   "$stage_dir/usr/share" \
                   "$stage_dir/usr/share/applications" \
                   "$stage_dir/usr/share/icons" \
                   "$stage_dir/usr/share/icons/hicolor" \
                   "$stage_dir/usr/share/icons/hicolor/scalable" \
                   "$stage_dir/usr/share/icons/hicolor/scalable/apps"

        install -m 0755 "$BUILT_BIN" "$stage_dir/usr/bin/$pkg_name"
        install -m 0644 "$PROJECT_ROOT/packaging/ai-usage-monitor.desktop" \
                "$stage_dir/usr/share/applications/ai-usage-monitor.desktop"
        install -m 0644 "$PROJECT_ROOT/packaging/ai-usage-monitor.svg" \
                "$stage_dir/usr/share/icons/hicolor/scalable/apps/ai-usage-monitor.svg"

        local auto_deps=""
        if command -v dpkg-shlibdeps >/dev/null 2>&1; then
            mkdir -p "$stage_dir/.shlibs/debian"
            printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$pkg_name" "$pkg_name" > "$stage_dir/.shlibs/debian/control"
            local shlibs_out
            shlibs_out="$(cd "$stage_dir/.shlibs" && dpkg-shlibdeps -O "$stage_dir/usr/bin/$pkg_name" 2>/dev/null || true)"
            auto_deps="$(printf '%s\n' "$shlibs_out" | sed -n 's/^shlibs:Depends=//p')"
            rm -rf "$stage_dir/.shlibs"
        fi

        local installed_size
        installed_size="$(du -sk "$stage_dir/usr" | awk '{print $1}')"

        {
            printf 'Package: %s\n' "$pkg_name"
            printf 'Version: %s-1\n' "$pkg_version"
            printf 'Architecture: %s\n' "$arch"
            printf 'Maintainer: %s\n' "$pkg_maintainer"
            printf 'Installed-Size: %s\n' "$installed_size"
            if [[ -n "$auto_deps" ]]; then
                printf 'Depends: %s\n' "$auto_deps"
            fi
            printf 'Section: %s\n' "$pkg_section"
            printf 'Priority: %s\n' "$pkg_priority"
            printf 'Description: %s\n' "$pkg_desc"
        } > "$stage_dir/DEBIAN/control"
        chmod 0644 "$stage_dir/DEBIAN/control"

        local dpkg_help
        dpkg_help="$(dpkg-deb --help 2>&1 || true)"
        if [[ "$dpkg_help" == *"--root-owner-group"* ]]; then
            dpkg-deb --root-owner-group --build "$stage_dir" "$deb_file" >/dev/null
        else
            dpkg-deb --build "$stage_dir" "$deb_file" >/dev/null
        fi
    )

    cp -f "$deb_file" "$DIST_DIR/"
    ok "Created .deb package: $DIST_DIR/$(basename "$deb_file")"
}

build_deb() {
    local strict="$1"
    if cargo deb --version >/dev/null 2>&1; then
        info "==> Packaging .deb (via cargo-deb)..."
        cargo deb --no-build --no-strip
        local latest_deb
        latest_deb="$(ls -t "$PROJECT_ROOT"/target/debian/*.deb 2>/dev/null | head -n 1 || true)"
        if [[ -n "$latest_deb" ]]; then
            cp -f "$latest_deb" "$DIST_DIR/"
            ok "Created .deb package: $DIST_DIR/$(basename "$latest_deb")"
        fi
        return 0
    fi

    if command -v dpkg-deb >/dev/null 2>&1; then
        info "==> Packaging .deb (via dpkg-deb)..."
        build_deb_with_dpkg
        return 0
    fi

    if [[ "$strict" == true ]]; then
        err "Neither 'cargo-deb' nor 'dpkg-deb' is available for .deb packaging. Install cargo-deb with: cargo install cargo-deb"
        exit 1
    fi
    warn "Skipping .deb package: neither 'cargo-deb' nor 'dpkg-deb' is installed (run: cargo install cargo-deb)."
    return 0
}

build_rpm_with_rpmbuild() {
    local pkg_name pkg_version pkg_desc pkg_license
    pkg_name="$(toml_section_value "package" "name")"
    pkg_version="$(toml_section_value "package" "version")"
    pkg_desc="$(toml_section_value "package" "description")"
    pkg_license="$(toml_section_value "package" "license")"

    pkg_name="${pkg_name:-ai-usage-monitor}"
    pkg_version="${pkg_version:-0.1.0}"
    pkg_desc="${pkg_desc:-AI Usage Monitor}"
    pkg_license="${pkg_license:-MIT}"

    local rpm_version="${pkg_version//-/~}"
    local rpm_desc="${pkg_desc//%/%%}"

    local target_override=""
    if command -v rpm >/dev/null 2>&1; then
        local detected_rpm_arch
        detected_rpm_arch="$(rpm --eval '%{_target_cpu}' 2>/dev/null || true)"
        case "$detected_rpm_arch" in
            amd64) target_override="x86_64" ;;
            arm64) target_override="aarch64" ;;
        esac
    fi

    local rpm_out_dir="$PROJECT_ROOT/target/generate-rpm"
    mkdir -p "$rpm_out_dir"

    local top_dir
    top_dir="$(mktemp -d)"
    (
        trap 'rm -rf "$top_dir"' EXIT
        mkdir -p "$top_dir/BUILD" \
                 "$top_dir/BUILDROOT" \
                 "$top_dir/RPMS" \
                 "$top_dir/SOURCES" \
                 "$top_dir/SPECS" \
                 "$top_dir/SRPMS"

        install -m 0755 "$BUILT_BIN" "$top_dir/SOURCES/$pkg_name"
        install -m 0644 "$PROJECT_ROOT/packaging/ai-usage-monitor.desktop" \
                "$top_dir/SOURCES/ai-usage-monitor.desktop"
        install -m 0644 "$PROJECT_ROOT/packaging/ai-usage-monitor.svg" \
                "$top_dir/SOURCES/ai-usage-monitor.svg"

        local spec_file="$top_dir/SPECS/${pkg_name}.spec"
        cat > "$spec_file" <<EOF
%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}

Name:           $pkg_name
Version:        $rpm_version
Release:        1
Summary:        $rpm_desc
License:        $pkg_license
Group:          Applications/System

%description
$rpm_desc

%install
mkdir -p "%{buildroot}/usr/bin"
mkdir -p "%{buildroot}/usr/share/applications"
mkdir -p "%{buildroot}/usr/share/icons/hicolor/scalable/apps"
install -m 0755 "%{_sourcedir}/$pkg_name" "%{buildroot}/usr/bin/$pkg_name"
install -m 0644 "%{_sourcedir}/ai-usage-monitor.desktop" "%{buildroot}/usr/share/applications/ai-usage-monitor.desktop"
install -m 0644 "%{_sourcedir}/ai-usage-monitor.svg" "%{buildroot}/usr/share/icons/hicolor/scalable/apps/ai-usage-monitor.svg"

%files
%defattr(-,root,root,-)
%attr(0755,root,root) /usr/bin/$pkg_name
%attr(0644,root,root) /usr/share/applications/ai-usage-monitor.desktop
%attr(0644,root,root) /usr/share/icons/hicolor/scalable/apps/ai-usage-monitor.svg
EOF

        local rpmbuild_args=(
            -bb
            --define "_topdir $top_dir"
        )
        if [[ -n "$target_override" ]]; then
            rpmbuild_args+=(--target "$target_override")
        fi
        rpmbuild_args+=("$spec_file")

        local rpm_log="$top_dir/rpmbuild.log"
        if ! rpmbuild "${rpmbuild_args[@]}" >"$rpm_log" 2>&1; then
            cat "$rpm_log" >&2
            err "rpmbuild failed while creating .rpm package."
            exit 1
        fi

        local built_rpm
        built_rpm="$(find "$top_dir/RPMS" -type f -name '*.rpm' | head -n 1 || true)"
        if [[ -z "$built_rpm" ]]; then
            err "rpmbuild completed but no .rpm file was found under $top_dir/RPMS"
            exit 1
        fi

        cp -f "$built_rpm" "$rpm_out_dir/"
        cp -f "$built_rpm" "$DIST_DIR/"
        ok "Created .rpm package: $DIST_DIR/$(basename "$built_rpm")"
    )
}

build_rpm_with_builtin() {
    local pkg_name pkg_version pkg_desc pkg_license rpm_arch
    pkg_name="$(toml_section_value "package" "name")"
    pkg_version="$(toml_section_value "package" "version")"
    pkg_desc="$(toml_section_value "package" "description")"
    pkg_license="$(toml_section_value "package" "license")"

    pkg_name="${pkg_name:-ai-usage-monitor}"
    pkg_version="${pkg_version:-0.1.0}"
    pkg_desc="${pkg_desc:-AI Usage Monitor}"
    pkg_license="${pkg_license:-MIT}"

    case "$(uname -m)" in
        x86_64|amd64)        rpm_arch="x86_64" ;;
        aarch64|arm64)       rpm_arch="aarch64" ;;
        armv7l)              rpm_arch="armv7hl" ;;
        i386|i486|i586|i686) rpm_arch="i686" ;;
        *)                   rpm_arch="$(uname -m)" ;;
    esac

    local rpm_version="${pkg_version//-/~}"
    local rpm_out_dir="$PROJECT_ROOT/target/generate-rpm"
    mkdir -p "$rpm_out_dir"
    local rpm_file="$rpm_out_dir/${pkg_name}-${rpm_version}-1.${rpm_arch}.rpm"

    cargo run --locked -p rpm-builder -- \
        --name "$pkg_name" \
        --version "$rpm_version" \
        --release "1" \
        --license "$pkg_license" \
        --arch "$rpm_arch" \
        --summary "$pkg_desc" \
        --description "$pkg_desc" \
        --bin "$BUILT_BIN" \
        --desktop "$PROJECT_ROOT/packaging/ai-usage-monitor.desktop" \
        --icon "$PROJECT_ROOT/packaging/ai-usage-monitor.svg" \
        --output "$rpm_file" \
        --auto-req

    cp -f "$rpm_file" "$DIST_DIR/"
    ok "Created .rpm package: $DIST_DIR/$(basename "$rpm_file")"
}

build_rpm() {
    local _strict="$1"
    if cargo generate-rpm --version >/dev/null 2>&1; then
        info "==> Packaging .rpm (via cargo-generate-rpm)..."
        cargo generate-rpm
        local latest_rpm
        latest_rpm="$(ls -t "$PROJECT_ROOT"/target/generate-rpm/*.rpm 2>/dev/null | head -n 1 || true)"
        if [[ -n "$latest_rpm" ]]; then
            cp -f "$latest_rpm" "$DIST_DIR/"
            ok "Created .rpm package: $DIST_DIR/$(basename "$latest_rpm")"
        fi
        return 0
    fi

    if command -v rpmbuild >/dev/null 2>&1; then
        info "==> Packaging .rpm (via rpmbuild)..."
        build_rpm_with_rpmbuild
        return 0
    fi

    info "==> Packaging .rpm (via bundled rpm-builder)..."
    build_rpm_with_builtin
}

case "$PACKAGE_MODE" in
    none)
        ;;
    deb)
        build_deb true
        ;;
    rpm)
        build_rpm true
        ;;
    both)
        build_deb true
        build_rpm true
        ;;
    auto)
        case "$DETECTED_PKG_FORMAT" in
            deb)
                build_deb false
                ;;
            rpm)
                build_rpm false
                ;;
            *)
                warn "Packaging for platform '$DETECTED_DISTRO' is not supported yet."
                ;;
        esac
        ;;
esac

# --- Post-Build Actions ------------------------------------------------------

if [[ "$OPEN_FOLDER" == true ]]; then
    if command -v xdg-open >/dev/null 2>&1; then
        nohup xdg-open "$DIST_DIR" >/dev/null 2>&1 &
    else
        warn "Could not open folder automatically ('xdg-open' not found)."
    fi
fi

if [[ "$RUN" == true ]]; then
    info "Launching AI Usage Monitor..."
    nohup "$OUT_BIN" >/dev/null 2>&1 &
fi
