#!/usr/bin/env bash
set -euo pipefail

PREFIX="/usr/local"
REMOVE_DKMS=0
PURGE=0

usage() {
    cat <<'EOF'
Usage: sudo ./uninstall.sh [OPTIONS]

Remove OpenSense daemon, GTK desktop app, desktop entry, icon, and systemd unit.

Options:
  --prefix <DIR>     Installation prefix used during install (default: /usr/local)
  --remove-dkms      Unload and remove the optional opensense-wmi DKMS kernel module
  --purge            Also delete /var/lib/opensense (machine settings and logs)
  -h, --help         Show this help text and exit
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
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
        --remove-dkms)
            REMOVE_DKMS=1
            shift
            ;;
        --purge)
            PURGE=1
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
    echo "error: uninstall.sh must be run as root (try: sudo $0)" >&2
    exit 1
fi

if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    if systemctl list-unit-files opensensed.service >/dev/null 2>&1; then
        echo "Stopping and disabling opensensed.service"
        systemctl disable --now opensensed.service || true
    fi
fi

rm -f /etc/systemd/system/opensensed.service
if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    systemctl daemon-reload || true
fi

rm -f "${PREFIX}/bin/opensense-service"
rm -f "${PREFIX}/bin/opensense-gtk"
rm -f /usr/share/applications/opensense.desktop
rm -f /etc/xdg/autostart/opensense-autostart.desktop
rm -f /usr/share/icons/hicolor/scalable/apps/opensense.svg

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi

rm -rf /run/opensense

if [[ "${REMOVE_DKMS}" -eq 1 ]]; then
    echo "Removing opensense-wmi DKMS module (if installed)"
    if [[ -d /sys/module/opensense_wmi ]]; then
        modprobe -r opensense_wmi || echo "warning: could not unload opensense_wmi" >&2
    fi
    if command -v dkms >/dev/null 2>&1; then
        declare -A seen_versions=()
        while read -r entry; do
            [[ -n "${entry}" ]] || continue
            [[ "${entry}" == opensense-wmi[/:,[:space:]]* ]] || continue
            # Handle both "opensense-wmi/0.9.0, ..." (newer dkms) and "opensense-wmi, 0.9.0, ..." (older dkms).
            version="${entry#opensense-wmi}"
            version="${version#[/:,]}"
            version="${version#"${version%%[![:space:]]*}"}"
            version="${version%%[:, ]*}"
            if [[ -n "${version}" && -z "${seen_versions[${version}]:-}" ]]; then
                seen_versions["${version}"]=1
                echo "Removing DKMS module opensense-wmi/${version}"
                dkms remove -m opensense-wmi -v "${version}" --all || true
            fi
        done < <(dkms status -m opensense-wmi 2>/dev/null || true)
    fi
    rm -rf /usr/src/opensense-wmi-*
    rm -f /etc/modules-load.d/opensense-wmi.conf
fi

if [[ "${PURGE}" -eq 1 ]]; then
    echo "Purging /var/lib/opensense"
    rm -rf /var/lib/opensense
elif [[ -d /var/lib/opensense ]]; then
    echo "note: preserved /var/lib/opensense (settings and logs). Re-run with --purge to remove it."
fi

echo "OpenSense uninstall complete."
