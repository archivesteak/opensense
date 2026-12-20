# opensense-wmi

Companion Linux ACPI-WMI kernel module for OpenSense. Exposes Acer's gaming,
action, battery, event, and BIOS settings WMI interfaces through the
root-only misc character device `/dev/opensense-wmi`.

## Supported WMI GUIDs

| Class enum | ID | GUID | Acer WMI class |
| --- | ---: | --- | --- |
| `OPENSENSE_WMI_CLASS_GAMING` | `0` | `7A4DDFE7-5B5D-40B4-8595-4408E0CC7F56` | `AcerGamingFunction` |
| `OPENSENSE_WMI_CLASS_ACTION` | `1` | `61EF69EA-865C-4BC3-A502-A0DEBA0CB531` | `APGeAction` |
| `OPENSENSE_WMI_CLASS_BATTERY` | `2` | `79772EC5-04B1-4BFD-843C-61E7F77B6CC9` | `BatteryControl` |
| `OPENSENSE_WMI_CLASS_EVENT` | `3` | `676AA15E-6A47-4D9F-A2CC-1E6D18D14026` | `APGeEvent` |
| `OPENSENSE_WMI_CLASS_BIOS_METHOD` | `4` | `48E699DB-C63C-4472-9468-4B4189905D24` | `MethodForPowerShell` |
| `OPENSENSE_WMI_CLASS_BIOS_LIST` | `5` | `FDAE8C0C-6FA2-49C3-87A0-97483BE485F2` | `ListBIOSSettings` |

Only a subset of GUIDs needs to be present on a given laptop. Every probed
class sets its corresponding bit (`1U << class_id`) in `present_mask`.

## Building and Installing

### Manual build

Requires Linux kernel headers matching the target kernel (`linux-headers-*`).
Note: Linux Kbuild does not support spaces in the module source path; if the
repository lives under a path with spaces, copy `kernel/opensense-wmi` to a
path without spaces (such as `/tmp/opensense-wmi` or `/usr/src/opensense-wmi-0.9.0`)
before running `make`.

```sh
make
sudo make install
sudo modprobe opensense_wmi
```

To build against a specific kernel header tree:

```sh
make KDIR=/lib/modules/<kernel-version>/build KVERSION=<kernel-version>
```

### DKMS installation

```sh
sudo cp -r . /usr/src/opensense-wmi-0.9.0
sudo dkms add -m opensense-wmi -v 0.9.0
sudo dkms build -m opensense-wmi -v 0.9.0
sudo dkms install -m opensense-wmi -v 0.9.0
```

To load automatically at boot:

```sh
sudo install -m 0644 opensense-wmi.conf /etc/modules-load.d/opensense-wmi.conf
```

## Module Parameters

- `force_register` (`bool`, default `false`): register `/dev/opensense-wmi`
  even when no matching Acer WMI GUIDs are probed (useful for testing and
  inspecting the UAPI on non-Acer systems or containers).

## Coexistence with `acer-wmi`

Mainline Linux ships `acer-wmi`, which registers legacy handlers for
`APGeEvent` (`676AA15E-6A47-4D9F-A2CC-1E6D18D14026`) and calls methods on
`AcerGamingFunction` (`7A4DDFE7-5B5D-40B4-8595-4408E0CC7F56`).

- By default, `opensense_wmi` binds to any of the six GUIDs that are not
  already exclusively claimed by another `wmi_driver`.
- If `acer-wmi` owns `APGeEvent` or interferes with gaming/fan mode writes,
  install `modprobe-opensense-wmi.conf` to `/etc/modprobe.d/opensense-wmi.conf`
  and uncomment `blacklist acer_wmi` (or configure `softdep`), then rebuild
  initramfs if needed and reboot.

Note: `opensense_wmi` logs whether `APGeEvent` is active via bit 0
(`OPENSENSE_WMI_FLAG_EVENT_ACTIVE`) of `opensense_wmi_info.flags`.

## UAPI Reference (`opensense_wmi.h`)

The character device `/dev/opensense-wmi` is created with mode `0600` and
enforces `CAP_SYS_ADMIN` in `open()`.

- Magic: `'O'` (`0x4F`)
- ABI version: `1` (`OPENSENSE_WMI_ABI_VERSION`)
- Max ioctl buffer: `4096` bytes (`OPENSENSE_WMI_MAX_BUF`)
- Max event payload: `64` bytes (`OPENSENSE_WMI_EVENT_MAX`)

### Ioctls

- `OPENSENSE_WMI_IOCTL_GET_INFO` — `_IOR('O', 0x01, struct opensense_wmi_info)`
  Returns `abi_version`, `present_mask`, `bios_list_count` (from
  `wmidev_instance_count` on `ListBIOSSettings`), and `flags`.
- `OPENSENSE_WMI_IOCTL_EVAL_METHOD` — `_IOWR('O', 0x02, struct opensense_wmi_method_call)`
  Evaluates WMI method `method_id` on `class_id`/`instance` with `in_len` bytes
  from `in_buf`, writing `out_type`, `out_len`, and `out_buf`.
- `OPENSENSE_WMI_IOCTL_QUERY_BLOCK` — `_IOWR('O', 0x03, struct opensense_wmi_block_query)`
  Queries WMI data block `class_id`/`instance`, writing `out_type`, `out_len`,
  and `out_buf`.

Value encodings (`enum opensense_wmi_val_type`):
- `OPENSENSE_WMI_TYPE_NONE` (`0`): no output.
- `OPENSENSE_WMI_TYPE_INTEGER` (`1`): 8-byte little-endian `u64` in `out_buf[0..8]`, `out_len = 8`.
- `OPENSENSE_WMI_TYPE_BUFFER` (`2`): raw bytes in `out_buf[0..out_len]`.
- `OPENSENSE_WMI_TYPE_STRING` (`3`): raw bytes in `out_buf[0..out_len]`.

### Event stream (`read` and `poll`)

Reading from `/dev/opensense-wmi` returns one `struct opensense_wmi_event`
(80 bytes: `u64 timestamp_ns`, `u32 sequence`, `u32 data_len`, `u8 data[64]`).

- Uses a 64-entry ring buffer; when full, the oldest event is dropped.
- Supports `O_NONBLOCK` (`-EAGAIN` when empty) and `poll()` (`EPOLLIN | EPOLLRDNORM` while queued events exist, `EPOLLHUP` when empty and `APGeEvent` is not bound).
- Returns `-ENODEV` when the ring buffer is empty and `APGeEvent` is not bound.
- Ignores empty / unsupported notifications instead of enqueueing zero-length records.
- Returns `-EINVAL` if the caller's read buffer is smaller than 80 bytes.
- `timestamp_ns` comes from `ktime_get_boottime_ns()`.

## License

- Kernel module (`opensense_wmi.c`, `Kbuild`, `Makefile`): `GPL-2.0-or-later`.
- UAPI header (`opensense_wmi.h`): `GPL-2.0-or-later WITH Linux-syscall-note`.
