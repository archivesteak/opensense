#!/usr/bin/env bash
# Builds a portable GTK4 / libadwaita AppImage (OpenSense-<version>-<arch>.AppImage)
# using quick-sharun (recommended on an Arch Linux build host or container).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
ARCH="$(uname -m)"
OUT_DIR="${REPO_ROOT}/artifacts"
BIN_PATH="${REPO_ROOT}/target/release/opensense-gtk"
SHARUN_URL="https://raw.githubusercontent.com/pkgforge-dev/Anylinux-AppImages/refs/heads/main/useful-tools/quick-sharun.sh"
WORK_DIR=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin)
      [[ $# -ge 2 && -n "$2" ]] || { echo "Missing value for --bin" >&2; exit 1; }
      BIN_PATH="$2"
      shift 2
      ;;
    --out-dir)
      [[ $# -ge 2 && -n "$2" ]] || { echo "Missing value for --out-dir" >&2; exit 1; }
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--bin PATH] [--out-dir DIR]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

[[ -x "${BIN_PATH}" ]] || { echo "Binary not found or not executable: ${BIN_PATH}" >&2; exit 1; }
BIN_PATH="$(cd "$(dirname "${BIN_PATH}")" && pwd)/$(basename "${BIN_PATH}")"

VERSION="$(python3 - "${REPO_ROOT}/Cargo.toml" <<'PY'
import re, sys
text = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r'^version\s*=\s*"([^"]+)"', text, re.M)
if not m:
    raise SystemExit("Could not determine workspace version from Cargo.toml")
print(m.group(1))
PY
)"

WORK_DIR="$(mktemp -d -t opensense-appimage-XXXXXX)"
cleanup() {
  if [[ -n "${WORK_DIR}" && -d "${WORK_DIR}" ]]; then
    rm -rf "${WORK_DIR}"
  fi
}
trap cleanup EXIT

mkdir -p "${OUT_DIR}"
OUT_DIR="$(cd "${OUT_DIR}" && pwd)"

cd "${WORK_DIR}"
echo "Downloading quick-sharun..."
curl -fsSL "${SHARUN_URL}" -o ./quick-sharun
chmod +x ./quick-sharun

export ARCH
export APPIMAGE_EXTRACT_AND_RUN=1
export DEPLOY_GTK=1
export DEPLOY_GDK=1
export ICON="${REPO_ROOT}/resources/OpenSense.svg"
export DESKTOP="${REPO_ROOT}/packaging/linux/flatpak/io.github.archivesteak.OpenSense.desktop"
export OUTPATH="${OUT_DIR}"
export OUTNAME="OpenSense-${VERSION}-${ARCH}.AppImage"
export UPINFO="gh-releases-zsync|archivesteak|opensense|latest|OpenSense-*-${ARCH}.AppImage.zsync"

echo "Bundling ${BIN_PATH} with quick-sharun (DEPLOY_GTK=1)..."
./quick-sharun "${BIN_PATH}"

echo "Building AppImage: ${OUTPATH}/${OUTNAME}"
./quick-sharun --make-appimage

ls -lh "${OUTPATH}/${OUTNAME}"*
