#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

PREFIX="/usr/local"
BIN_DIR="${REPO_ROOT}/target/release"
WITH_DKMS=0
ENABLE_SERVICE=1
INSTALL_AUTOSTART=0

usage() {
    cat <<'EOF'
Usage: sudo ./install.sh [OPTIONS]

Install OpenSense daemon, GTK desktop app, desktop entry, icon, and systemd unit.

Options:
  --bin-dir <DIR>    Directory containing built binaries (default: <repo>/target/release)
  --prefix <DIR>     Installation prefix for binaries (default: /usr/local)
  --with-dkms        Build and install the optional opensense-wmi kernel module via DKMS
  --autostart        Install XDG autostart entry to /etc/xdg/autostart/
  --no-enable        Install opensensed.service without enabling or starting it
  -h, --help         Show this help text and exit
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --bin-dir)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: missing directory after --bin-dir" >&2; exit 2; }
            BIN_DIR="$2"
            shift 2
            ;;
        --bin-dir=*)
            BIN_DIR="${1#*=}"
            [[ -n "${BIN_DIR}" ]] || { echo "error: empty directory after --bin-dir=" >&2; exit 2; }
            shift
            ;;
        --prefix)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: missing directory after --prefix" >&2; exit 2; }
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#*=}"
            [[ -n "${PREFIX}" ]] || { echo "error: empty directory after --prefix=" >&2; exit 2; }
            shift
            ;;
        --with-dkms)
            WITH_DKMS=1
            shift
            ;;
        --autostart)
            INSTALL_AUTOSTART=1
            shift
            ;;
        --no-enable)
            ENABLE_SERVICE=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ "${PREFIX}" != "/" ]]; then
    PREFIX="${PREFIX%/}"
fi

if [[ "${EUID}" -ne 0 ]]; then
    echo "error: install.sh must be run as root (try: sudo $0)" >&2
    exit 1
fi

SERVICE_BIN="${BIN_DIR}/opensense-service"
GTK_BIN="${BIN_DIR}/opensense-gtk"
ICON_SRC="${REPO_ROOT}/resources/OpenSense.svg"

if [[ ! -x "${SERVICE_BIN}" ]]; then
    echo "error: ${SERVICE_BIN} not found or not executable." >&2
    echo "Build it first with: cargo build --release -p opensense-service" >&2
    exit 1
fi

echo "Installing opensense-service -> ${PREFIX}/bin/opensense-service"
install -Dm755 "${SERVICE_BIN}" "${PREFIX}/bin/opensense-service"

if [[ -x "${GTK_BIN}" ]]; then
    echo "Installing opensense-gtk -> ${PREFIX}/bin/opensense-gtk"
    install -Dm755 "${GTK_BIN}" "${PREFIX}/bin/opensense-gtk"
else
    echo "warning: ${GTK_BIN} not found; skipping GUI binary." >&2
fi

if [[ -f "${ICON_SRC}" ]]; then
    echo "Installing icon -> /usr/share/icons/hicolor/scalable/apps/opensense.svg"
    install -Dm644 "${ICON_SRC}" "/usr/share/icons/hicolor/scalable/apps/opensense.svg"
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
    fi
else
    echo "warning: icon not found at ${ICON_SRC}; skipping." >&2
fi

replace_exec_line() {
    local src="$1"
    local dst="$2"
    local new_exec="$3"
    local line
    : > "${dst}"
    while IFS= read -r line || [[ -n "${line}" ]]; do
        if [[ "${line}" == Exec=* ]]; then
            printf 'Exec=%s\n' "${new_exec}" >> "${dst}"
        else
            printf '%s\n' "${line}" >> "${dst}"
        fi
    done < "${src}"
    chmod 0644 "${dst}"
}

replace_exec_start_line() {
    local src="$1"
    local dst="$2"
    local new_exec="$3"
    local line
    : > "${dst}"
    while IFS= read -r line || [[ -n "${line}" ]]; do
        if [[ "${line}" == ExecStart=* ]]; then
            printf 'ExecStart=%s\n' "${new_exec}" >> "${dst}"
        else
            printf '%s\n' "${line}" >> "${dst}"
        fi
    done < "${src}"
    chmod 0644 "${dst}"
}

echo "Installing desktop entry -> /usr/share/applications/opensense.desktop"
if [[ "${PREFIX}" == "/usr/local" ]]; then
    install -Dm644 "${SCRIPT_DIR}/opensense.desktop" "/usr/share/applications/opensense.desktop"
else
    install -d -m 0755 /usr/share/applications
    replace_exec_line "${SCRIPT_DIR}/opensense.desktop" "/usr/share/applications/opensense.desktop" "${PREFIX}/bin/opensense-gtk"
fi
if [[ "${INSTALL_AUTOSTART}" -eq 1 ]]; then
    echo "Installing autostart entry -> /etc/xdg/autostart/opensense-autostart.desktop"
    if [[ "${PREFIX}" == "/usr/local" ]]; then
        install -Dm644 "${SCRIPT_DIR}/opensense-autostart.desktop" "/etc/xdg/autostart/opensense-autostart.desktop"
    else
        install -d -m 0755 /etc/xdg/autostart
        replace_exec_line "${SCRIPT_DIR}/opensense-autostart.desktop" "/etc/xdg/autostart/opensense-autostart.desktop" "${PREFIX}/bin/opensense-gtk --minimized"
    fi
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi

UNIT_DST="/etc/systemd/system/opensensed.service"
echo "Installing systemd unit -> ${UNIT_DST}"
if [[ "${PREFIX}" == "/usr/local" ]]; then
    install -Dm644 "${SCRIPT_DIR}/opensensed.service" "${UNIT_DST}"
else
    install -d -m 0755 /etc/systemd/system
    replace_exec_start_line "${SCRIPT_DIR}/opensensed.service" "${UNIT_DST}" "${PREFIX}/bin/opensense-service"
fi

if [[ "${WITH_DKMS}" -eq 1 ]]; then
    DKMS_SRC="${REPO_ROOT}/kernel/opensense-wmi"
    if [[ ! -d "${DKMS_SRC}" || ! -f "${DKMS_SRC}/dkms.conf" ]]; then
        echo "error: DKMS source or dkms.conf not found at ${DKMS_SRC}" >&2
        exit 1
    fi
    if ! command -v dkms >/dev/null 2>&1; then
        echo "error: dkms is not installed (install dkms and your kernel headers)." >&2
        exit 1
    fi

    DKMS_NAME="$(sed -n 's/^PACKAGE_NAME="\?\([^"]*\)"\?/\1/p' "${DKMS_SRC}/dkms.conf" | head -n 1)"
    DKMS_VERSION="$(sed -n 's/^PACKAGE_VERSION="\?\([^"]*\)"\?/\1/p' "${DKMS_SRC}/dkms.conf" | head -n 1)"
    MOD_NAME="$(sed -n 's/^BUILT_MODULE_NAME\[0\]="\?\([^"]*\)"\?/\1/p' "${DKMS_SRC}/dkms.conf" | head -n 1)"
    DKMS_NAME="${DKMS_NAME:-opensense-wmi}"
    MOD_NAME="${MOD_NAME:-opensense_wmi}"
    if [[ -z "${DKMS_VERSION}" ]]; then
        echo "error: could not determine PACKAGE_VERSION from ${DKMS_SRC}/dkms.conf" >&2
        exit 1
    fi

    DKMS_DST="/usr/src/${DKMS_NAME}-${DKMS_VERSION}"
    echo "Installing DKMS module ${DKMS_NAME}/${DKMS_VERSION} -> ${DKMS_DST}"
    DKMS_STATUS="$(dkms status -m "${DKMS_NAME}" -v "${DKMS_VERSION}" 2>/dev/null || true)"
    if [[ "${DKMS_STATUS}" == *"${DKMS_NAME}"* ]]; then
        dkms remove -m "${DKMS_NAME}" -v "${DKMS_VERSION}" --all
    fi
    rm -rf "${DKMS_DST}"
    cp -r "${DKMS_SRC}" "${DKMS_DST}"
    find "${DKMS_DST}" -type d -exec chmod 0755 {} +
    find "${DKMS_DST}" -type f -exec chmod 0644 {} +
    dkms add -m "${DKMS_NAME}" -v "${DKMS_VERSION}"
    dkms build -m "${DKMS_NAME}" -v "${DKMS_VERSION}"
    dkms install -m "${DKMS_NAME}" -v "${DKMS_VERSION}"

    if [[ -f "${DKMS_SRC}/opensense-wmi.conf" ]]; then
        install -Dm644 "${DKMS_SRC}/opensense-wmi.conf" /etc/modules-load.d/opensense-wmi.conf
    else
        install -d -m 0755 /etc/modules-load.d
        printf '%s\n' "${MOD_NAME}" > /etc/modules-load.d/opensense-wmi.conf
        chmod 0644 /etc/modules-load.d/opensense-wmi.conf
    fi
    if ! modprobe "${MOD_NAME}"; then
        echo "warning: could not load ${MOD_NAME} (check Secure Boot or dmesg)." >&2
    fi
fi

if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    systemctl daemon-reload
    if [[ "${ENABLE_SERVICE}" -eq 1 ]]; then
        echo "Enabling and starting opensensed.service"
        systemctl enable --now opensensed.service
    else
        echo "Skipping enable/start (--no-enable). Enable later with: sudo systemctl enable --now opensensed.service"
    fi
else
    echo "note: systemd is not active; skipping systemctl daemon-reload/enable."
fi

echo "OpenSense installation complete."
