#!/usr/bin/env bash
# Builds a self-contained single-file Flatpak bundle (OpenSense-<version>-x86_64.flatpak)
# offline inside flatpak-builder's sandbox by vendoring Cargo crates into a temp staging dir.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
APP_ID="io.github.archivesteak.OpenSense"
OUT_DIR="${REPO_ROOT}/artifacts"
WORK_DIR=""
ARCH="$(uname -m)"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      [[ $# -ge 2 && -n "$2" ]] || { echo "Missing value for --out-dir" >&2; exit 1; }
      OUT_DIR="$2"
      shift 2
      ;;
    --arch)
      [[ $# -ge 2 && -n "$2" ]] || { echo "Missing value for --arch" >&2; exit 1; }
      ARCH="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--out-dir DIR] [--arch ARCH]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

VERSION="$(cargo metadata --manifest-path "${REPO_ROOT}/Cargo.toml" --no-deps --format-version 1 \
  | python3 -c 'import json,sys; pkgs=json.load(sys.stdin)["packages"]; print(next(p["version"] for p in pkgs if p["name"]=="opensense-gtk"))')"

WORK_DIR="$(mktemp -d -t opensense-flatpak-XXXXXX)"
cleanup() {
  if [[ -n "${WORK_DIR}" && -d "${WORK_DIR}" ]]; then
    rm -rf "${WORK_DIR}"
  fi
}
trap cleanup EXIT

STAGE="${WORK_DIR}/src"
mkdir -p "${STAGE}" "${OUT_DIR}"

echo "Staging source tree for Flatpak build (${APP_ID} ${VERSION}, ${ARCH})..."
tar -C "${REPO_ROOT}" \
  --exclude='.git' \
  --exclude='target' \
  --exclude='artifacts' \
  -cf - . | tar -C "${STAGE}" -xf -

echo "Vendoring Cargo dependencies for offline sandbox build..."
(
  cd "${STAGE}"
  # Vendor full workspace lockfile graph so cargo --offline --locked succeeds cleanly inside Flatpak.
  cargo vendor --locked vendor > vendor-config.toml
)

echo "Running flatpak-builder..."
flatpak-builder \
  --user \
  --force-clean \
  --disable-rofiles-fuse \
  --state-dir="${WORK_DIR}/state" \
  --repo="${WORK_DIR}/repo" \
  "${WORK_DIR}/build" \
  "${STAGE}/packaging/linux/flatpak/${APP_ID}.yml"

BUNDLE="${OUT_DIR}/OpenSense-${VERSION}-${ARCH}.flatpak"
echo "Creating single-file bundle: ${BUNDLE}"
flatpak build-bundle \
  "${WORK_DIR}/repo" \
  "${BUNDLE}" \
  "${APP_ID}"

ls -lh "${BUNDLE}"
