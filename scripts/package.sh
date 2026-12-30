#!/usr/bin/env bash
# Local packaging helper (docs/09 §1 Milestone 5, "パッケージングの拡張").
#
# Usage: scripts/package.sh [macos|linux] [--skip-build]
#
#   macos  Build dist/Browser.app and dist/browser-<version>-<target>.app.tar.gz
#   linux  Build dist/browser-<version>-<arch>.AppDir and its .tar.gz archive;
#          also produces dist/browser-<version>-<arch>.AppImage when
#          appimagetool is on PATH.
#
# The target defaults to the host OS. The release binary is built with
# `cargo build --release --locked -p browser-app` unless --skip-build is given.
# Outputs go to dist/ (gitignored via /dist/ in .gitignore).
#
# Environment overrides:
#   BROWSER_BIN            Release binary path (default: target/release/browser)
#   BROWSER_TARGET_TRIPLE  Target triple used in artifact names (default: host triple)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

APP_NAME="Browser"
BINARY_NAME="browser"
# Keep in sync with browser_common::app_info::APP_ID.
BUNDLE_ID="dev.local.browser"

usage() {
    cat <<'EOF'
Usage: scripts/package.sh [macos|linux] [--skip-build]

  macos         Create dist/Browser.app and dist/browser-<version>-<target>.app.tar.gz
  linux         Create dist/browser-<version>-<arch>.AppDir (+ .tar.gz, optional .AppImage)
  --skip-build  Reuse an existing target/release/browser (or $BROWSER_BIN)
EOF
}

TARGET=""
SKIP_BUILD=0
for arg in "$@"; do
    case "${arg}" in
        macos|linux)
            if [[ -n "${TARGET}" && "${TARGET}" != "${arg}" ]]; then
                echo "error: conflicting targets: ${TARGET} and ${arg}" >&2
                usage >&2
                exit 2
            fi
            TARGET="${arg}"
            ;;
        --skip-build)
            SKIP_BUILD=1
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown argument: ${arg}" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ -z "${TARGET}" ]]; then
    case "$(uname -s)" in
        Darwin) TARGET="macos" ;;
        Linux) TARGET="linux" ;;
        *)
            echo "error: unsupported host OS: $(uname -s) (supported: macOS, Linux)" >&2
            exit 1
            ;;
    esac
fi

HOST_OS="$(uname -s)"
if [[ "${TARGET}" == "macos" && "${HOST_OS}" != "Darwin" ]]; then
    echo "error: target 'macos' requires macOS host (current host: ${HOST_OS})" >&2
    exit 1
fi
if [[ "${TARGET}" == "linux" && "${HOST_OS}" != "Linux" ]]; then
    echo "error: target 'linux' requires Linux host (current host: ${HOST_OS})" >&2
    exit 1
fi

VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
if [[ -z "${VERSION}" ]]; then
    echo "error: could not read [workspace.package] version from Cargo.toml" >&2
    exit 1
fi

file_size() {
    local path="$1"
    if stat -c %s "${path}" >/dev/null 2>&1; then
        stat -c %s "${path}"
    else
        stat -f %z "${path}"
    fi
}

report() {
    local path="$1"
    echo "  ${path} ($(file_size "${path}") bytes)"
}

TARGET_TRIPLE="${BROWSER_TARGET_TRIPLE:-}"
if [[ -z "${TARGET_TRIPLE}" ]]; then
    if command -v rustc >/dev/null 2>&1; then
        TARGET_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
    fi
fi
if [[ -z "${TARGET_TRIPLE}" ]]; then
    case "${HOST_OS}:$(uname -m)" in
        Darwin:arm64) TARGET_TRIPLE="aarch64-apple-darwin" ;;
        Darwin:x86_64) TARGET_TRIPLE="x86_64-apple-darwin" ;;
        Linux:x86_64) TARGET_TRIPLE="x86_64-unknown-linux-gnu" ;;
        Linux:aarch64|Linux:arm64) TARGET_TRIPLE="aarch64-unknown-linux-gnu" ;;
        *)
            echo "error: could not determine target triple for ${HOST_OS}/$(uname -m)" >&2
            exit 1
            ;;
    esac
fi

case "${TARGET_TRIPLE}" in
    x86_64-*) ARCH="x86_64" ;;
    aarch64-*|arm64-*) ARCH="aarch64" ;;
    *)
        ARCH="$(uname -m)"
        if [[ "${ARCH}" == "arm64" ]]; then
            ARCH="aarch64"
        fi
        ;;
esac

BIN="${BROWSER_BIN:-target/release/${BINARY_NAME}}"
if [[ "${SKIP_BUILD}" -eq 0 ]]; then
    echo "== Building release binary =="
    cargo build --release --locked -p browser-app
fi
if [[ ! -x "${BIN}" ]]; then
    echo "error: release binary not found: ${BIN} (run without --skip-build)" >&2
    exit 1
fi

mkdir -p dist
TEMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/browser-package-XXXXXX")"
trap 'rm -rf "${TEMP_DIR}"' EXIT

package_macos() {
    local app="${TEMP_DIR}/${APP_NAME}.app"
    local dest="dist/${APP_NAME}.app"
    local archive="dist/${BINARY_NAME}-${VERSION}-${TARGET_TRIPLE}.app.tar.gz"

    echo "== Packaging macOS .app bundle =="
    mkdir -p "${app}/Contents/MacOS" "${app}/Contents/Resources"
    cp "${BIN}" "${app}/Contents/MacOS/${BINARY_NAME}"
    chmod +x "${app}/Contents/MacOS/${BINARY_NAME}"
    cp LICENSE-MIT LICENSE-APACHE "${app}/Contents/Resources/"

    cat > "${app}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>${APP_NAME}</string>
    <key>CFBundleDisplayName</key>
    <string>${APP_NAME}</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleExecutable</key>
    <string>${BINARY_NAME}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

    rm -rf "${dest}"
    mv "${app}" "${dest}"
    rm -f "${archive}"
    COPYFILE_DISABLE=1 tar -czf "${archive}" --exclude '.DS_Store' -C dist "${APP_NAME}.app"

    echo "Produced:"
    report "${dest}"
    report "${archive}"
}

package_linux() {
    local appdir_name="${BINARY_NAME}-${VERSION}-${ARCH}.AppDir"
    local appdir="${TEMP_DIR}/${appdir_name}"
    local dest="dist/${appdir_name}"
    local archive="dist/${appdir_name}.tar.gz"
    local appimage="dist/${BINARY_NAME}-${VERSION}-${ARCH}.AppImage"

    echo "== Packaging Linux AppDir =="
    mkdir -p "${appdir}/usr/bin" "${appdir}/usr/share/applications"

    cat > "${appdir}/AppRun" <<'EOF'
#!/bin/sh
HERE="$(cd "$(dirname "$0")" && pwd)"
exec "${HERE}/usr/bin/browser" "$@"
EOF
    chmod +x "${appdir}/AppRun"

    cat > "${appdir}/${BINARY_NAME}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=${APP_NAME}
Exec=${BINARY_NAME}
Icon=${BINARY_NAME}
Categories=Network;WebBrowser;
Terminal=false
EOF
    cp "${appdir}/${BINARY_NAME}.desktop" "${appdir}/usr/share/applications/${BINARY_NAME}.desktop"

    cp "${BIN}" "${appdir}/usr/bin/${BINARY_NAME}"
    chmod +x "${appdir}/usr/bin/${BINARY_NAME}"
    cp LICENSE-MIT LICENSE-APACHE "${appdir}/"

    rm -rf "${dest}"
    mv "${appdir}" "${dest}"
    rm -f "${archive}"
    tar -czf "${archive}" -C dist "${appdir_name}"

    echo "Produced:"
    report "${dest}"
    report "${archive}"

    if command -v appimagetool >/dev/null 2>&1; then
        echo "== Building AppImage with appimagetool =="
        rm -f "${appimage}"
        ARCH="${ARCH}" appimagetool "${dest}" "${appimage}"
        report "${appimage}"
    else
        echo "note: appimagetool not found on PATH; skipping AppImage creation."
        echo "      Install appimagetool and run: ARCH=${ARCH} appimagetool ${dest} ${appimage}"
        echo "      Note: the .desktop file references Icon=${BINARY_NAME}; provide an icon asset"
        echo "      (e.g. usr/share/icons/hicolor/256x256/apps/${BINARY_NAME}.png) before building an AppImage."
    fi
}

case "${TARGET}" in
    macos) package_macos ;;
    linux) package_linux ;;
esac

echo "Packaging complete (dist/ is gitignored)."
