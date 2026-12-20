# OpenSense on Linux

This directory contains the systemd unit, desktop entries, installer, and uninstaller for running OpenSense on Linux:

- `opensensed.service` — systemd daemon unit (`Type=notify`) running `opensense-service`
- `opensense.desktop` — application menu entry for `opensense-gtk`
- `opensense-autostart.desktop` — optional XDG autostart template (`--minimized`)
- `install.sh` — installs binaries, SVG icon, desktop entries, systemd unit, and optionally the `opensense-wmi` DKMS kernel module
- `uninstall.sh` — stops/disables the daemon and removes installed files (optional `--remove-dkms` and `--purge`)

## Build Prerequisites

### Debian / Ubuntu

```bash
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libudev-dev dkms linux-headers-"$(uname -r)"
```

### Fedora

```bash
sudo dnf install gcc pkgconf-pkg-config gtk4-devel libadwaita-devel systemd-devel dkms kernel-devel
```

### Arch Linux

```bash
sudo pacman -S base-devel pkgconf gtk4 libadwaita systemd-libs dkms linux-headers
```

## Building

From the repository root:

```bash
cargo build --release -p opensense-service -p opensense-gtk
```

(If you only want the daemon, omit `-p opensense-gtk`.)

## Installing

### Flatpak and AppImage (UI Client)

Both **Flatpak** and **AppImage** package the `opensense-gtk` desktop client only — because Flatpak is sandboxed and AppImage runs unprivileged, you still need the host `opensensed.service` daemon (and `opensense-wmi` kernel module) installed to control laptop hardware.

#### Flatpak

```bash
flatpak install --user OpenSense-<version>-x86_64.flatpak
flatpak run io.github.archivesteak.OpenSense
```

The Flatpak manifest (`packaging/linux/flatpak/io.github.archivesteak.OpenSense.yml`) requests `--filesystem=/run/opensense` so the client can connect to `/run/opensense/opensense.sock`. To build a single-file `.flatpak` bundle locally:

```bash
./packaging/linux/flatpak/build-flatpak.sh
```

*(Note: inside Flatpak, the in-app "Start automatically on login" toggle writes inside the sandbox unless `xdg-config/autostart:create` is granted; use your desktop environment's Startup Applications settings or `--autostart` instead.)*

#### AppImage

```bash
chmod +x OpenSense-<version>-x86_64.AppImage
./OpenSense-<version>-x86_64.AppImage
```

To build locally (recommended on Arch Linux or an `archlinux:latest` container via `quick-sharun`):

```bash
cargo build --release -p opensense-gtk
./packaging/linux/appimage/build-appimage.sh
```

### Daemon + Kernel Module (`opensense-service` + `opensense-wmi`)

From a release tarball (`OpenSense-<version>-linux-daemon-x86_64.tar.gz`) or a local release build:

```bash
sudo ./packaging/linux/install.sh
```

Useful flags:

| Flag | Description |
| --- | --- |
| `--bin-dir <DIR>` | Directory containing built binaries (default: `<repo>/target/release`) |
| `--prefix <DIR>` | Installation prefix for binaries (default: `/usr/local`) |
| `--with-dkms` | Build, install, and load `kernel/opensense-wmi` via DKMS and persist it in `/etc/modules-load.d/opensense-wmi.conf` |
| `--autostart` | Install `/etc/xdg/autostart/opensense-autostart.desktop` |
| `--no-enable` | Install `opensensed.service` without enabling or starting it |

## Managing the Daemon

```bash
sudo systemctl status opensensed.service
sudo systemctl restart opensensed.service
journalctl -u opensensed.service -f
```

`opensense-service` accepts the following CLI flags:

| Flag | Environment variable | Default | Description |
| --- | --- | --- | --- |
| `--socket <PATH>` | `OPENSENSE_SOCKET` | `/run/opensense/opensense.sock` | Unix domain socket path |
| `--data-dir <PATH>` | `OPENSENSE_DATA_DIR` | `/var/lib/opensense` | Settings and logs directory |
| `--simulate` | — | off | Run with `SimulatedLinuxMachine` instead of real hardware |
| `-v`, `--verbose` | — | off | Include info and debug logs from `opensense*` crates |
| `-h`, `--help` | — | — | Show CLI help and exit |
| `-V`, `--version` | — | — | Show version and exit |

## WSL2 / Development Testing (Simulated Mode)

You can test the daemon and client end to end without Acer hardware or root rights using `--simulate` and custom paths:

```bash
# Terminal 1: start simulated daemon
cargo run -p opensense-service -- \
  --simulate \
  --verbose \
  --socket /tmp/opensense.sock \
  --data-dir /tmp/opensense-data

# Terminal 2: launch the client against the simulated socket
OPENSENSE_SOCKET=/tmp/opensense.sock cargo run -p opensense-gtk
```

On minimal WSL2 installations without systemd, `opensense-service` logs an info message that system D-Bus is unavailable and continues running cleanly without sleep/resume notifications. Stop it with `Ctrl+C` (`SIGINT`) or `SIGTERM` to verify graceful shutdown and settings persistence in `/tmp/opensense-data`.

## Uninstalling

```bash
sudo ./packaging/linux/uninstall.sh
```

Optional flags:

- `--remove-dkms` — unload and remove the `opensense-wmi` DKMS module and `/etc/modules-load.d/opensense-wmi.conf`
- `--purge` — also delete `/var/lib/opensense` (machine settings and logs)

## Troubleshooting

- **Daemon exits immediately with socket error:** Verify no other `opensense-service` instance owns `/run/opensense/opensense.sock`, and check `journalctl -u opensensed.service`.
- **Client refuses to connect to the socket:** For security, clients check `SO_PEERCRED` on the socket. On the default path `/run/opensense/opensense.sock`, the daemon must run as root (uid 0). On custom test paths, the daemon must run as root or as your own user.
- **Logs:** The daemon logs to both stderr (journald under systemd) and `<data-dir>/logs/service-YYYYMMDD.log` (7 days retained). Start manually with `--verbose` or add a systemd drop-in (`sudo systemctl edit opensensed.service`) with `ExecStart=/usr/local/bin/opensense-service --verbose` for debug output.
- **No sleep/resume events:** Verify `dbus.service` and `systemd-logind` are active (`systemctl status dbus systemd-logind`).
- **`opensense-wmi` fails to load:** Check `dmesg | tail` and ensure matching kernel headers are installed. On UEFI systems with Secure Boot enabled, the DKMS module must be signed with an enrolled MOK key.
