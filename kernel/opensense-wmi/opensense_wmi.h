/* SPDX-License-Identifier: GPL-2.0-or-later WITH Linux-syscall-note */
/*
 * UAPI definitions for /dev/opensense-wmi.
 *
 * Shared verbatim with userspace (crates/opensense-core).
 * All structs use fixed-width integer types with natural alignment
 * and zero implicit padding.
 */
#ifndef _UAPI_OPENSENSE_WMI_H
#define _UAPI_OPENSENSE_WMI_H

#include <linux/ioctl.h>
#include <linux/types.h>

#define OPENSENSE_WMI_DEV_NAME		"opensense-wmi"
#define OPENSENSE_WMI_DEV_PATH		"/dev/opensense-wmi"

#define OPENSENSE_WMI_MAGIC		'O'
#define OPENSENSE_WMI_ABI_VERSION	1
#define OPENSENSE_WMI_MAX_BUF		4096
#define OPENSENSE_WMI_EVENT_MAX		64

/* struct opensense_wmi_info.flags bits */
#define OPENSENSE_WMI_FLAG_EVENT_ACTIVE	(1U << 0)

/* Acer ACPI-WMI GUIDs */
#define OPENSENSE_WMI_GUID_GAMING	"7A4DDFE7-5B5D-40B4-8595-4408E0CC7F56"
#define OPENSENSE_WMI_GUID_ACTION	"61EF69EA-865C-4BC3-A502-A0DEBA0CB531"
#define OPENSENSE_WMI_GUID_BATTERY	"79772EC5-04B1-4BFD-843C-61E7F77B6CC9"
#define OPENSENSE_WMI_GUID_EVENT	"676AA15E-6A47-4D9F-A2CC-1E6D18D14026"
#define OPENSENSE_WMI_GUID_BIOS_METHOD	"48E699DB-C63C-4472-9468-4B4189905D24"
#define OPENSENSE_WMI_GUID_BIOS_LIST	"FDAE8C0C-6FA2-49C3-87A0-97483BE485F2"

enum opensense_wmi_class {
	OPENSENSE_WMI_CLASS_GAMING	= 0, /* AcerGamingFunction */
	OPENSENSE_WMI_CLASS_ACTION	= 1, /* APGeAction */
	OPENSENSE_WMI_CLASS_BATTERY	= 2, /* BatteryControl */
	OPENSENSE_WMI_CLASS_EVENT	= 3, /* APGeEvent */
	OPENSENSE_WMI_CLASS_BIOS_METHOD	= 4, /* MethodForPowerShell */
	OPENSENSE_WMI_CLASS_BIOS_LIST	= 5, /* ListBIOSSettings */
	OPENSENSE_WMI_CLASS_COUNT	= 6,
};

enum opensense_wmi_val_type {
	OPENSENSE_WMI_TYPE_NONE		= 0,
	OPENSENSE_WMI_TYPE_INTEGER	= 1, /* 8-byte LE u64 in out_buf[0..8], out_len = 8 */
	OPENSENSE_WMI_TYPE_BUFFER	= 2, /* raw bytes in out_buf[0..out_len] */
	OPENSENSE_WMI_TYPE_STRING	= 3, /* raw bytes in out_buf[0..out_len] */
};

struct opensense_wmi_info {
	__u32 abi_version;
	__u32 present_mask;
	__u32 bios_list_count;
	__u32 flags; /* bit 0 = event_handler_active */
};

struct opensense_wmi_method_call {
	__u32 class_id;
	__u32 instance;
	__u32 method_id;
	__u32 in_len;
	__u32 out_type;
	__u32 out_len;
	__u8  in_buf[OPENSENSE_WMI_MAX_BUF];
	__u8  out_buf[OPENSENSE_WMI_MAX_BUF];
};

struct opensense_wmi_block_query {
	__u32 class_id;
	__u32 instance;
	__u32 out_type;
	__u32 out_len;
	__u8  out_buf[OPENSENSE_WMI_MAX_BUF];
};

struct opensense_wmi_event {
	__u64 timestamp_ns;
	__u32 sequence;
	__u32 data_len;
	__u8  data[OPENSENSE_WMI_EVENT_MAX];
};

#define OPENSENSE_WMI_IOCTL_GET_INFO	_IOR(OPENSENSE_WMI_MAGIC, 0x01, struct opensense_wmi_info)
#define OPENSENSE_WMI_IOCTL_EVAL_METHOD	_IOWR(OPENSENSE_WMI_MAGIC, 0x02, struct opensense_wmi_method_call)
#define OPENSENSE_WMI_IOCTL_QUERY_BLOCK	_IOWR(OPENSENSE_WMI_MAGIC, 0x03, struct opensense_wmi_block_query)

#endif /* _UAPI_OPENSENSE_WMI_H */
